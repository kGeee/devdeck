import { agentLogDatabaseUrl, agentLogSql } from "./db";

/**
 * Recall from the shared agent log, for use as prompt context.
 *
 * Full-text search over the weighted tsvector agent-log-db already maintains
 * (intent ranked above reasoning — migration 0010). This is one leg of that
 * project's three-signal ranker; the embedding and file-overlap legs need its
 * local model and session state, so DevDeck runs the leg that is pure SQL.
 *
 * Repo scoping is fuzzy on purpose: agent-log slugs come from the git origin
 * ("kGeee/mitd") while DevDeck names projects by directory basename ("mitd"),
 * so we match either spelling and fall back to unscoped results — an entry
 * from a sibling repo is often exactly the context wanted.
 */

export interface RecallHit {
  id: string;
  createdAt: number;
  repo: string;
  agent: string;
  intent: string;
  /** Truncated reasoning, for injection into a prompt. */
  reasoning: string | null;
  /** Paths the entry touched, for the "↳ touched" orientation line. */
  files: string[];
  rank: number;
}

const REASONING_MAX = 600;

export async function recallEntries(
  query: string,
  project: string | null,
  limit = 4
): Promise<{ hits: RecallHit[]; error: string | null }> {
  const url = await agentLogDatabaseUrl();
  if (!url) return { hits: [], error: "agent-log database not configured" };
  const sql = agentLogSql(url);

  try {
    const rows = await sql`
      with scoped as (
        select e.id, e.created_at, e.agent, e.intent, e.reasoning, e.changes,
               r.slug,
               ts_rank(e.search_tsv, websearch_to_tsquery('english', ${query})) as rank,
               (${project}::text is not null
                 and (r.slug = ${project} or r.slug like '%/' || ${project})) as in_project
          from entries e
          join repos r on r.id = e.repo_id
         where e.search_tsv @@ websearch_to_tsquery('english', ${query})
           and e.superseded_by is null
      )
      select *
        from scoped
       order by (case when in_project then 1 else 0 end) desc, rank desc, created_at desc
       limit ${limit}
    `;

    const hits: RecallHit[] = (rows as unknown[]).map((r) => {
      const row = r as Record<string, unknown>;
      const changes = Array.isArray(row.changes) ? (row.changes as { path?: string }[]) : [];
      const reasoning = row.reasoning == null ? null : String(row.reasoning);
      return {
        id: String(row.id),
        createdAt: new Date(String(row.created_at)).getTime(),
        repo: String(row.slug),
        agent: String(row.agent),
        intent: String(row.intent),
        reasoning:
          reasoning && reasoning.length > REASONING_MAX
            ? `${reasoning.slice(0, REASONING_MAX)}…`
            : reasoning,
        files: changes.map((c) => c.path).filter((p): p is string => !!p).slice(0, 6),
        rank: Number(row.rank ?? 0),
      };
    });
    return { hits, error: null };
  } catch (e) {
    return { hits: [], error: e instanceof Error ? e.message.split("\n")[0] : "query failed" };
  }
}

