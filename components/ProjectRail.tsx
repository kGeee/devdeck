"use client";

import { useEffect, useRef, useState } from "react";
import { Plus, Loader2, X, Search, Home, Activity, Share2, Database } from "lucide-react";
import type { GitSummary, ProjectView } from "@/lib/types";
import { Avatar } from "./ui";

/** Top-level surfaces. "workspace" is the per-project view; the others are
 *  cross-project and ignore the rail selection. */
export type HubView = "home" | "workspace" | "runs" | "graph" | "memory";

export const HUB_VIEWS: { id: Exclude<HubView, "workspace">; label: string; icon: typeof Home }[] = [
  { id: "home", label: "Home", icon: Home },
  { id: "runs", label: "Runs", icon: Activity },
  { id: "graph", label: "Activity", icon: Share2 },
  { id: "memory", label: "Memory", icon: Database },
];

/**
 * Persistent rail: brand, search, the four hub views and the project list.
 * Laid out like the native app's rail (devdeck-rs/src/ui/mod.rs). Deliberately
 * dumb: it renders what it is given and never fetches.
 */
export default function ProjectRail({
  projects,
  summaries,
  selected,
  onSelect,
  onAdd,
  adding,
  addError,
  view,
  onViewChange,
  liveAgents,
  needsYou,
  spentToday,
}: {
  projects: ProjectView[];
  summaries: Record<string, GitSummary>;
  selected: string | null;
  onSelect: (name: string) => void;
  onAdd: (path: string) => Promise<void>;
  adding: boolean;
  addError: string | null;
  view: HubView;
  onViewChange: (view: HubView) => void;
  /** Count of in-flight agent runs, shown on Runs. */
  liveAgents: number;
  /** Runs that need a look, shown on Home. */
  needsYou: number;
  spentToday: number;
}) {
  const [showAdd, setShowAdd] = useState(false);
  const [newPath, setNewPath] = useState("");
  const [filter, setFilter] = useState("");
  const searchRef = useRef<HTMLInputElement>(null);

  // ⌘K focuses search, as in the native app.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        searchRef.current?.focus();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const q = filter.trim().toLowerCase();
  const visible = q ? projects.filter((p) => p.name.toLowerCase().includes(q)) : projects;

  return (
    <aside className="flex h-full w-[264px] shrink-0 flex-col gap-[18px] border-r border-[var(--color-border)] bg-[var(--color-rail)] px-2.5 pt-3.5 md:w-[232px]">
      <div className="flex items-center gap-2.5 px-2 pt-1">
        <span className="grid size-[26px] place-items-center rounded-lg bg-[linear-gradient(140deg,#7aa2ff,#4f7cf0)] text-[13px] font-bold text-[var(--color-accent-fg)]">
          D
        </span>
        <b className="font-semibold tracking-[-0.01em]">DevDeck</b>
      </div>

      <label className="flex items-center gap-2 rounded-lg border border-[var(--color-border)] bg-[var(--color-surface)] px-2.5 py-[7px] text-[13px] text-[var(--color-faint)] focus-within:border-[var(--color-border-strong)]">
        <Search className="size-4 shrink-0" />
        <input
          ref={searchRef}
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && visible[0]) {
              onSelect(visible[0].name);
              setFilter("");
              searchRef.current?.blur();
            }
            if (e.key === "Escape") setFilter("");
          }}
          placeholder="Search projects…"
          spellCheck={false}
          aria-label="Search projects"
          className="min-w-0 flex-1 bg-transparent text-[var(--color-foreground)] outline-none placeholder:text-[var(--color-faint)]"
        />
        <kbd className="hidden rounded-[5px] border border-b-2 border-[var(--color-border-strong)] bg-[var(--color-surface-2)] px-[5px] font-mono text-[11px] text-[var(--color-muted-2)] md:inline">
          ⌘K
        </kbd>
      </label>

      <nav aria-label="Hub" className="grid gap-0.5">
        {HUB_VIEWS.map((v) => {
          const on = view === v.id;
          const Icon = v.icon;
          return (
            <button
              key={v.id}
              onClick={() => onViewChange(v.id)}
              aria-current={on ? "page" : undefined}
              className={`ring-focus flex items-center gap-2.5 rounded-lg px-2.5 py-[7px] text-left text-[13.5px] cursor-pointer transition-colors ${
                on
                  ? "bg-[var(--color-surface-2)] text-[var(--color-foreground)]"
                  : "text-[var(--color-fg-2)] hover:bg-[var(--color-surface)]"
              }`}
            >
              <Icon className="size-4 shrink-0" strokeWidth={1.75} />
              {v.label}
              {v.id === "home" && needsYou > 0 && (
                <span className="dd-count need ml-auto">{needsYou}</span>
              )}
              {v.id === "runs" && liveAgents > 0 && (
                <span className="dd-count live ml-auto">{liveAgents} live</span>
              )}
            </button>
          );
        })}
      </nav>

      <div className="flex min-h-0 flex-1 flex-col gap-1.5">
        <div className="flex items-center justify-between px-2.5">
          <span className="dd-label">Projects</span>
          <button
            onClick={() => setShowAdd((v) => !v)}
            aria-label="Add project"
            title="Add project"
            className="ring-focus grid size-6 place-items-center rounded-md text-[var(--color-faint)] hover:bg-[var(--color-surface)] hover:text-[var(--color-foreground)] cursor-pointer"
          >
            <Plus className="size-3.5" />
          </button>
        </div>

        {showAdd && (
          <form
            className="slide-up px-1"
            onSubmit={async (e) => {
              e.preventDefault();
              if (!newPath.trim() || adding) return;
              await onAdd(newPath.trim());
              setNewPath("");
              setShowAdd(false);
            }}
          >
            <div className="flex gap-1.5">
              <input
                autoFocus
                value={newPath}
                onChange={(e) => setNewPath(e.target.value)}
                placeholder="~/code/my-app"
                spellCheck={false}
                autoComplete="off"
                aria-label="Project folder path"
                className="ring-focus min-w-0 flex-1 rounded-lg border border-[var(--color-border-strong)] bg-[var(--color-surface)] px-2 py-1.5 font-mono text-xs outline-none placeholder:text-[var(--color-faint)]"
              />
              <button
                type="submit"
                disabled={adding || !newPath.trim()}
                className="ring-focus grid size-[30px] place-items-center rounded-lg bg-[var(--color-accent)] text-[var(--color-accent-fg)] disabled:opacity-45 cursor-pointer"
                aria-label="Add"
              >
                {adding ? <Loader2 className="size-3.5 spin" /> : <Plus className="size-3.5" />}
              </button>
              <button
                type="button"
                onClick={() => setShowAdd(false)}
                aria-label="Cancel"
                className="ring-focus grid size-[30px] place-items-center rounded-lg border border-[var(--color-border-strong)] text-[var(--color-muted-2)] hover:text-[var(--color-foreground)] cursor-pointer"
              >
                <X className="size-3.5" />
              </button>
            </div>
            {addError && <p className="mt-1.5 text-[11px] text-[var(--color-red)]">{addError}</p>}
          </form>
        )}

        <nav aria-label="Projects" className="scroll-thin -mx-1 grid min-h-0 flex-1 grid-cols-1 auto-rows-min gap-px overflow-y-auto px-1">
          {visible.map((p) => {
            const git = summaries[p.name];
            const on = view === "workspace" && selected === p.name;
            const serving = p.state.status === "running" || p.state.status === "starting";
            return (
              <button
                key={p.name}
                onClick={() => onSelect(p.name)}
                aria-current={on ? "page" : undefined}
                title={p.path}
                className={`ring-focus flex items-center gap-2.5 rounded-lg px-2.5 py-1.5 text-left text-[13px] cursor-pointer transition-colors ${
                  on
                    ? "bg-[var(--color-surface-2)] text-[var(--color-foreground)]"
                    : "text-[var(--color-fg-2)] hover:bg-[var(--color-surface)]"
                }`}
              >
                <Avatar name={p.name} />
                <span className="min-w-0 flex-1 truncate">{p.name}</span>
                {serving && (
                  <span
                    className="status-pulse size-[7px] shrink-0 rounded-full bg-[var(--color-ok)]"
                    title="Dev server running"
                  />
                )}
                {git?.dirty ? (
                  <span className="font-mono text-[11px] tabular-nums text-[var(--color-amber)]">
                    {git.dirty}
                  </span>
                ) : null}
              </button>
            );
          })}
          {visible.length === 0 && (
            <p className="px-3 py-6 text-center text-xs text-[var(--color-faint)]">
              {q ? "No projects match." : "No projects found."}
            </p>
          )}
        </nav>
      </div>

      <div className="safe-b flex items-center justify-between border-t border-[var(--color-border)] px-2.5 py-2.5 text-xs text-[var(--color-muted-2)]">
        <span>
          Spent today{" "}
          <b className="ml-1 font-medium text-[var(--color-foreground)]">${spentToday.toFixed(2)}</b>
        </span>
        <span className="font-mono text-[11px] text-[var(--color-faint)]">
          {projects.length} projects
        </span>
      </div>
    </aside>
  );
}
