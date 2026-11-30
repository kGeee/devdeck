import { promises as fs } from "node:fs";
import os from "node:os";
import path from "node:path";
import postgres from "postgres";

/**
 * Read-only connection to the agent-log database, shared by the status
 * collector and recall. Connects as the reader role from agent-log-db's own
 * .env — this app only ever selects.
 */

export function agentLogRepoDir(): string {
  return process.env.DEVDECK_AGENTLOG_DIR ?? path.join(os.homedir(), "dev", "agent-log-db");
}

/**
 * Minimal KEY=VALUE parser — enough for agent-log-db's .env, which is written
 * by hand and never uses quoting or interpolation.
 */
function parseEnvFile(text: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const line of text.split("\n")) {
    const m = line.match(/^\s*([A-Z0-9_]+)\s*=\s*(.*?)\s*$/);
    if (m && !line.trimStart().startsWith("#")) out[m[1]] = m[2];
  }
  return out;
}

export async function agentLogDatabaseUrl(): Promise<string | null> {
  if (process.env.DEVDECK_AGENTLOG_DB_URL) return process.env.DEVDECK_AGENTLOG_DB_URL;
  try {
    const text = await fs.readFile(path.join(agentLogRepoDir(), ".env"), "utf8");
    const env = parseEnvFile(text);
    return (
      env.DATABASE_URL_AGENT_READER ||
      env.DATABASE_URL_AGENT_WRITER ||
      env.DATABASE_URL_OWNER ||
      null
    );
  } catch {
    return null;
  }
}

export type Sql = ReturnType<typeof postgres>;

declare global {
  // eslint-disable-next-line no-var
  var __devdeckAgentLogSql: { url: string; sql: Sql } | undefined;
}

/** One cached connection, keyed by URL so an .env edit takes effect. */
export function agentLogSql(url: string): Sql {
  const cached = globalThis.__devdeckAgentLogSql;
  if (cached?.url === url) return cached.sql;
  void cached?.sql.end({ timeout: 1 });
  const sql = postgres(url, {
    max: 1,
    connect_timeout: 5,
    idle_timeout: 30,
    // Neon's pooled endpoints sit behind pgbouncer; prepared statements break.
    prepare: false,
  });
  globalThis.__devdeckAgentLogSql = { url, sql };
  return sql;
}
