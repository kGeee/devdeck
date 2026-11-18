import { spawn, type ChildProcess } from "node:child_process";
import { promises as fs } from "node:fs";
import os from "node:os";
import path from "node:path";

/**
 * On-demand spool drain.
 *
 * The Stop hook spawns agent-log-db's summarizer with stdio "ignore", which is
 * the right call on the capture path (a hook must never block or spam a
 * session) but means a failing drainer fails invisibly — an out-of-credits API
 * key stalled ingestion for a month with no error surfaced anywhere. This
 * runner exists to close that gap: DevDeck launches the same script, keeps its
 * output, and the Memory pane shows it.
 */

const MAX_LINES = 200;
/** A full backfill is several seconds per manifest (the subscription path pays
 *  CLI startup each call); give a month-sized spool room to finish. */
const TIMEOUT_MS = 45 * 60 * 1000;

export interface DrainState {
  running: boolean;
  startedAt: number | null;
  endedAt: number | null;
  exitCode: number | null;
  /** Spool size when the run started, for a "drained N of M" readout. */
  spoolBefore: number | null;
  /** Last output lines (stdout+stderr interleaved), oldest first. */
  lines: string[];
}

interface Live {
  state: DrainState;
  child: ChildProcess | null;
}

function repoDir(): string {
  return process.env.DEVDECK_AGENTLOG_DIR ?? path.join(os.homedir(), "dev", "agent-log-db");
}

function spoolDir(): string {
  const home = process.env.AGENT_LOG_HOME ?? path.join(os.homedir(), ".agent-log");
  return path.join(home, "spool");
}

async function spoolCount(): Promise<number> {
  try {
    return (await fs.readdir(spoolDir())).filter((f) => f.endsWith(".json")).length;
  } catch {
    return 0;
  }
}

declare global {
  // eslint-disable-next-line no-var
  var __devdeckAgentLogDrain: Live | undefined;
}

function live(): Live {
  return (globalThis.__devdeckAgentLogDrain ??= {
    state: {
      running: false,
      startedAt: null,
      endedAt: null,
      exitCode: null,
      spoolBefore: null,
      lines: [],
    },
    child: null,
  });
}

export function drainState(): DrainState {
  return live().state;
}

/** Start a drain. Returns false when one is already running. */
export async function startDrain(): Promise<boolean> {
  const entry = live();
  if (entry.state.running) return false;

  const dir = repoDir();
  const before = await spoolCount();

  entry.state = {
    running: true,
    startedAt: Date.now(),
    endedAt: null,
    exitCode: null,
    spoolBefore: before,
    lines: [],
  };

  const push = (chunk: string) => {
    for (const line of chunk.split("\n")) {
      if (!line.trim()) continue;
      entry.state.lines.push(line);
      if (entry.state.lines.length > MAX_LINES) {
        entry.state.lines.splice(0, entry.state.lines.length - MAX_LINES);
      }
    }
  };

  let child: ChildProcess;
  try {
    child = spawn(
      process.execPath,
      [`--env-file=${path.join(dir, ".env")}`, path.join(dir, "scripts", "summarize.mjs")],
      { cwd: dir, stdio: ["ignore", "pipe", "pipe"] }
    );
  } catch (e) {
    entry.state.running = false;
    entry.state.endedAt = Date.now();
    push(`Failed to start: ${e instanceof Error ? e.message : String(e)}`);
    return true;
  }

  entry.child = child;
  child.stdout?.on("data", (d: Buffer) => push(d.toString()));
  child.stderr?.on("data", (d: Buffer) => push(d.toString()));

  const timer = setTimeout(() => {
    push(`Timed out after ${TIMEOUT_MS / 60000} minutes — killed.`);
    try {
      child.kill("SIGKILL");
    } catch {
      /* already gone */
    }
  }, TIMEOUT_MS);

  child.on("error", (err) => {
    push(`Failed to start: ${err.message}`);
  });

  child.on("exit", (code) => {
    clearTimeout(timer);
    entry.child = null;
    entry.state.running = false;
    entry.state.endedAt = Date.now();
    entry.state.exitCode = code;
  });

  return true;
}
