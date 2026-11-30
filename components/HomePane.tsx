"use client";

import { useEffect, useMemo, useState } from "react";
import { ArrowUp, Check, ChevronDown, Eye, Pencil, RotateCcw, X, Zap } from "lucide-react";
import type { GitSummary, ProjectView } from "@/lib/types";
import type { AgentProvider, AgentSessionSummary, ProviderInfo } from "@/lib/agents/types";
import { Avatar, Button } from "./ui";
import { relativeTime } from "./format";
import { PROVIDER_LABEL } from "./agents/shared";

const DAY = 24 * 60 * 60 * 1000;

const MODES = [
  { id: "plan", label: "Just look", icon: Eye },
  { id: "edit", label: "Make changes", icon: Pencil },
  { id: "full", label: "Full access", icon: Zap },
] as const;
type Mode = (typeof MODES)[number]["id"];

/** Runs that ended badly in the last day and nobody has looked at since. */
export function needsALook(sessions: AgentSessionSummary[], now = Date.now()) {
  return sessions.filter(
    (s) => s.status === "failed" && (s.endedAt ?? s.startedAt) > now - DAY
  );
}

/**
 * The landing screen, after the native app's Home (devdeck-rs/src/ui/home.rs):
 * one box to start work anywhere, then what needs you, what's working, what
 * finished, and where each project stands.
 */
export default function HomePane({
  projects,
  summaries,
  sessions,
  defaultProject,
  onOpenProject,
  onOpenRuns,
  onStarted,
}: {
  projects: ProjectView[];
  summaries: Record<string, GitSummary>;
  sessions: AgentSessionSummary[];
  defaultProject: string | null;
  onOpenProject: (name: string, tab?: "overview" | "changes" | "agents") => void;
  onOpenRuns: () => void;
  onStarted: () => void;
}) {
  const now = Date.now();
  const waiting = needsALook(sessions, now);
  const working = sessions.filter((s) => s.status === "running" || s.status === "starting");
  const finished = sessions
    .filter((s) => s.status === "succeeded" && (s.endedAt ?? 0) > now - 3 * DAY)
    .slice(0, 5);

  const dirtyTotal = Object.values(summaries).reduce((n, s) => n + (s.dirty ?? 0), 0);
  const dirtyProjects = Object.values(summaries).filter((s) => s.dirty > 0).length;
  const unpushed = Object.values(summaries).filter(
    // ahead is null when the branch has no upstream at all.
    (s) => s.isRepo && !s.detached && !s.unborn && (s.ahead == null || s.ahead > 0)
  ).length;
  const serving = projects.filter(
    (p) => p.state.status === "running" || p.state.status === "starting"
  ).length;
  const busiest = Object.values(summaries)
    .filter((s) => s.dirty > 0)
    .sort((a, b) => b.dirty - a.dirty)
    .slice(0, 4);

  const date = new Date().toLocaleDateString(undefined, {
    weekday: "long",
    day: "numeric",
    month: "long",
  });

  return (
    <div className="scroll-thin min-h-0 flex-1 overflow-y-auto">
      <div className="mx-auto grid max-w-[1280px] gap-6 px-4 py-5 md:px-7 md:py-6">
        <header>
          <h1 className="text-[22px] font-semibold tracking-[-0.015em]">Home</h1>
          <p className="mt-0.5 text-[13.5px] text-[var(--color-muted-2)]">
            {date}
            {waiting.length > 0 && ` · ${waiting.length} need${waiting.length === 1 ? "s" : ""} a look`}
          </p>
        </header>

        <Composer
          projects={projects}
          defaultProject={defaultProject}
          onStarted={(name) => {
            onStarted();
            onOpenProject(name, "agents");
          }}
        />

        <div className="grid gap-6 lg:grid-cols-[minmax(0,1.35fr)_minmax(0,1fr)]">
          <div className="grid content-start gap-6">
            <Section title="Needs a look" hint={waiting.length ? "Runs that stopped short" : "Nothing is waiting on you"}>
              {waiting.map((s) => (
                <div
                  key={s.id}
                  className="dd-card border-l-[3px] border-l-[var(--color-red)] p-4"
                >
                  <div className="flex flex-wrap items-center gap-2 text-[12.5px] text-[var(--color-muted-2)]">
                    <span className="dd-chip danger">
                      <X className="size-3" /> Failed
                    </span>
                    {s.project} · {relativeTime(s.endedAt ?? s.startedAt)}
                  </div>
                  <p className="mt-2.5 line-clamp-2 text-[14px]">{s.prompt}</p>
                  {s.activity && (
                    <p className="mt-1 truncate text-[13px] text-[var(--color-muted-2)]">{s.activity}</p>
                  )}
                  <div className="mt-3 flex flex-wrap gap-2">
                    <Button variant="primary" onClick={() => onOpenProject(s.project, "agents")}>
                      <RotateCcw className="size-3.5" /> Open run
                    </Button>
                  </div>
                </div>
              ))}
            </Section>

            <Section title="Working now" hint={working.length ? `${working.length} running` : "No agents running"}>
              {working.map((s) => (
                <button
                  key={s.id}
                  onClick={() => onOpenProject(s.project, "agents")}
                  className="dd-card ring-focus block p-4 text-left cursor-pointer hover:border-[var(--color-border-strong)]"
                >
                  <div className="flex items-center gap-2 text-[12.5px] text-[var(--color-muted-2)]">
                    <span className="dd-chip warn">
                      <span className="status-pulse size-1.5 rounded-full bg-current" /> Working
                    </span>
                    {s.project} · {PROVIDER_LABEL[s.provider]} · {s.toolCalls} steps
                  </div>
                  <p className="mt-2.5 line-clamp-2 text-[14px]">{s.prompt}</p>
                  {s.activity && (
                    <p className="mt-1 truncate font-mono text-[12px] text-[var(--color-amber)]">{s.activity}</p>
                  )}
                </button>
              ))}
            </Section>
          </div>

          <div className="grid content-start gap-6">
            <Section
              title="Finished recently"
              hint="Review before you commit"
              action={
                <button onClick={onOpenRuns} className="text-[12.5px] text-[var(--color-muted-2)] hover:text-[var(--color-foreground)] cursor-pointer">
                  All runs
                </button>
              }
            >
              {finished.length > 0 ? (
                <div className="dd-card divide-y divide-[var(--color-border)]">
                  {finished.map((s) => (
                    <div key={s.id} className="flex items-center gap-3 px-4 py-3">
                      <span className="grid size-7 shrink-0 place-items-center rounded-lg bg-[var(--color-ok)]/12 text-[var(--color-ok)]">
                        <Check className="size-4" />
                      </span>
                      <div className="min-w-0 flex-1">
                        <p className="truncate text-[14px]">{s.prompt}</p>
                        <p className="truncate text-[12.5px] text-[var(--color-muted-2)]">
                          {s.project} · {PROVIDER_LABEL[s.provider]} · {s.toolCalls} steps
                          {s.costUsd != null && ` · $${s.costUsd.toFixed(2)}`}
                        </p>
                      </div>
                      <Button onClick={() => onOpenProject(s.project, "changes")}>Review</Button>
                    </div>
                  ))}
                </div>
              ) : (
                <p className="text-[13px] text-[var(--color-faint)]">Nothing finished in the last few days.</p>
              )}
            </Section>

            <Section title="Projects" hint="Where things stand">
              <div className="grid grid-cols-3 gap-3">
                <Stat label="Uncommitted" value={dirtyTotal} sub={`files in ${dirtyProjects} projects`} />
                <Stat label="Not pushed" value={unpushed} sub="branches not on a remote" />
                <Stat label="Dev servers" value={serving} sub="running now" />
              </div>
              {busiest.length > 0 && (
                <div className="dd-card py-1.5">
                  {busiest.map((s) => (
                    <button
                      key={s.name}
                      onClick={() => onOpenProject(s.name, "changes")}
                      className="ring-focus flex w-full items-center gap-3 px-4 py-2 text-left text-[14px] hover:bg-[var(--color-surface-2)] cursor-pointer"
                    >
                      <Avatar name={s.name} size={20} />
                      <span className="min-w-0 flex-1 truncate">{s.name}</span>
                      <span className="font-mono text-[12px] text-[var(--color-amber)]">
                        {s.dirty} changed
                      </span>
                    </button>
                  ))}
                </div>
              )}
            </Section>
          </div>
        </div>
      </div>
    </div>
  );
}

function Section({
  title,
  hint,
  action,
  children,
}: {
  title: string;
  hint?: string;
  action?: React.ReactNode;
  children?: React.ReactNode;
}) {
  return (
    <section className="grid gap-3">
      <div className="flex items-baseline gap-2.5">
        <h2 className="text-[15px] font-medium">{title}</h2>
        {hint && <span className="text-[13px] text-[var(--color-faint)]">{hint}</span>}
        {action && <span className="ml-auto">{action}</span>}
      </div>
      {children}
    </section>
  );
}

function Stat({ label, value, sub }: { label: string; value: number; sub: string }) {
  return (
    <div className="dd-card px-3.5 py-3 md:px-4">
      <p className="text-[12.5px] text-[var(--color-muted-2)]">{label}</p>
      <p className="mt-0.5 text-[24px] font-medium tabular-nums">{value}</p>
      <p className="text-[12px] leading-snug text-[var(--color-muted-2)]">{sub}</p>
    </div>
  );
}

/** "What should an agent do?" — start a run in any project from Home. */
function Composer({
  projects,
  defaultProject,
  onStarted,
}: {
  projects: ProjectView[];
  defaultProject: string | null;
  onStarted: (project: string) => void;
}) {
  const [prompt, setPrompt] = useState("");
  const [project, setProject] = useState<string>(defaultProject ?? "");
  const [mode, setMode] = useState<Mode>("edit");
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [provider, setProvider] = useState<AgentProvider>("claude");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!project && (defaultProject || projects[0])) setProject(defaultProject ?? projects[0].name);
  }, [project, defaultProject, projects]);

  useEffect(() => {
    fetch("/api/agents/providers", { cache: "no-store" })
      .then((r) => (r.ok ? r.json() : { providers: [] }))
      .then((d: { providers: ProviderInfo[] }) => {
        setProviders(d.providers);
        const ready = d.providers.find((p) => p.ready);
        if (ready && !d.providers.find((p) => p.id === "claude")?.ready) setProvider(ready.id);
      })
      .catch(() => {});
  }, []);

  const ready = useMemo(() => providers.find((p) => p.id === provider)?.ready ?? false, [providers, provider]);
  const canSend = prompt.trim().length > 0 && !!project && ready && !busy;

  const send = async () => {
    if (!canSend) return;
    setBusy(true);
    setError(null);
    try {
      const res = await fetch("/api/agents", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ provider, project, prompt: prompt.trim(), mode }),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) throw new Error(data?.error ?? `HTTP ${res.status}`);
      setPrompt("");
      onStarted(project);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Couldn't start the run");
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="dd-card p-4 md:p-5">
      <textarea
        value={prompt}
        onChange={(e) => setPrompt(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
            e.preventDefault();
            void send();
          }
        }}
        rows={2}
        placeholder="What should an agent do? Describe the change, paste an error, or ask a question about a project."
        className="w-full resize-none bg-transparent text-[16px] leading-relaxed outline-none placeholder:text-[var(--color-muted-2)] md:text-[15px]"
      />
      <div className="mt-3 flex flex-wrap items-center gap-2">
        <Select value={project} onChange={setProject} label="Project">
          {projects.map((p) => (
            <option key={p.name} value={p.name}>
              {p.name}
            </option>
          ))}
        </Select>

        <div className="flex rounded-lg border border-[var(--color-border)] bg-[var(--color-background)] p-0.5">
          {MODES.map((m) => {
            const on = m.id === mode;
            const Icon = m.icon;
            return (
              <button
                key={m.id}
                onClick={() => setMode(m.id)}
                aria-pressed={on}
                className={`ring-focus flex items-center gap-1.5 rounded-md px-2.5 py-1 text-[13px] cursor-pointer ${
                  on
                    ? "bg-[var(--color-surface-3)] text-[var(--color-foreground)]"
                    : "text-[var(--color-muted)] hover:text-[var(--color-foreground)]"
                }`}
              >
                <Icon className="size-3.5" />
                <span className={on ? "" : "hidden sm:inline"}>{m.label}</span>
              </button>
            );
          })}
        </div>

        <Select value={provider} onChange={(v) => setProvider(v as AgentProvider)} label="Agent">
          {providers.length === 0 && <option value="claude">Claude</option>}
          {providers.map((p) => (
            <option key={p.id} value={p.id} disabled={!p.ready}>
              {p.label}
              {p.ready ? "" : " (not ready)"}
            </option>
          ))}
        </Select>

        <span className="ml-auto flex items-center gap-2">
          <kbd className="hidden font-mono text-[12px] text-[var(--color-muted-2)] md:inline">⌘ Enter</kbd>
          <Button variant="primary" onClick={send} disabled={!canSend} busy={busy}>
            {!busy && <ArrowUp className="size-3.5" />} Start
          </Button>
        </span>
      </div>
      {error && <p className="mt-2 text-[12.5px] text-[var(--color-red)]">{error}</p>}
    </div>
  );
}

function Select({
  value,
  onChange,
  label,
  children,
}: {
  value: string;
  onChange: (v: string) => void;
  label: string;
  children: React.ReactNode;
}) {
  return (
    <label className="relative inline-flex items-center">
      <select
        aria-label={label}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        className="ring-focus h-8 max-w-[180px] appearance-none truncate rounded-lg border border-[var(--color-border)] bg-[var(--color-background)] pl-3 pr-7 text-[13px] outline-none cursor-pointer"
      >
        {children}
      </select>
      <ChevronDown className="pointer-events-none absolute right-2 size-3.5 text-[var(--color-muted-2)]" />
    </label>
  );
}
