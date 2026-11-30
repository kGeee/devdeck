import { promises as fs } from "node:fs";
import os from "node:os";
import path from "node:path";
import { agentLogDatabaseUrl, agentLogRepoDir, agentLogSql, type Sql } from "./db";
import type {
  AgentLogEntryRow,
  AgentLogFollowUp,
  AgentLogStatus,
  AgentLogTaskRow,
  StageHealth,
} from "./types";

/**
 * Status collector for the agent-log pipeline.
 *
 * Every probe here is independent and failure-isolated: the point of an
 * observability view is to keep reporting when parts of the system are down,
 * so a dead database must still yield spool and clawd readings, and a query
 * the reader role cannot run degrades that one section rather than the pane.
 */

/** Where the Stop hook spools manifests for the drainer. */
function spoolDir(): string {
  const home = process.env.AGENT_LOG_HOME ?? path.join(os.homedir(), ".agent-log");
  return path.join(home, "spool");
}

const CLAWD_URL = process.env.DEVDECK_CLAWD_URL ?? "http://127.0.0.1:8787";
const EXPLORER_URL = process.env.DEVDECK_AGENTLOG_UI_URL ?? "http://localhost:3030";

/** Spooled manifests older than this mean the drainer is not keeping up. */
const SPOOL_STALE_MS = 10 * 60 * 1000;

/* ── Probes ──────────────────────────────────────────────────────────────── */

async function probeCapture(): Promise<StageHealth> {
  try {
    const settings = await fs.readFile(
      path.join(os.homedir(), ".claude", "settings.json"),
      "utf8"
    );
    if (settings.includes("stop-hook.mjs")) {
      return { status: "ok", detail: "Stop hook installed" };
    }
    return { status: "down", detail: "Stop hook missing from ~/.claude/settings.json" };
  } catch {
    return { status: "off", detail: "~/.claude/settings.json not readable" };
  }
}

async function probeSpool(): Promise<AgentLogStatus["spool"]> {
  let files: string[];
  try {
    files = (await fs.readdir(spoolDir())).filter((f) => f.endsWith(".json"));
  } catch {
    // No spool directory yet just means nothing has ever been captured here.
    return { status: "off", detail: "No spool directory", waiting: 0, oldestAgeMs: null };
  }

  if (files.length === 0) {
    return { status: "ok", detail: "Drained", waiting: 0, oldestAgeMs: null };
  }

  let oldest = Date.now();
  for (const f of files) {
    try {
      const st = await fs.stat(path.join(spoolDir(), f));
      oldest = Math.min(oldest, st.mtimeMs);
    } catch {
      /* raced with the drainer — fine */
    }
  }
  const age = Date.now() - oldest;
  const mins = Math.round(age / 60000);
  const stuck = age > SPOOL_STALE_MS;
  return {
    status: stuck ? "warn" : "ok",
    detail: `${files.length} waiting · oldest ${mins < 1 ? "<1" : mins}m${
      stuck ? " — drainer may be stuck (ANTHROPIC_API_KEY set?)" : ""
    }`,
    waiting: files.length,
    oldestAgeMs: age,
  };
}

async function probeClawd(): Promise<AgentLogStatus["clawd"]> {
  const base = { url: CLAWD_URL, workers: 0, active: 0 };
  try {
    const res = await fetch(`${CLAWD_URL}/api/health`, {
      signal: AbortSignal.timeout(1500),
      cache: "no-store",
    });
    if (!res.ok) {
      return { ...base, status: "warn", detail: `Health returned HTTP ${res.status}` };
    }
    const h = (await res.json()) as {
      workers?: number;
      active?: number;
      queueEnabled?: boolean;
      execEnabled?: boolean;
    };
    const workers = h.workers ?? 0;
    const active = h.active ?? 0;
    if (h.queueEnabled === false) {
      return { ...base, workers, active, status: "warn", detail: "Up, but queue disabled" };
    }
    if (h.execEnabled === false) {
      return { ...base, workers, active, status: "warn", detail: "Up, but exec disabled" };
    }
    return {
      ...base,
      workers,
      active,
      status: "ok",
      detail: `${workers} worker${workers === 1 ? "" : "s"} · ${active} active`,
    };
  } catch {
    return {
      ...base,
      status: "down",
      detail: "Not running — `npm start` in ~/dev/clawd",
    };
  }
}

async function probeExplorer(): Promise<AgentLogStatus["explorer"]> {
  try {
    const res = await fetch(EXPLORER_URL, {
      signal: AbortSignal.timeout(1200),
      cache: "no-store",
    });
    return res.ok
      ? { status: "ok", detail: null, url: EXPLORER_URL }
      : { status: "warn", detail: `HTTP ${res.status}`, url: EXPLORER_URL };
  } catch {
    return {
      status: "down",
      detail: "Not running — `npm run dev` in ~/dev/agent-log-db/web",
      url: EXPLORER_URL,
    };
  }
}

/* ── Database ────────────────────────────────────────────────────────────── */

const emptyDb = (): AgentLogStatus["db"] => ({
  status: "off",
  detail: null,
  latencyMs: null,
  entries: 0,
  entries24h: 0,
  lastEntryAt: null,
  repos: 0,
  openFollowUps: 0,
});

interface DbReadings {
  db: AgentLogStatus["db"];
  tasks: AgentLogStatus["tasks"];
  runsActive: number;
  recentEntries: AgentLogEntryRow[];
  followUps: AgentLogFollowUp[];
}

async function probeDb(): Promise<DbReadings> {
  const none: DbReadings = {
    db: emptyDb(),
    tasks: null,
    runsActive: 0,
    recentEntries: [],
    followUps: [],
  };

  const url = await agentLogDatabaseUrl();
  if (!url) {
    none.db.detail = `No connection string — expected in ${agentLogRepoDir()}/.env`;
    return none;
  }

  const sql = agentLogSql(url);

  // Connectivity + latency first, on its own: when this fails, everything
  // below would fail with the same noise, and "unreachable in Xms" with the
  // driver's actual message is the useful reading.
  const t0 = Date.now();
  try {
    await sql`select 1`;
  } catch (e) {
    none.db.status = "down";
    none.db.detail = e instanceof Error ? e.message.split("\n")[0] : "Connection failed";
    return none;
  }
  const latencyMs = Date.now() - t0;

  const out: DbReadings = { ...none, db: { ...emptyDb(), status: "ok", latencyMs } };

  // Independent reads, each allowed to fail alone (a missing grant on `tasks`
  // must not blank the entry feed).
  const [stats, entries, followUps, taskStats, runs] = await Promise.allSettled([
    sql`
      select
        (select count(*)::int from entries)                              as entries,
        (select count(*)::int from entries
          where created_at > now() - interval '24 hours')                as entries_24h,
        (select extract(epoch from max(created_at)) * 1000 from entries) as last_entry_at,
        (select count(*)::int from repos)                                as repos,
        (select count(*)::int from follow_ups where status = 'open')     as open_follow_ups
    `,
    sql`
      select e.id, extract(epoch from e.created_at) * 1000 as created_at,
             r.slug as repo, e.agent, e.intent
        from entries e join repos r on r.id = e.repo_id
       order by e.created_at desc
       limit 8
    `,
    sql`
      select f.id, extract(epoch from f.created_at) * 1000 as created_at,
             r.slug as repo, f.body
        from follow_ups f
        join entries e on e.id = f.entry_id
        join repos r on r.id = e.repo_id
       where f.status = 'open'
       order by f.created_at desc
       limit 8
    `,
    sql`
      select
        count(*) filter (where status = 'pending' and not cancel_requested)::int as pending,
        count(*) filter (where status = 'claimed')::int                          as claimed,
        count(*) filter (where status = 'claimed'
                           and lease_expires_at < now())::int                    as stale,
        count(*) filter (where status = 'failed'
                           and updated_at > now() - interval '24 hours')::int    as failed_24h
        from tasks
    `,
    sql`select count(*)::int as active from runs where status = 'running'`,
  ]);

  if (stats.status === "fulfilled") {
    const row = stats.value[0] as Record<string, unknown>;
    out.db.entries = Number(row.entries ?? 0);
    out.db.entries24h = Number(row.entries_24h ?? 0);
    out.db.lastEntryAt = row.last_entry_at == null ? null : Number(row.last_entry_at);
    out.db.repos = Number(row.repos ?? 0);
    out.db.openFollowUps = Number(row.open_follow_ups ?? 0);
  }

  if (entries.status === "fulfilled") {
    out.recentEntries = (entries.value as unknown[]).map((r) => {
      const row = r as Record<string, unknown>;
      return {
        id: String(row.id),
        createdAt: Number(row.created_at),
        repo: String(row.repo),
        agent: String(row.agent),
        intent: String(row.intent),
      };
    });
  }

  if (followUps.status === "fulfilled") {
    out.followUps = (followUps.value as unknown[]).map((r) => {
      const row = r as Record<string, unknown>;
      return {
        id: String(row.id),
        createdAt: Number(row.created_at),
        repo: String(row.repo),
        body: String(row.body),
      };
    });
  }

  if (taskStats.status === "fulfilled") {
    const row = taskStats.value[0] as Record<string, unknown>;
    out.tasks = {
      pending: Number(row.pending ?? 0),
      claimed: Number(row.claimed ?? 0),
      staleClaims: Number(row.stale ?? 0),
      failed24h: Number(row.failed_24h ?? 0),
      recent: await recentTasks(sql),
    };
  }

  if (runs.status === "fulfilled") {
    out.runsActive = Number((runs.value[0] as Record<string, unknown>).active ?? 0);
  }

  out.db.detail = `${latencyMs}ms`;
  return out;
}

async function recentTasks(sql: Sql): Promise<AgentLogTaskRow[]> {
  try {
    const rows = await sql`
      select id, kind, title, status, claimed_by, last_error,
             extract(epoch from created_at) * 1000 as created_at
        from tasks
       order by created_at desc
       limit 6
    `;
    return (rows as unknown[]).map((r) => {
      const row = r as Record<string, unknown>;
      return {
        id: String(row.id),
        kind: String(row.kind ?? "executor"),
        title: row.title == null ? null : String(row.title),
        status: String(row.status),
        createdAt: Number(row.created_at),
        claimedBy: row.claimed_by == null ? null : String(row.claimed_by),
        lastError: row.last_error == null ? null : String(row.last_error),
      };
    });
  } catch {
    return [];
  }
}

/* ── Snapshot ────────────────────────────────────────────────────────────── */

/** The pane polls; three subprocess-free probes still deserve a small cache. */
let cache: { at: number; data: AgentLogStatus } | null = null;
const TTL_MS = 8_000;

export async function getAgentLogStatus(force = false): Promise<AgentLogStatus> {
  if (!force && cache && Date.now() - cache.at < TTL_MS) return cache.data;

  const [capture, spool, clawd, explorer, dbReadings] = await Promise.all([
    probeCapture(),
    probeSpool(),
    probeClawd(),
    probeExplorer(),
    probeDb(),
  ]);

  const data: AgentLogStatus = {
    at: Date.now(),
    capture,
    spool,
    clawd,
    explorer,
    ...dbReadings,
  };

  cache = { at: Date.now(), data };
  return data;
}
