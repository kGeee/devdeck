"use client";

import { useCallback, useEffect, useMemo, useState } from "react";
import { ArrowLeft } from "lucide-react";
import type { AgentProvider, AgentSessionSummary } from "@/lib/agents/types";
import { Button } from "../ui";
import SessionView from "./SessionView";
import { PROVIDER_LABEL, RunCard, isLive } from "./shared";

const POLL_MS = 3000;
const DAY = 24 * 60 * 60 * 1000;

/** How many cards a column shows before "Show more". Earlier can run to hundreds. */
const PAGE = 30;

type Column = {
  id: "waiting" | "working" | "today" | "earlier";
  title: string;
  dot: string;
  runs: AgentSessionSummary[];
};

/**
 * Every run across every project, as a board — after the native app's Runs
 * hub: what needs a look, what's working, what finished today, and everything
 * earlier. Opening a card gives the run the whole page.
 *
 * On a phone the columns scroll sideways and snap, one column per screen.
 */
export default function AllRunsPane() {
  const [sessions, setSessions] = useState<AgentSessionSummary[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [provider, setProvider] = useState<AgentProvider | "all">("all");
  const [shown, setShown] = useState<Record<string, number>>({});

  const load = useCallback(async () => {
    try {
      const res = await fetch("/api/agents?history=1", { cache: "no-store" });
      if (!res.ok) return;
      const data = await res.json();
      setSessions(data.sessions as AgentSessionSummary[]);
    } catch {
      /* transient */
    }
  }, []);

  useEffect(() => {
    load();
    const t = setInterval(load, POLL_MS);
    return () => clearInterval(t);
  }, [load]);

  const { columns, stats } = useMemo(() => {
    const now = Date.now();
    const midnight = new Date();
    midnight.setHours(0, 0, 0, 0);
    const q = query.trim().toLowerCase();
    const runs = sessions
      .filter((s) => provider === "all" || s.provider === provider)
      .filter((s) => !q || s.prompt.toLowerCase().includes(q) || s.project.toLowerCase().includes(q))
      .sort((a, b) => b.startedAt - a.startedAt);

    const waiting: AgentSessionSummary[] = [];
    const working: AgentSessionSummary[] = [];
    const today: AgentSessionSummary[] = [];
    const earlier: AgentSessionSummary[] = [];
    for (const s of runs) {
      const ended = s.endedAt ?? s.startedAt;
      if (isLive(s)) working.push(s);
      else if (s.status === "failed" && ended > now - DAY) waiting.push(s);
      else if (ended >= midnight.getTime()) today.push(s);
      else earlier.push(s);
    }

    const todays = sessions.filter((s) => s.startedAt >= midnight.getTime());
    const week = sessions.filter((s) => s.startedAt >= now - 7 * DAY).length;
    const failed = sessions.filter((s) => s.status === "failed" && s.startedAt >= now - 7 * DAY).length;
    return {
      columns: [
        { id: "waiting", title: "Needs a look", dot: "bg-[var(--color-red)]", runs: waiting },
        { id: "working", title: "Working", dot: "bg-[var(--color-amber)]", runs: working },
        { id: "today", title: "Finished today", dot: "bg-[var(--color-ok)]", runs: today },
        { id: "earlier", title: "Earlier", dot: "bg-[var(--color-muted-2)]", runs: earlier },
      ] as Column[],
      stats: {
        spent: todays.reduce((n, s) => n + (s.costUsd ?? 0), 0),
        week,
        failed,
      },
    };
  }, [sessions, query, provider]);

  if (selected) {
    return (
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        <div className="shrink-0 border-b border-[var(--color-border)] px-3 py-2 md:px-5">
          <Button size="sm" variant="ghost" onClick={() => setSelected(null)}>
            <ArrowLeft className="size-3.5" /> All runs
          </Button>
        </div>
        <SessionView
          key={selected}
          sessionId={selected}
          onCancelled={load}
          onResumed={(s) => {
            setSelected(s.id);
            void load();
          }}
          onOpenSession={setSelected}
        />
      </div>
    );
  }

  const providers = Array.from(new Set(sessions.map((s) => s.provider)));

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <header className="shrink-0 px-4 pt-5 md:px-7 md:pt-6">
        <h1 className="text-[22px] font-semibold tracking-[-0.015em]">Runs</h1>
        <p className="mt-0.5 text-[13.5px] text-[var(--color-muted-2)]">
          Every agent run across your projects · ${stats.spent.toFixed(2)} today · {stats.week} this week
          {stats.failed > 0 && ` · ${stats.failed} failed`}
        </p>
        <div className="mt-4 flex flex-wrap items-center gap-2">
          <input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search prompts and projects"
            aria-label="Search runs"
            className="ring-focus h-8 w-full rounded-lg border border-[var(--color-border-strong)] bg-transparent px-3 text-[13.5px] outline-none placeholder:text-[var(--color-faint)] sm:w-[340px]"
          />
          {(["all", ...providers] as const).map((p) => (
            <button
              key={p}
              onClick={() => setProvider(p)}
              aria-pressed={provider === p}
              className={`ring-focus h-8 rounded-lg border px-3 text-[13px] cursor-pointer ${
                provider === p
                  ? "border-[var(--color-accent)]/60 bg-[var(--color-accent)]/12 text-[var(--color-accent)]"
                  : "border-[var(--color-border-strong)] text-[var(--color-fg-2)] hover:bg-[var(--color-surface-2)]"
              }`}
            >
              {p === "all" ? "Everything" : PROVIDER_LABEL[p]}
            </button>
          ))}
        </div>
      </header>

      <div className="scroll-thin flex min-h-0 flex-1 snap-x snap-mandatory scroll-px-4 gap-4 overflow-x-auto px-4 pb-4 pt-5 md:grid md:snap-none md:grid-cols-4 md:grid-rows-1 md:overflow-x-hidden md:px-7">
        {columns.map((c) => {
          const limit = shown[c.id] ?? PAGE;
          return (
            <section
              key={c.id}
              className="flex min-h-0 w-[85vw] shrink-0 snap-start flex-col md:w-auto md:min-w-0"
            >
              <h2 className="flex items-center gap-2 pb-3 text-[15px] font-medium">
                <span className={`size-2 rounded-full ${c.dot} ${c.id === "working" && c.runs.length ? "status-pulse" : ""}`} />
                {c.title}
                <span className="text-[13px] font-normal text-[var(--color-faint)]">{c.runs.length}</span>
              </h2>
              <div className="scroll-thin -mx-1 grid min-h-0 flex-1 grid-cols-1 auto-rows-min gap-3 overflow-y-auto px-1 pb-2">
                {c.runs.slice(0, limit).map((s) => (
                  <RunCard key={s.id} run={s} onClick={() => setSelected(s.id)} />
                ))}
                {c.runs.length === 0 && (
                  <p className="rounded-[var(--radius-card)] border border-dashed border-[var(--color-border)] px-4 py-6 text-center text-[13px] text-[var(--color-faint)]">
                    {c.id === "waiting"
                      ? "Nothing needs you"
                      : c.id === "working"
                        ? "No agents running"
                        : "Nothing here"}
                  </p>
                )}
                {c.runs.length > limit && (
                  <Button onClick={() => setShown((m) => ({ ...m, [c.id]: limit + PAGE }))}>
                    Show {Math.min(PAGE, c.runs.length - limit)} more
                  </Button>
                )}
              </div>
            </section>
          );
        })}
      </div>
    </div>
  );
}
