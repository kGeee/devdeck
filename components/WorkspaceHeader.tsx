"use client";

import { useEffect, useState } from "react";
import {
  Play,
  Square,
  ExternalLink,
  Code2,
  FolderOpen,
  Loader2,
  Trash2,
  Terminal,
  Check,
  X,
  GitBranch,
  MoreHorizontal,
} from "lucide-react";
import type { ProjectView } from "@/lib/types";
import { STATUS_META, formatUptime } from "./format";
import { Avatar, Button, IconButton } from "./ui";

export default function WorkspaceHeader({
  project,
  branch,
  busy,
  dockOpen,
  onStart,
  onStop,
  onOpen,
  onRemove,
  onToggleDock,
  onSetPort,
}: {
  project: ProjectView;
  branch: string | null;
  busy: boolean;
  dockOpen: boolean;
  onStart: () => void;
  onStop: () => void;
  onOpen: (target: "editor" | "finder") => void;
  onRemove: () => void;
  onToggleDock: () => void;
  onSetPort: (port: number | null) => Promise<void>;
}) {
  const { state } = project;
  const meta = STATUS_META[state.status];
  const isActive = state.status === "running" || state.status === "starting";
  const port = state.detectedPort ?? project.portOverride ?? project.declaredPort;
  const [menu, setMenu] = useState(false);

  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (state.status !== "running") return;
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, [state.status]);

  const shortPath = project.path.replace(/^\/(Users|home)\/[^/]+/, "~");
  const runCmd = project.devScript
    ? `${project.packageManager ?? "npm"} run ${project.devScript}`
    : null;

  return (
    <header className="flex shrink-0 flex-wrap items-center gap-x-4 gap-y-3 px-4 pb-3 pt-4 md:px-7 md:pt-[18px]">
      <div className="flex min-w-0 basis-full items-center gap-3 sm:basis-0 sm:flex-1">
        <Avatar name={project.name} size={34} />
        <div className="min-w-0">
          <div className="flex min-w-0 items-center gap-2">
            <h2 className="truncate text-[20px] font-medium tracking-[-0.015em]">{project.name}</h2>
            {branch && (
              <span className="dd-chip min-w-0 max-w-[220px]">
                <GitBranch className="size-3 shrink-0" />
                <span className="truncate">{branch}</span>
              </span>
            )}
            {project.framework && <span className="dd-chip hidden sm:inline-flex">{project.framework}</span>}
            {project.manual && <span className="dd-chip hidden sm:inline-flex">manual</span>}
          </div>
          <p className="mt-0.5 truncate font-mono text-[12.5px] text-[var(--color-muted-2)]">
            {shortPath}
            {runCmd && <span className="hidden sm:inline"> · {runCmd}</span>}
          </p>
        </div>
      </div>

      <div className="flex shrink-0 items-center gap-2">
        <span className="hidden items-center gap-2 px-1 text-[13px] text-[var(--color-muted-2)] lg:inline-flex">
          <span
            className={`size-[7px] rounded-full ${meta.dot} ${isActive ? "status-pulse" : ""}`}
          />
          {state.status === "running"
            ? `Dev server up ${formatUptime(state.startedAt, now)}`
            : `Dev server ${meta.label.toLowerCase()}`}
        </span>
        {project.runnable && (
          <PortControl
            effectivePort={port}
            override={project.portOverride}
            detected={state.detectedPort}
            isActive={isActive}
            onSetPort={onSetPort}
          />
        )}

        {project.runnable &&
          (isActive ? (
            <Button variant="danger" onClick={onStop} busy={busy}>
              {!busy && <Square className="size-3 fill-current" />}
              Stop
            </Button>
          ) : (
            <Button variant="primary" onClick={onStart} busy={busy}>
              {!busy && <Play className="size-3.5" />}
              Start
            </Button>
          ))}

        {port && state.status === "running" ? (
          <a
            href={`http://localhost:${port}`}
            target="_blank"
            rel="noreferrer"
            aria-label={`Open localhost:${port}`}
            title={`Open localhost:${port}`}
            className="ring-focus grid size-8 place-items-center rounded-lg border border-[var(--color-border-strong)] text-[var(--color-muted)] transition-colors hover:bg-[var(--color-surface-2)] hover:text-[var(--color-foreground)]"
          >
            <ExternalLink className="size-4" />
          </a>
        ) : null}

        <span className="hidden sm:inline-flex">
          <Button onClick={() => onOpen("editor")}>
            <Code2 className="size-3.5" /> Open in editor
          </Button>
        </span>
        <IconButton label="Logs" onClick={onToggleDock} active={dockOpen}>
          <Terminal className="size-4" />
        </IconButton>

        <div className="relative">
          <IconButton label="More" onClick={() => setMenu((m) => !m)} active={menu}>
            <MoreHorizontal className="size-4" />
          </IconButton>
          {menu && (
            <>
              <button aria-label="Close menu" className="fixed inset-0 z-40 cursor-default" onClick={() => setMenu(false)} />
              <div className="dd-card fade-in absolute right-0 top-10 z-50 grid w-48 gap-0.5 p-1">
                <MenuItem icon={<Code2 className="size-3.5" />} onClick={() => { setMenu(false); onOpen("editor"); }}>
                  Open in editor
                </MenuItem>
                <MenuItem icon={<FolderOpen className="size-3.5" />} onClick={() => { setMenu(false); onOpen("finder"); }}>
                  Reveal in Finder
                </MenuItem>
                {project.manual && (
                  <MenuItem danger icon={<Trash2 className="size-3.5" />} onClick={() => { setMenu(false); onRemove(); }}>
                    Remove from DevDeck
                  </MenuItem>
                )}
              </div>
            </>
          )}
        </div>
      </div>
    </header>
  );
}

function MenuItem({
  icon,
  children,
  onClick,
  danger,
}: {
  icon: React.ReactNode;
  children: React.ReactNode;
  onClick: () => void;
  danger?: boolean;
}) {
  return (
    <button
      onClick={onClick}
      className={`ring-focus flex items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-[13px] cursor-pointer hover:bg-[var(--color-surface-2)] ${
        danger ? "text-[var(--color-red)]" : "text-[var(--color-fg-2)]"
      }`}
    >
      {icon}
      {children}
    </button>
  );
}

/**
 * Dev port. Shows the detected port while running, otherwise the configured
 * one; click to pin the project to a fixed port, which takes effect on the
 * next start.
 */
function PortControl({
  effectivePort,
  override,
  detected,
  isActive,
  onSetPort,
}: {
  effectivePort: number | null;
  override: number | null;
  detected: number | null;
  isActive: boolean;
  onSetPort: (port: number | null) => Promise<void>;
}) {
  const [editing, setEditing] = useState(false);
  const [value, setValue] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const commit = async () => {
    const trimmed = value.trim();
    let next: number | null;
    if (trimmed === "") {
      next = null;
    } else if (/^\d+$/.test(trimmed)) {
      next = Number(trimmed);
      if (next < 1 || next > 65535) {
        setError("1–65535");
        return;
      }
    } else {
      setError("Numbers only");
      return;
    }
    if (next === override) {
      setEditing(false);
      return;
    }
    setSaving(true);
    setError(null);
    try {
      await onSetPort(next);
      setEditing(false);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Failed");
    } finally {
      setSaving(false);
    }
  };

  if (editing) {
    return (
      <span className="flex items-center gap-1">
        <input
          autoFocus
          inputMode="numeric"
          value={value}
          disabled={saving}
          onChange={(e) => setValue(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") void commit();
            if (e.key === "Escape") setEditing(false);
          }}
          placeholder="auto"
          aria-label="Dev port"
          className="ring-focus w-16 rounded border border-[var(--color-border-strong)] bg-[var(--color-background)] px-1.5 py-0.5 font-mono text-[11px] tabular-nums outline-none"
        />
        <button
          onClick={() => void commit()}
          disabled={saving}
          aria-label="Save port"
          className="ring-focus grid size-5 place-items-center rounded text-[var(--color-accent)] hover:bg-[var(--color-accent)]/10 cursor-pointer"
        >
          {saving ? <Loader2 className="size-3 spin" /> : <Check className="size-3" />}
        </button>
        <button
          onClick={() => setEditing(false)}
          disabled={saving}
          aria-label="Cancel"
          className="ring-focus grid size-5 place-items-center rounded text-[var(--color-muted-2)] hover:bg-[var(--color-surface-2)] cursor-pointer"
        >
          <X className="size-3" />
        </button>
        {error && (
          <span className="text-[10px] text-[var(--color-red)]">{error}</span>
        )}
      </span>
    );
  }

  return (
    <button
      onClick={() => {
        setValue(override != null ? String(override) : "");
        setError(null);
        setEditing(true);
      }}
      title={
        override != null
          ? `Pinned to port ${override}${isActive ? " (applies on next start)" : ""} — click to change`
          : "Click to pin a fixed dev port"
      }
      className="ring-focus rounded cursor-pointer"
    >
      <span
        className={`font-mono text-[12.5px] ${
          detected ? "text-[var(--color-ok)]" : override != null ? "text-[var(--color-accent)]" : "text-[var(--color-muted-2)]"
        }`}
      >
        :{effectivePort ?? "—"}
      </span>
    </button>
  );
}
