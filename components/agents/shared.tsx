"use client";

import type { AgentProvider, AgentSessionSummary, AgentStatus, NodeStatus } from "@/lib/agents/types";
import { Avatar, Badge } from "../ui";
import { relativeTime } from "../format";

/**
 * Provider identity. Green is reserved for "running" everywhere else in the
 * app, so no provider claims it — otherwise a stopped Claude run would still
 * read as active.
 */
export const PROVIDER_TONE: Record<AgentProvider, "violet" | "blue" | "amber"> = {
  claude: "violet",
  codex: "blue",
  gemini: "amber",
};

export const PROVIDER_LABEL: Record<AgentProvider, string> = {
  claude: "Claude",
  codex: "Codex",
  gemini: "Gemini",
};

export const STATUS_TONE: Record<AgentStatus, "accent" | "muted" | "red" | "amber"> = {
  starting: "amber",
  running: "accent",
  succeeded: "accent",
  failed: "red",
  cancelled: "muted",
};

export const STATUS_LABEL: Record<AgentStatus, string> = {
  starting: "Starting",
  running: "Running",
  succeeded: "Done",
  failed: "Failed",
  cancelled: "Cancelled",
};

export function ProviderBadge({ provider }: { provider: AgentProvider }) {
  return <Badge tone={PROVIDER_TONE[provider]}>{PROVIDER_LABEL[provider]}</Badge>;
}

export function StatusBadge({ status }: { status: AgentStatus }) {
  const live = status === "running" || status === "starting";
  return (
    <span
      className={`inline-flex shrink-0 items-center gap-1.5 rounded border px-1.5 py-0.5 font-mono text-[10px] font-medium tracking-wide ${
        status === "failed"
          ? "border-[var(--color-red)]/30 bg-[var(--color-red)]/10 text-[var(--color-red)]"
          : status === "cancelled"
            ? "border-[var(--color-border-strong)] bg-[var(--color-surface-2)] text-[var(--color-muted)]"
            : status === "succeeded"
              ? "border-[var(--color-ok)]/30 bg-[var(--color-ok)]/10 text-[var(--color-ok)]"
              : "border-[var(--color-amber)]/30 bg-[var(--color-amber)]/10 text-[var(--color-amber)]"
      }`}
    >
      {live && (
        <span className="status-pulse size-1.5 rounded-full bg-current" aria-hidden />
      )}
      {STATUS_LABEL[status]}
    </span>
  );
}

const NODE_DOT: Record<NodeStatus, string> = {
  running: "bg-[var(--color-amber)] status-pulse",
  done: "bg-[var(--color-muted-2)]",
  failed: "bg-[var(--color-red)]",
};

export function NodeDot({ status }: { status: NodeStatus }) {
  return <span className={`size-1.5 shrink-0 rounded-full ${NODE_DOT[status]}`} aria-hidden />;
}

/** "$0.0421" — agent runs are cheap enough that two decimals hides the cost. */
export function formatCost(usd: number | null): string {
  if (usd == null) return "—";
  if (usd < 0.01) return `$${usd.toFixed(4)}`;
  return `$${usd.toFixed(3)}`;
}

export function formatDuration(startedAt: number, endedAt: number | null): string {
  const ms = (endedAt ?? Date.now()) - startedAt;
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  return `${m}m ${s % 60}s`;
}

/* ── Run rows and cards (shared by the Agents tab and the Runs board) ───── */

export function isLive(s: { status: AgentStatus }) {
  return s.status === "running" || s.status === "starting";
}

/** Status in the words the native app uses, with its colour. */
const RUN_WORD: Record<AgentStatus, { word: string; color: string; dot: string }> = {
  starting: { word: "starting", color: "text-[var(--color-amber)]", dot: "bg-[var(--color-amber)] status-pulse" },
  running: { word: "running", color: "text-[var(--color-amber)]", dot: "bg-[var(--color-amber)] status-pulse" },
  succeeded: { word: "succeeded", color: "text-[var(--color-ok)]", dot: "bg-[var(--color-ok)]" },
  failed: { word: "failed", color: "text-[var(--color-red)]", dot: "bg-[var(--color-red)]" },
  cancelled: { word: "stopped", color: "text-[var(--color-muted-2)]", dot: "bg-[var(--color-muted-2)]" },
};

/** First line of a prompt, which is what a person reads as the run's title. */
export function runTitle(prompt: string): string {
  return prompt.split("\n").find((l) => l.trim())?.trim() ?? prompt;
}

function shortAge(at: number): string {
  const s = Math.max(0, Math.floor((Date.now() - at) / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h ${m % 60}m`;
  return `${Math.floor(h / 24)}d`;
}

/** One run in a project's list: dot, title, age; then status · agent · tools. */
export function RunRow({
  run,
  active,
  onClick,
}: {
  run: AgentSessionSummary;
  active: boolean;
  onClick: () => void;
}) {
  const w = RUN_WORD[run.status];
  return (
    <button
      onClick={onClick}
      title={run.prompt}
      aria-current={active ? "true" : undefined}
      className={`ring-focus relative block w-full rounded-lg px-3 py-2.5 text-left cursor-pointer transition-colors ${
        active ? "bg-[var(--color-surface-2)]" : "hover:bg-[var(--color-surface)]"
      }`}
    >
      {active && (
        <span aria-hidden className="absolute inset-y-1.5 left-0 w-0.5 rounded-full bg-[var(--color-accent)]" />
      )}
      <span className="flex items-center gap-2.5">
        <span className={`size-2 shrink-0 rounded-full ${w.dot}`} />
        <span className="min-w-0 flex-1 truncate text-[13.5px]">{runTitle(run.prompt)}</span>
        <span className="shrink-0 text-[12px] text-[var(--color-muted-2)]">
          {isLive(run) ? shortAge(run.startedAt) : relativeTime(run.startedAt)}
        </span>
      </span>
      <span className="mt-0.5 block truncate pl-[18px] text-[12px] text-[var(--color-muted-2)]">
        <span className={w.color}>{w.word}</span> · {PROVIDER_LABEL[run.provider]} · {run.toolCalls} tools
        {run.subagents > 0 && ` · ${run.subagents} subagents`}
        {run.costUsd != null && ` · $${run.costUsd.toFixed(2)}`}
      </span>
      {isLive(run) && run.activity && (
        <span className="mt-0.5 block truncate pl-[18px] text-[12px] text-[var(--color-amber)]">{run.activity}</span>
      )}
    </button>
  );
}

/** A run on the Runs board. */
export function RunCard({ run, onClick }: { run: AgentSessionSummary; onClick: () => void }) {
  const failed = run.status === "failed";
  const live = isLive(run);
  return (
    <button
      onClick={onClick}
      title={run.prompt}
      className={`dd-card ring-focus block w-full p-4 text-left cursor-pointer transition-colors hover:border-[var(--color-border-strong)] ${
        failed ? "border-[var(--color-red)]/60" : ""
      } ${live ? "border-l-[3px] border-l-[var(--color-amber)]" : ""}`}
    >
      <span className="line-clamp-4 text-[14px] leading-snug">{run.prompt}</span>
      {live && (
        <span className="mt-3 block h-1 overflow-hidden rounded-full bg-[var(--color-surface-3)]">
          <span className="status-pulse block h-full w-1/3 rounded-full bg-[var(--color-amber)]" />
        </span>
      )}
      <span className="mt-3 flex items-center gap-2 text-[12.5px] text-[var(--color-muted-2)]">
        <Avatar name={run.project} size={16} />
        <span className="min-w-0 truncate">
          {run.project} · {PROVIDER_LABEL[run.provider]} · {run.toolCalls} steps
          {run.costUsd != null && ` · $${run.costUsd.toFixed(2)}`} · {relativeTime(run.startedAt)}
        </span>
      </span>
      {live && run.activity && (
        <span className="mt-1 block truncate font-mono text-[11.5px] text-[var(--color-amber)]">{run.activity}</span>
      )}
      {failed && (
        <span className="mt-2 block truncate text-[12.5px] text-[var(--color-red)]">
          Stopped: {run.activity ?? "the run ended with an error"}
        </span>
      )}
    </button>
  );
}
