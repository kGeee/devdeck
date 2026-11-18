/**
 * Observability model for the agent-log pipeline.
 *
 * The pipeline DevDeck watches is the shared-memory system that every agent on
 * this machine writes through:
 *
 *   Stop hook → spool (~/.agent-log/spool) → Haiku drainer → Neon Postgres
 *                                            clawd workers ← tasks table
 *
 * Each stage can fail silently — a missing hook means turns stop being
 * captured, a growing spool means the drainer is stuck, an unreachable DB
 * means recall quietly returns nothing, a dead clawd means queued tasks never
 * run. This view exists so none of those stay silent.
 */

export type StageStatus = "ok" | "warn" | "down" | "off";

export interface StageHealth {
  status: StageStatus;
  /** One-line, user-facing state ("3 manifests waiting · oldest 12m"). */
  detail: string | null;
}

export interface AgentLogEntryRow {
  id: string;
  createdAt: number;
  repo: string;
  agent: string;
  intent: string;
}

export interface AgentLogFollowUp {
  id: string;
  createdAt: number;
  repo: string;
  body: string;
}

export interface AgentLogTaskRow {
  id: string;
  kind: string;
  title: string | null;
  status: string;
  createdAt: number;
  claimedBy: string | null;
  lastError: string | null;
}

export interface AgentLogStatus {
  at: number;

  /** Stop hook wiring in ~/.claude/settings.json. */
  capture: StageHealth;

  /** Spooled manifests the drainer has not yet turned into entries. */
  spool: StageHealth & {
    waiting: number;
    oldestAgeMs: number | null;
  };

  /** The Neon database behind the MCP server and recall. */
  db: StageHealth & {
    latencyMs: number | null;
    entries: number;
    entries24h: number;
    lastEntryAt: number | null;
    repos: number;
    openFollowUps: number;
  };

  /** The clawd worker pool (headless orchestrator on :8787). */
  clawd: StageHealth & {
    url: string;
    workers: number;
    active: number;
  };

  /** The agent-log-db web explorer on :3030, for linking out. */
  explorer: StageHealth & { url: string };

  /** Task queue state, null when the reader role lacks the grant. */
  tasks: {
    pending: number;
    claimed: number;
    /** Claimed rows whose lease expired — a worker died holding them. */
    staleClaims: number;
    failed24h: number;
    recent: AgentLogTaskRow[];
  } | null;

  runsActive: number;

  recentEntries: AgentLogEntryRow[];
  followUps: AgentLogFollowUp[];
}
