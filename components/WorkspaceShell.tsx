"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Layers, FolderGit2 } from "lucide-react";
import type { GitSummary, ProjectView } from "@/lib/types";
import ProjectRail, { HUB_VIEWS, type HubView } from "./ProjectRail";
import HomePane, { needsALook } from "./HomePane";
import type { AgentSessionSummary } from "@/lib/agents/types";
import WorkspaceHeader from "./WorkspaceHeader";
import LogDock from "./LogDock";
import OverviewPane from "./panes/OverviewPane";
import ChangesPane from "./panes/ChangesPane";
import BranchesPane from "./panes/BranchesPane";
import PullRequestsPane from "./panes/PullRequestsPane";
import ScriptsPane from "./panes/ScriptsPane";
import DesignPane from "./panes/DesignPane";
import AgentsPane from "./agents/AgentsPane";
import AllRunsPane from "./agents/AllRunsPane";
import GraphPane from "./agents/GraphPane";
import MemoryPane from "./memory/MemoryPane";
import ConfirmDialog from "./ConfirmDialog";
import { EmptyState } from "./ui";

const PROCESS_POLL_MS = 2000;
/** Git state is subprocess-backed; the server caches it for 30s anyway. */
const GIT_POLL_MS = 20000;

const TABS = [
  { id: "overview", label: "Overview" },
  { id: "changes", label: "Changes" },
  { id: "branches", label: "Branches" },
  { id: "prs", label: "Pull requests" },
  { id: "scripts", label: "Scripts" },
  { id: "design", label: "Code map" },
  { id: "agents", label: "Agents" },
] as const;

type TabId = (typeof TABS)[number]["id"];

export default function WorkspaceShell() {
  const [projects, setProjects] = useState<ProjectView[]>([]);
  const [summaries, setSummaries] = useState<Record<string, GitSummary>>({});
  const [loaded, setLoaded] = useState(false);
  const [selected, setSelected] = useState<string | null>(null);
  const [tab, setTab] = useState<TabId>("overview");
  const [view, setView] = useState<HubView>("home");
  /** Every run, live and archived — Home, the rail counts and spend. */
  const [sessions, setSessions] = useState<AgentSessionSummary[]>([]);
  const [busy, setBusy] = useState<Record<string, boolean>>({});
  const [adding, setAdding] = useState(false);
  const [addError, setAddError] = useState<string | null>(null);
  const [dockOpen, setDockOpen] = useState(false);
  const [dockHeight, setDockHeight] = useState(220);
  /** Rail visibility on phones, where it is an overlay rather than a column. */
  const [railOpen, setRailOpen] = useState(false);
  /** Bumped to tell the active pane its project's git state changed. */
  const [gitNonce, setGitNonce] = useState(0);

  const selectedRef = useRef(selected);
  selectedRef.current = selected;

  /* ── Data loading ─────────────────────────────────────────────────────── */

  const loadProjects = useCallback(async () => {
    try {
      const res = await fetch("/api/projects", { cache: "no-store" });
      if (!res.ok) return;
      const data = await res.json();
      setProjects(data.projects);
      // Default to the first project once, on initial load.
      if (!selectedRef.current && data.projects.length > 0) {
        setSelected(data.projects[0].name);
      }
    } catch {
      /* transient; the next poll retries */
    } finally {
      setLoaded(true);
    }
  }, []);

  const loadSummaries = useCallback(async () => {
    try {
      const res = await fetch("/api/git/summary", { cache: "no-store" });
      if (!res.ok) return;
      const data = await res.json();
      const map: Record<string, GitSummary> = {};
      for (const s of data.summaries as GitSummary[]) map[s.name] = s;
      setSummaries(map);
    } catch {
      /* transient */
    }
  }, []);

  useEffect(() => {
    loadProjects();
    const t = setInterval(loadProjects, PROCESS_POLL_MS);
    return () => clearInterval(t);
  }, [loadProjects]);

  useEffect(() => {
    loadSummaries();
    const t = setInterval(loadSummaries, GIT_POLL_MS);
    return () => clearInterval(t);
  }, [loadSummaries]);

  /* Runs for Home and the rail counts. History is read from disk on the
     server, so this polls slower than the process list. */
  const loadSessions = useCallback(async () => {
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
    loadSessions();
    const t = setInterval(loadSessions, 5000);
    return () => clearInterval(t);
  }, [loadSessions]);

  const liveAgents = sessions.filter(
    (s) => s.status === "running" || s.status === "starting"
  ).length;
  const needsYou = needsALook(sessions).length;
  const spentToday = useMemo(() => {
    const midnight = new Date();
    midnight.setHours(0, 0, 0, 0);
    return sessions
      .filter((s) => s.startedAt >= midnight.getTime())
      .reduce((n, s) => n + (s.costUsd ?? 0), 0);
  }, [sessions]);

  /** Called by panes after a write so the rail and sibling panes catch up. */
  const refreshGit = useCallback(() => {
    setGitNonce((n) => n + 1);
    void loadSummaries();
  }, [loadSummaries]);

  /* ── Selection persists in the URL hash so a reload keeps your place ──── */

  useEffect(() => {
    const fromHash = () => {
      const raw = window.location.hash.slice(1);
      if (!raw) return;
      // "#/runs" is a hub view; "#name/tab" is a project.
      if (raw.startsWith("/")) {
        const v = raw.slice(1) as HubView;
        if (HUB_VIEWS.some((x) => x.id === v)) setView(v);
        return;
      }
      const [name, t] = raw.split("/");
      if (name) {
        setSelected(decodeURIComponent(name));
        setView("workspace");
      }
      if (t && TABS.some((x) => x.id === t)) setTab(t as TabId);
    };
    fromHash();
    window.addEventListener("hashchange", fromHash);
    return () => window.removeEventListener("hashchange", fromHash);
  }, []);

  useEffect(() => {
    const next =
      view !== "workspace"
        ? `#/${view}`
        : selected
          ? `#${encodeURIComponent(selected)}/${tab}`
          : "";
    if (!next) return;
    if (window.location.hash !== next) {
      window.history.replaceState(null, "", next);
    }
  }, [selected, tab, view]);

  /* ── Actions ──────────────────────────────────────────────────────────── */

  const act = useCallback(
    async (name: string, action: "start" | "stop") => {
      setBusy((b) => ({ ...b, [name]: true }));
      setProjects((ps) =>
        ps.map((p) =>
          p.name === name && action === "start"
            ? { ...p, state: { ...p.state, status: "starting" } }
            : p
        )
      );
      try {
        await fetch(`/api/projects/${encodeURIComponent(name)}/${action}`, {
          method: "POST",
        });
      } catch {
        /* surfaced via polling */
      } finally {
        await loadProjects();
        setBusy((b) => ({ ...b, [name]: false }));
      }
      if (action === "start") setDockOpen(true);
    },
    [loadProjects]
  );

  const open = useCallback(async (name: string, target: "editor" | "finder") => {
    await fetch(`/api/projects/${encodeURIComponent(name)}/open`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ target }),
    });
  }, []);

  const addProject = useCallback(
    async (path: string) => {
      setAdding(true);
      setAddError(null);
      try {
        const res = await fetch("/api/projects", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ path }),
        });
        const data = await res.json().catch(() => ({}));
        if (!res.ok) throw new Error(data?.error ?? `HTTP ${res.status}`);
        await loadProjects();
        await loadSummaries();
        if (data?.project?.name) setSelected(data.project.name);
      } catch (e) {
        setAddError(e instanceof Error ? e.message : "Failed to add project");
      } finally {
        setAdding(false);
      }
    },
    [loadProjects, loadSummaries]
  );

  const [removeTarget, setRemoveTarget] = useState<string | null>(null);

  const removeProject = useCallback(
    async (name: string) => {
      await fetch(`/api/projects/${encodeURIComponent(name)}`, {
        method: "DELETE",
      });
      setRemoveTarget(null);
      setSelected(null);
      await loadProjects();
    },
    [loadProjects]
  );

  const setPort = useCallback(
    async (name: string, port: number | null) => {
      const res = await fetch(`/api/projects/${encodeURIComponent(name)}`, {
        method: "PATCH",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ port }),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) throw new Error(data?.error ?? `HTTP ${res.status}`);
      // Reflect immediately; it takes effect on the next start.
      setProjects((ps) =>
        ps.map((p) => (p.name === name ? { ...p, portOverride: port } : p))
      );
    },
    []
  );

  const project = useMemo(
    () => projects.find((p) => p.name === selected) ?? null,
    [projects, selected]
  );

  /* ── Render ───────────────────────────────────────────────────────────── */

  return (
    <div className="flex h-dvh overflow-hidden">
      {/* Below md the rail slides in over the content; at md and up it is a
          static column and the backdrop never renders. */}
      {railOpen && (
        <button
          aria-label="Close project list"
          onClick={() => setRailOpen(false)}
          className="fixed inset-x-0 top-0 bottom-[calc(58px+env(safe-area-inset-bottom))] z-30 bg-black/60 backdrop-blur-[2px] md:hidden fade-in"
        />
      )}
      <div
        // `invisible` when closed so a drawer parked off-screen cannot still be
        // tabbed into; md: restores it as a normal column.
        className={`safe-l safe-t fixed top-0 bottom-[calc(58px+env(safe-area-inset-bottom))] left-0 z-40 md:bottom-auto transition-transform duration-200 md:visible md:static md:z-auto md:translate-x-0 ${
          railOpen ? "translate-x-0" : "invisible -translate-x-full"
        }`}
      >
        <ProjectRail
          projects={projects}
          summaries={summaries}
          selected={selected}
          onSelect={(name) => {
            setSelected(name);
            setView("workspace");
            setRailOpen(false);
          }}
          onAdd={addProject}
          adding={adding}
          addError={addError}
          view={view}
          onViewChange={(v) => {
            setView(v);
            setRailOpen(false);
          }}
          liveAgents={liveAgents}
          needsYou={needsYou}
          spentToday={spentToday}
        />
      </div>

      {/* Notch inset lives here, once, rather than on every header: the
          .safe-* helpers are unlayered CSS, so on a header they would
          override its own top padding. */}
      <div className="safe-r safe-t flex min-w-0 flex-1 flex-col">
        {view === "home" ? (
          <HomePane
            projects={projects}
            summaries={summaries}
            sessions={sessions}
            defaultProject={selected}
            onOpenProject={(name, t) => {
              setSelected(name);
              if (t) setTab(t);
              setView("workspace");
            }}
            onOpenRuns={() => setView("runs")}
            onStarted={loadSessions}
          />
        ) : view === "graph" ? (
          <GraphPane />
        ) : view === "runs" ? (
          <AllRunsPane />
        ) : view === "memory" ? (
          <MemoryPane />
        ) : project ? (
          <>
            <WorkspaceHeader
              project={project}
              branch={summaries[project.name]?.branch ?? null}
              busy={!!busy[project.name]}
              dockOpen={dockOpen}
              onStart={() => act(project.name, "start")}
              onStop={() => act(project.name, "stop")}
              onOpen={(t) => open(project.name, t)}
              onRemove={() => setRemoveTarget(project.name)}
              onToggleDock={() => setDockOpen((v) => !v)}
              onSetPort={(port) => setPort(project.name, port)}
            />

            {/* Plain buttons with aria-current rather than role="tab": the full
                tablist pattern needs roving tabindex + arrow keys, and a
                half-implemented ARIA contract reads worse than honest markup. */}
            <nav
              aria-label="Project sections"
              className="scroll-thin tap-lg flex shrink-0 items-center gap-[22px] overflow-x-auto border-b border-[var(--color-border)] px-4 md:px-7"
            >
              {TABS.map((t) => {
                const active = tab === t.id;
                const badge =
                  t.id === "changes"
                    ? (summaries[project.name]?.dirty ?? 0)
                    : 0;
                return (
                  <button
                    key={t.id}
                    aria-current={active ? "true" : undefined}
                    onClick={() => setTab(t.id)}
                    className={`ring-focus relative flex shrink-0 items-center gap-[7px] pb-[11px] pt-1 text-[14px] transition-colors cursor-pointer ${
                      active
                        ? "text-[var(--color-foreground)]"
                        : "text-[var(--color-muted-2)] hover:text-[var(--color-fg-2)]"
                    }`}
                  >
                    {t.label}
                    {badge > 0 && (
                      <span className="dd-count">{badge}</span>
                    )}
                    <span
                      aria-hidden
                      className={`absolute inset-x-0 -bottom-px h-0.5 rounded-full ${
                        active ? "bg-[var(--color-accent)]" : "bg-transparent"
                      }`}
                    />
                  </button>
                );
              })}
            </nav>

            {/* Panes are keyed by project so switching resets their state.
                The agents pane owns its own scroll regions (tree and feed
                scroll independently), so it opts out of the shared overflow. */}
            <main
              className={
                tab === "agents" || tab === "design"
                  ? "flex min-h-0 flex-1 flex-col overflow-hidden"
                  : "scroll-thin min-h-0 flex-1 overflow-y-auto"
              }
            >
              {tab === "overview" && (
                <OverviewPane
                  key={`${project.name}-overview`}
                  project={project}
                  nonce={gitNonce}
                  onGoToTab={setTab}
                />
              )}
              {tab === "changes" && (
                <ChangesPane
                  key={`${project.name}-changes`}
                  project={project}
                  nonce={gitNonce}
                  onChanged={refreshGit}
                />
              )}
              {tab === "branches" && (
                <BranchesPane
                  key={`${project.name}-branches`}
                  project={project}
                  nonce={gitNonce}
                  onChanged={refreshGit}
                />
              )}
              {tab === "prs" && (
                <PullRequestsPane
                  key={`${project.name}-prs`}
                  project={project}
                  onChanged={refreshGit}
                />
              )}
              {tab === "scripts" && (
                <ScriptsPane key={`${project.name}-scripts`} project={project} />
              )}
              {tab === "design" && (
                <DesignPane key={`${project.name}-design`} project={project} />
              )}
              {tab === "agents" && (
                <AgentsPane key={`${project.name}-agents`} project={project} />
              )}
            </main>
          </>
        ) : (
          <div className="grid flex-1 place-items-center">
            <EmptyState
              icon={<Layers className="size-7" />}
              title={loaded ? "Select a project" : "Loading projects…"}
              hint={
                loaded
                  ? "Pick one from the left, or add a folder that isn't in the scanned root."
                  : undefined
              }
            />
          </div>
        )}

        {/* Mounted once, outside the tab switch, so it survives tab changes.
            Scoped to the workspace view — the dock tails one project's dev
            server, which is meaningless while a cross-project view is open. */}
        <ConfirmDialog
          open={removeTarget != null}
          title={`Remove ${removeTarget ?? ""} from DevDeck?`}
          body="Only the DevDeck entry is removed — the folder and its files stay untouched, and you can add it back any time."
          confirmLabel="Remove"
          onConfirm={() => removeTarget && removeProject(removeTarget)}
          onCancel={() => setRemoveTarget(null)}
        />

        {view === "workspace" && (
        <LogDock
          projectName={project?.name ?? null}
          open={dockOpen}
          height={dockHeight}
          onToggle={() => setDockOpen((v) => !v)}
          onResize={setDockHeight}
        />
        )}

        <MobileTabs
          view={view}
          railOpen={railOpen}
          needsYou={needsYou}
          liveAgents={liveAgents}
          onView={(v) => {
            setView(v);
            setRailOpen(false);
          }}
          onProjects={() => setRailOpen((o) => !o)}
        />
      </div>
    </div>
  );
}

/**
 * Phones get the hub as a bottom tab bar, where a thumb can reach it; the
 * project list is the fifth tab and opens the rail as a drawer.
 */
function MobileTabs({
  view,
  railOpen,
  needsYou,
  liveAgents,
  onView,
  onProjects,
}: {
  view: HubView;
  railOpen: boolean;
  needsYou: number;
  liveAgents: number;
  onView: (v: HubView) => void;
  onProjects: () => void;
}) {
  const item = (on: boolean) =>
    `ring-focus relative flex flex-1 flex-col items-center gap-1 pt-2 pb-1.5 text-[11px] cursor-pointer ${
      on ? "text-[var(--color-foreground)]" : "text-[var(--color-muted-2)]"
    }`;
  return (
    <nav
      aria-label="Hub"
      className="safe-b relative z-50 flex shrink-0 border-t border-[var(--color-border)] bg-[var(--color-rail)] md:hidden"
    >
      {HUB_VIEWS.map((v) => {
        const Icon = v.icon;
        const on = !railOpen && view === v.id;
        const badge =
          v.id === "home" && needsYou > 0 ? (
            <span className="dd-count need absolute top-1 left-1/2 ml-2 !px-1.5 !text-[10px]">{needsYou}</span>
          ) : v.id === "runs" && liveAgents > 0 ? (
            <span className="status-pulse absolute top-2 left-1/2 ml-2.5 size-2 rounded-full bg-[var(--color-amber)]" />
          ) : null;
        return (
          <button key={v.id} onClick={() => onView(v.id)} aria-current={on ? "page" : undefined} className={item(on)}>
            <Icon className="size-5" strokeWidth={1.75} />
            {v.label}
            {badge}
          </button>
        );
      })}
      <button onClick={onProjects} aria-expanded={railOpen} className={item(railOpen || view === "workspace")}>
        <FolderGit2 className="size-5" strokeWidth={1.75} />
        Projects
      </button>
    </nav>
  );
}
