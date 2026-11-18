"use client";

import { useCallback, useEffect, useState } from "react";
import {
  ArrowRight,
  Brain,
  ExternalLink,
  Inbox,
  ListChecks,
  Play,
  RefreshCw,
} from "lucide-react";
import type { AgentLogStatus, StageStatus } from "@/lib/agentlog/types";
import type { DrainState } from "@/lib/agentlog/drain";
import { Badge, Button, EmptyState, IconButton, PaneHeader } from "../ui";
import { relativeTime } from "../format";

const POLL_MS = 15_000;

/**
 * Observability for the agent-log pipeline — the shared memory every agent on
 * this machine writes through. Rendered as the pipeline it is: a break at any
 * stage (hook, spool, database, workers) is a silent data loss the rest of the
 * tooling never reports, so this pane's job is to make each stage's state
 * visible at a glance and say how to fix it.
 */

const DOT: Record<StageStatus, string> = {
  ok: "bg-[var(--color-accent)]",
  warn: "bg-[var(--color-amber)]",
  down: "bg-[var(--color-red)]",
  off: "bg-[var(--color-muted-2)]",
};

const TASK_TONE: Record<string, "muted" | "accent" | "blue" | "amber" | "red"> = {
  pending: "blue",
  claimed: "accent",
  done: "muted",
  failed: "red",
  cancelled: "muted",
};

function Stage({
  name,
  status,
  detail,
}: {
  name: string;
  status: StageStatus;
  detail: string | null;
}) {
  return (
    <div className="min-w-0 flex-1 rounded-md border border-[var(--color-border-strong)] bg-[var(--color-surface)] px-3 py-2">
      <div className="flex items-center gap-1.5">
        <span
          className={`size-1.5 shrink-0 rounded-full ${DOT[status]} ${
            status === "warn" || status === "down" ? "status-pulse" : ""
          }`}
          aria-hidden
        />
        <span className="truncate text-[12px] font-medium">{name}</span>
      </div>
      <p
        className="mt-0.5 truncate text-[11px] text-[var(--color-muted-2)]"
        title={detail ?? undefined}
      >
        {detail ?? "—"}
      </p>
    </div>
  );
}

function Stat({ label, value, tone }: { label: string; value: string; tone?: "amber" | "red" }) {
  return (
    <div className="rounded-md border border-[var(--color-border)] bg-[var(--color-surface)] px-3 py-2">
      <p
        className={`font-mono text-[15px] tabular-nums ${
          tone === "red"
            ? "text-[var(--color-red)]"
            : tone === "amber"
              ? "text-[var(--color-amber)]"
              : "text-[var(--color-foreground)]"
        }`}
      >
        {value}
      </p>
      <p className="mt-0.5 text-[10px] uppercase tracking-wider text-[var(--color-muted-2)]">
        {label}
      </p>
    </div>
  );
}

export default function MemoryPane() {
  const [status, setStatus] = useState<AgentLogStatus | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [drain, setDrain] = useState<DrainState | null>(null);

  const load = useCallback(async (force = false) => {
    try {
      const res = await fetch(`/api/agentlog${force ? "?force=1" : ""}`, {
        cache: "no-store",
      });
      if (res.ok) setStatus(await res.json());
    } catch {
      /* transient; next poll retries */
    }
  }, []);

  useEffect(() => {
    load();
    const t = setInterval(load, POLL_MS);
    return () => clearInterval(t);
  }, [load]);

  /* While a drain runs, follow its output closely; when it settles, force a
     status refresh so the spool and entry counts reflect what it did. */
  useEffect(() => {
    if (!drain?.running) return;
    const t = setInterval(async () => {
      try {
        const res = await fetch("/api/agentlog/drain", { cache: "no-store" });
        if (!res.ok) return;
        const next = (await res.json()) as DrainState;
        setDrain(next);
        if (!next.running) void load(true);
      } catch {
        /* transient */
      }
    }, 2000);
    return () => clearInterval(t);
  }, [drain?.running, load]);

  const startDrain = async () => {
    try {
      const res = await fetch("/api/agentlog/drain", { method: "POST" });
      // 409 means one is already running — either way, show the live state.
      const state = res.ok
        ? ((await res.json()) as DrainState)
        : ((await (await fetch("/api/agentlog/drain", { cache: "no-store" })).json()) as DrainState);
      setDrain(state);
    } catch {
      /* surfaced by the next status poll */
    }
  };

  const refresh = async () => {
    setRefreshing(true);
    await load(true);
    setRefreshing(false);
  };

  if (!status) {
    return (
      <div className="grid flex-1 place-items-center">
        <EmptyState icon={<Brain className="size-7" />} title="Checking the pipeline…" />
      </div>
    );
  }

  const s = status;
  const explorerUp = s.explorer.status === "ok";

  const stages = [
    { name: "Capture", health: s.capture },
    { name: "Spool", health: s.spool },
    { name: "Database", health: s.db },
    { name: "Workers", health: s.clawd },
    { name: "Explorer", health: s.explorer },
  ];

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <PaneHeader title="Agent memory">
        <Button
          size="sm"
          onClick={startDrain}
          disabled={drain?.running || s.spool.waiting === 0}
          busy={drain?.running}
          title={
            s.spool.waiting === 0
              ? "Spool is empty — nothing to drain"
              : `Run the summarizer on ${s.spool.waiting} spooled manifest${s.spool.waiting === 1 ? "" : "s"}`
          }
        >
          <Play className="size-3" />
          Drain spool
        </Button>
        <a
          href={`${s.explorer.url}/explore`}
          target="_blank"
          rel="noreferrer"
          aria-disabled={!explorerUp}
          title={explorerUp ? "Open the agent-log explorer" : (s.explorer.detail ?? "Explorer is down")}
          className={`ring-focus inline-flex items-center gap-1.5 rounded-md border px-2 py-1 text-[11px] transition-colors ${
            explorerUp
              ? "border-[var(--color-border-strong)] text-[var(--color-muted)] hover:text-[var(--color-foreground)]"
              : "pointer-events-none border-[var(--color-border)] text-[var(--color-muted-2)] opacity-60"
          }`}
        >
          Explorer
          <ExternalLink className="size-3" />
        </a>
        <IconButton label="Refresh" onClick={refresh} disabled={refreshing}>
          <RefreshCw className={`size-3.5 ${refreshing ? "animate-spin" : ""}`} />
        </IconButton>
      </PaneHeader>

      <div className="scroll-thin safe-b min-h-0 flex-1 overflow-y-auto p-3 md:p-4">
        {/* The pipeline itself: hook → spool → DB → workers, plus the UI.
            It reads as a left-to-right flow, so on a narrow screen it scrolls
            sideways in its own track rather than stacking into a column of
            boxes joined by arrows that point the wrong way. */}
        <div className="scroll-thin -mx-3 overflow-x-auto px-3 md:mx-0 md:overflow-visible md:px-0">
        <div className="flex min-w-[620px] items-center gap-1.5 md:min-w-0">
          {stages.map((st, i) => (
            <div key={st.name} className="flex min-w-0 flex-1 items-center gap-1.5">
              {i > 0 && (
                <ArrowRight className="size-3.5 shrink-0 text-[var(--color-muted-2)]" aria-hidden />
              )}
              <Stage name={st.name} status={st.health.status} detail={st.health.detail} />
            </div>
          ))}
        </div>
        </div>

        {/* Drain console: the summarizer's own output, which the Stop hook
            normally discards. This is where "why isn't memory ingesting"
            finally gets an answer on screen. */}
        {drain && (drain.running || drain.lines.length > 0) && (
          <div className="mt-3 rounded-md border border-[var(--color-border)] bg-[var(--color-background)]">
            <p className="flex items-center justify-between border-b border-[var(--color-border)] px-2.5 py-1.5 text-[10px] uppercase tracking-wider text-[var(--color-muted-2)]">
              <span>Drain {drain.running ? "running…" : "finished"}</span>
              {!drain.running && drain.spoolBefore != null && (
                <span className="font-mono normal-case">
                  {Math.max(0, drain.spoolBefore - s.spool.waiting)} of {drain.spoolBefore} drained
                  {drain.exitCode != null && ` · exit ${drain.exitCode}`}
                </span>
              )}
            </p>
            <pre className="scroll-thin max-h-44 overflow-y-auto whitespace-pre-wrap break-all px-2.5 py-2 font-mono text-[10.5px] leading-relaxed text-[var(--color-muted)]">
              {drain.lines.length > 0
                ? drain.lines.join("\n")
                : "Waiting for output…"}
            </pre>
          </div>
        )}

        {/* Readings. The queue numbers come from the same DB, so they render
            only when it answered. */}
        <div className="mt-3 grid grid-cols-2 gap-2 sm:grid-cols-4 lg:grid-cols-8">
          <Stat label="Entries" value={String(s.db.entries)} />
          <Stat label="Last 24h" value={String(s.db.entries24h)} />
          <Stat
            label="Last entry"
            value={s.db.lastEntryAt ? relativeTime(s.db.lastEntryAt) : "—"}
          />
          <Stat label="Repos" value={String(s.db.repos)} />
          <Stat
            label="Open follow-ups"
            value={String(s.db.openFollowUps)}
            tone={s.db.openFollowUps > 25 ? "amber" : undefined}
          />
          <Stat label="Queue" value={s.tasks ? `${s.tasks.pending}·${s.tasks.claimed}` : "—"} />
          <Stat
            label="Stale claims"
            value={s.tasks ? String(s.tasks.staleClaims) : "—"}
            tone={s.tasks && s.tasks.staleClaims > 0 ? "red" : undefined}
          />
          <Stat label="Runs active" value={String(s.runsActive)} />
        </div>

        <div className="mt-4 grid gap-4 lg:grid-cols-2">
          {/* Recent entries — what the drainer has been writing. */}
          <section className="min-w-0 rounded-md border border-[var(--color-border)]">
            <PaneHeader title="Recent entries" count={s.recentEntries.length} />
            {s.recentEntries.length === 0 ? (
              <EmptyState
                icon={<Inbox className="size-6" />}
                title="No entries readable"
                hint={s.db.status === "ok" ? "The log is empty." : (s.db.detail ?? undefined)}
              />
            ) : (
              <ul>
                {s.recentEntries.map((e) => (
                  <li
                    key={e.id}
                    className="border-t border-[var(--color-border)] px-3 py-2 first:border-t-0"
                  >
                    <p className="truncate text-[12px]" title={e.intent}>
                      {e.intent}
                    </p>
                    <p className="mt-0.5 truncate font-mono text-[10px] text-[var(--color-muted-2)]">
                      {e.repo} · {e.agent} · {relativeTime(e.createdAt)}
                    </p>
                  </li>
                ))}
              </ul>
            )}
          </section>

          <div className="min-w-0 space-y-4">
            {/* Task queue — what clawd is (or isn't) working through. */}
            {s.tasks && (
              <section className="rounded-md border border-[var(--color-border)]">
                <PaneHeader title="Task queue" count={s.tasks.recent.length} />
                {s.tasks.recent.length === 0 ? (
                  <EmptyState
                    icon={<ListChecks className="size-6" />}
                    title="Queue is empty"
                    hint="Enqueue work from the explorer."
                  />
                ) : (
                  <ul>
                    {s.tasks.recent.map((t) => (
                      <li
                        key={t.id}
                        className="flex items-center gap-2 border-t border-[var(--color-border)] px-3 py-2 first:border-t-0"
                      >
                        <Badge tone={TASK_TONE[t.status] ?? "muted"}>{t.status}</Badge>
                        <span className="min-w-0 flex-1 truncate text-[12px]" title={t.lastError ?? undefined}>
                          {t.title ?? t.kind}
                        </span>
                        <span className="shrink-0 font-mono text-[10px] text-[var(--color-muted-2)]">
                          {relativeTime(t.createdAt)}
                        </span>
                      </li>
                    ))}
                  </ul>
                )}
              </section>
            )}

            {/* Open follow-ups — the backlog recall spends budget on. */}
            <section className="rounded-md border border-[var(--color-border)]">
              <PaneHeader title="Open follow-ups" count={s.followUps.length} />
              {s.followUps.length === 0 ? (
                <EmptyState
                  icon={<ListChecks className="size-6" />}
                  title="No open follow-ups"
                />
              ) : (
                <ul>
                  {s.followUps.map((f) => (
                    <li
                      key={f.id}
                      className="border-t border-[var(--color-border)] px-3 py-2 first:border-t-0"
                    >
                      <p className="truncate text-[12px]" title={f.body}>
                        {f.body}
                      </p>
                      <p className="mt-0.5 truncate font-mono text-[10px] text-[var(--color-muted-2)]">
                        {f.repo} · {relativeTime(f.createdAt)}
                      </p>
                    </li>
                  ))}
                </ul>
              )}
            </section>
          </div>
        </div>
      </div>
    </div>
  );
}
