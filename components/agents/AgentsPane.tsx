"use client";

import { useCallback, useEffect, useMemo, useState } from "react";
import { ArrowLeft, Plus } from "lucide-react";
import type {
  AgentProvider,
  AgentSession,
  AgentSessionSummary,
  ProviderInfo,
} from "@/lib/agents/types";
import type { ProjectView } from "@/lib/types";
import { useIsMobile } from "@/lib/use-media-query";
import { Button } from "../ui";
import AgentComposer, { type Mode } from "./AgentComposer";
import SessionView from "./SessionView";
import { RunRow, isLive } from "./shared";

/** Runs finish in the background, so the list refreshes even when idle. */
const POLL_MS = 4000;

const FILTERS = [
  { id: "all", label: "All" },
  { id: "live", label: "Live" },
  { id: "failed", label: "Failed" },
] as const;
type Filter = (typeof FILTERS)[number]["id"];

const SUGGESTIONS = [
  "Explain how this project is put together",
  "Review my uncommitted changes",
  "Find and fix failing tests",
  "What changed since the last release?",
];

/**
 * Agent surface for one project, laid out like the native app's Agents tab:
 * the project's runs down the left, and on the right either the open run or
 * a fresh "what should happen here?" composer.
 *
 * On a phone the two halves become pages — the list, or the run / composer
 * with a way back.
 */
export default function AgentsPane({ project }: { project: ProjectView }) {
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [sessions, setSessions] = useState<AgentSessionSummary[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [composing, setComposing] = useState(false);
  const [initial, setInitial] = useState<AgentSession | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [filter, setFilter] = useState<Filter>("all");
  const [query, setQuery] = useState("");
  const [seed, setSeed] = useState<{ text: string; n: number } | undefined>();
  const isMobile = useIsMobile();

  const loadSessions = useCallback(async () => {
    try {
      const res = await fetch(
        `/api/agents?project=${encodeURIComponent(project.name)}&history=1`,
        { cache: "no-store" }
      );
      if (!res.ok) return;
      const data = await res.json();
      setSessions(data.sessions as AgentSessionSummary[]);
    } catch {
      /* transient; the next poll retries */
    }
  }, [project.name]);

  useEffect(() => {
    let alive = true;
    fetch("/api/agents/providers", { cache: "no-store" })
      .then((r) => r.json())
      .then((d) => alive && setProviders(d.providers as ProviderInfo[]))
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, []);

  useEffect(() => {
    loadSessions();
    const t = setInterval(loadSessions, POLL_MS);
    return () => clearInterval(t);
  }, [loadSessions]);

  const submit = useCallback(
    async (input: { provider: AgentProvider; prompt: string; mode: Mode }) => {
      setBusy(true);
      setError(null);
      try {
        const res = await fetch("/api/agents", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ ...input, project: project.name }),
        });
        const data = await res.json().catch(() => ({}));
        if (!res.ok) throw new Error(data?.error ?? `HTTP ${res.status}`);
        // Seed the stream with the session we just got so the detail view has
        // something to render before the first delta arrives.
        setInitial(data.session as AgentSession);
        setSelected((data.session as AgentSession).id);
        setComposing(false);
        await loadSessions();
      } catch (e) {
        setError(e instanceof Error ? e.message : "Failed to start the run");
      } finally {
        setBusy(false);
      }
    },
    [project.name, loadSessions]
  );

  const live = sessions.filter(isLive).length;
  const visible = useMemo(() => {
    const q = query.trim().toLowerCase();
    return sessions.filter(
      (s) =>
        (filter === "all" ||
          (filter === "live" && isLive(s)) ||
          (filter === "failed" && s.status === "failed")) &&
        (!q || s.prompt.toLowerCase().includes(q))
    );
  }, [sessions, filter, query]);

  const open = (id: string) => {
    setInitial(null);
    setSelected(id);
    setComposing(false);
  };
  const startNew = () => {
    setSelected(null);
    setComposing(true);
  };

  // Phones: one page at a time. Desktop: both, with the composer as the
  // right-hand side's resting state.
  const showDetail = !isMobile || !!selected || composing;
  const showList = !isMobile || !showDetail;

  return (
    <div className="flex min-h-0 flex-1">
      {showList && (
        <aside className="flex w-full shrink-0 flex-col border-r border-[var(--color-border)] md:w-[340px]">
          <div className="flex items-center gap-2.5 px-4 pb-2 pt-4">
            <h3 className="min-w-0 truncate text-[15px] font-medium">Runs in {project.name}</h3>
            {live > 0 && <span className="dd-count live">{live} live</span>}
            <span className="ml-auto">
              <Button variant="primary" onClick={startNew}>
                <Plus className="size-4" /> New
              </Button>
            </span>
          </div>
          <div className="flex items-center gap-1.5 px-4 pb-3 pt-1">
            <input
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="Filter runs…"
              aria-label="Filter runs"
              className="ring-focus h-[30px] min-w-0 flex-1 rounded-lg border border-[var(--color-border-strong)] bg-transparent px-2.5 text-[13px] outline-none placeholder:text-[var(--color-faint)]"
            />
            {FILTERS.map((f) => (
              <button
                key={f.id}
                onClick={() => setFilter(f.id)}
                aria-pressed={filter === f.id}
                className={`ring-focus h-[30px] rounded-lg border px-2.5 text-[13px] cursor-pointer ${
                  filter === f.id
                    ? "border-[var(--color-accent)]/60 bg-[var(--color-accent)]/12 text-[var(--color-accent)]"
                    : "border-[var(--color-border-strong)] text-[var(--color-fg-2)] hover:bg-[var(--color-surface-2)]"
                }`}
              >
                {f.label}
              </button>
            ))}
          </div>
          <div className="scroll-thin grid min-h-0 flex-1 grid-cols-1 auto-rows-min gap-0.5 overflow-y-auto px-2 pb-4">
            {visible.map((s) => (
              <RunRow key={s.id} run={s} active={s.id === selected} onClick={() => open(s.id)} />
            ))}
            {visible.length === 0 && (
              <p className="px-3 py-8 text-center text-[13px] text-[var(--color-faint)]">
                {sessions.length === 0 ? "No runs here yet." : "No runs match."}
              </p>
            )}
          </div>
        </aside>
      )}

      {showDetail && (
        <div className="flex min-h-0 min-w-0 flex-1 flex-col">
          {isMobile && (
            <div className="shrink-0 border-b border-[var(--color-border)] px-2 py-1.5">
              <Button
                size="sm"
                variant="ghost"
                onClick={() => {
                  setSelected(null);
                  setComposing(false);
                }}
              >
                <ArrowLeft className="size-3.5" /> Runs
              </Button>
            </div>
          )}
          {selected ? (
            <SessionView
              key={selected}
              sessionId={selected}
              initial={initial}
              onCancelled={loadSessions}
              onResumed={(s) => {
                setInitial(s);
                setSelected(s.id);
                void loadSessions();
              }}
              onOpenSession={open}
            />
          ) : (
            <div className="scroll-thin min-h-0 flex-1 overflow-y-auto">
              <div className="mx-auto grid max-w-[900px] gap-5 px-4 py-8 md:py-[12vh]">
                <div className="text-center">
                  <h2 className="text-[24px] font-medium tracking-[-0.015em] md:text-[28px]">
                    What should happen in {project.name}?
                  </h2>
                  <p className="mt-1.5 text-[14px] text-[var(--color-muted)]">
                    The agent works in this folder. You&apos;ll see each step as it happens.
                  </p>
                </div>
                <AgentComposer
                  project={project.name}
                  providers={providers}
                  busy={busy}
                  error={error}
                  onSubmit={submit}
                  seed={seed}
                />
                <div className="flex flex-wrap gap-2">
                  {SUGGESTIONS.map((t) => (
                    <button
                      key={t}
                      onClick={() => setSeed({ text: t, n: Date.now() })}
                      className="ring-focus rounded-full border border-[var(--color-border-strong)] px-3 py-1.5 text-[13px] text-[var(--color-fg-2)] hover:bg-[var(--color-surface-2)] hover:text-[var(--color-foreground)] cursor-pointer"
                    >
                      {t}
                    </button>
                  ))}
                </div>
              </div>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
