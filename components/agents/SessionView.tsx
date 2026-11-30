"use client";

import { useEffect, useMemo, useState, useSyncExternalStore } from "react";
import { Square, CornerDownLeft, FileCode2, Loader2, MessageSquarePlus, Terminal } from "lucide-react";
import type { AgentSession, AgentToolCall } from "@/lib/agents/types";
import { agentStream, type AgentStreamState } from "@/lib/agent-stream";
import { Button, EmptyState } from "../ui";
import AgentTree from "./AgentTree";
import {
  PROVIDER_LABEL,
  STATUS_LABEL,
  formatCost,
  formatDuration,
  runTitle,
} from "./shared";
import { relativeTime } from "../format";

const MODE_LABEL = { plan: "Just look", edit: "Make changes", full: "Full access" } as const;

const EFFECT_TONE: Record<AgentToolCall["effect"], string> = {
  read: "text-[var(--color-blue)]",
  write: "text-[var(--color-ok)]",
  execute: "text-[var(--color-amber)]",
  search: "text-[var(--color-violet)]",
  network: "text-[var(--color-blue)]",
  delegate: "text-[var(--color-violet)]",
  other: "text-[var(--color-muted)]",
};

/** Stable reference: useSyncExternalStore re-invokes this and compares by
 *  identity, so a fresh object each call would loop forever. */
const EMPTY_SNAPSHOT: AgentStreamState = { session: null, raw: [], connected: false };

type FeedItem =
  | { kind: "tool"; at: number; call: AgentToolCall }
  | { kind: "text" | "thinking"; at: number; id: string; text: string };

/**
 * Live view of one run: the agency tree on the left, and the selected node's
 * chronological activity on the right.
 *
 * Session state comes from `agentStream` via useSyncExternalStore rather than
 * component state, so a run emitting hundreds of tool events per second
 * re-renders only this subtree.
 */
export default function SessionView({
  sessionId,
  initial,
  onCancelled,
  onResumed,
  onOpenSession,
}: {
  sessionId: string;
  initial?: AgentSession | null;
  onCancelled?: () => void;
  /** Called with the new session id when a follow-up run is started. */
  onResumed?: (session: AgentSession) => void;
  /** Navigate to another session in the thread (the run this one continues). */
  onOpenSession?: (id: string) => void;
}) {
  const [node, setNode] = useState("root");
  const [cancelling, setCancelling] = useState(false);
  const [showThinking, setShowThinking] = useState(false);
  const [followUp, setFollowUp] = useState("");
  const [resuming, setResuming] = useState(false);
  const [resumeError, setResumeError] = useState<string | null>(null);

  const state = useSyncExternalStore(
    agentStream.subscribe,
    agentStream.getSnapshot,
    // The server render has no stream; render the empty snapshot there.
    () => EMPTY_SNAPSHOT
  );

  useEffect(() => {
    agentStream.connect(sessionId, initial ?? null);
    setNode("root");
    return () => agentStream.disconnect();
    // `initial` is a render-time convenience only; reconnecting when it changes
    // identity would tear down a healthy stream on every parent render.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [sessionId]);

  const session = state.session;

  const feed = useMemo((): FeedItem[] => {
    if (!session) return [];
    const items: FeedItem[] = [];
    for (const call of session.toolCalls) {
      if (call.nodeId !== node) continue;
      items.push({ kind: "tool", at: call.startedAt, call });
    }
    for (const m of session.messages) {
      if (m.nodeId !== node) continue;
      if (m.kind === "thinking" && !showThinking) continue;
      items.push({ kind: m.kind, at: m.at, id: m.id, text: m.text });
    }
    return items.sort((a, b) => a.at - b.at);
  }, [session, node, showThinking]);

  if (!session) {
    return (
      <EmptyState icon={<Loader2 className="size-6 spin" />} title="Connecting to session…" />
    );
  }

  const live = session.status === "running" || session.status === "starting";
  // A finished run whose provider announced a session id can be continued —
  // as a new linked run, resumed from the provider's conversation state.
  const canContinue = !live && !!session.providerSessionId && !!onResumed;

  const sendFollowUp = async () => {
    const prompt = followUp.trim();
    if (!prompt || resuming) return;
    setResuming(true);
    setResumeError(null);
    try {
      const res = await fetch("/api/agents", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          provider: session.provider,
          project: session.project,
          prompt,
          mode: session.mode ?? "plan",
          resume: session.providerSessionId,
          resumedFrom: session.id,
        }),
      });
      const data = await res.json().catch(() => ({}));
      if (!res.ok) throw new Error(data?.error ?? `HTTP ${res.status}`);
      setFollowUp("");
      onResumed?.(data.session as AgentSession);
    } catch (e) {
      setResumeError(e instanceof Error ? e.message : "Failed to continue the run");
    } finally {
      setResuming(false);
    }
  };

  const cancel = async () => {
    setCancelling(true);
    try {
      await fetch(`/api/agents/${encodeURIComponent(session.id)}`, { method: "DELETE" });
      onCancelled?.();
    } finally {
      setCancelling(false);
    }
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {/* Run header: the ask as a title, then where, when and how. */}
      <div className="border-b border-[var(--color-border)] px-4 pb-3.5 pt-4 md:px-6">
        <div className="flex items-start gap-3">
          <h2 className="min-w-0 flex-1 text-[17px] font-medium leading-snug line-clamp-2" title={session.prompt}>
            {runTitle(session.prompt)}
          </h2>
          <div className="flex shrink-0 items-center gap-2">
            <span
              className={`dd-chip ${
                live ? "warn" : session.status === "failed" ? "danger" : session.status === "succeeded" ? "ok" : ""
              }`}
            >
              {live && <span className="status-pulse size-1.5 rounded-full bg-current" />}
              {live ? "Working" : STATUS_LABEL[session.status]}
            </span>
            {live && (
              <Button onClick={cancel} busy={cancelling}>
                {!cancelling && <Square className="size-3" />}
                Stop
              </Button>
            )}
          </div>
        </div>
        <p className="mt-1.5 flex flex-wrap items-center gap-x-1.5 text-[13px] text-[var(--color-muted-2)]">
          <span>{session.project}</span>
          <span>· started {relativeTime(session.startedAt)}</span>
          <span>· {MODE_LABEL[session.mode ?? "plan"]}</span>
          <span>· {PROVIDER_LABEL[session.provider]}</span>
          <span>· {formatDuration(session.startedAt, session.endedAt)}</span>
          {session.usage.costUsd != null && <span>· {formatCost(session.usage.costUsd)}</span>}
          {session.model && <span className="font-mono text-[12px]">· {session.model}</span>}
          {session.resumedFrom && (
            <button
              onClick={() => onOpenSession?.(session.resumedFrom!)}
              disabled={!onOpenSession}
              title="This run continues an earlier one — open it"
              className="dd-chip plan ml-1 cursor-pointer disabled:cursor-default"
            >
              ↩ follow-up
            </button>
          )}
          <label className="ml-auto inline-flex items-center gap-2 text-[13px] cursor-pointer">
            <input
              type="checkbox"
              checked={showThinking}
              onChange={(e) => setShowThinking(e.target.checked)}
              className="accent-[var(--color-accent)]"
            />
            Show thinking
          </label>
        </p>
      </div>

      <div className="flex min-h-0 flex-1 flex-col md:flex-row">
        {/* Agency tree. On a phone it becomes a short scrollable strip above
            the feed rather than a column — the feed is what people read. */}
        <div className="scroll-thin max-h-32 shrink-0 overflow-y-auto border-b border-[var(--color-border)] py-1.5 md:max-h-none md:w-64 md:border-b-0 md:border-r">
          <AgentTree nodes={session.nodes} selected={node} onSelect={setNode} />
        </div>

        {/* Selected node's activity */}
        <div className="scroll-thin min-w-0 flex-1 overflow-y-auto px-3 py-3 md:px-4">
          {feed.length === 0 ? (
            <EmptyState
              icon={<Terminal className="size-6" />}
              title={live ? "Waiting for the first action…" : "No activity recorded"}
            />
          ) : (
            <ol className="flex flex-col gap-2">
              {feed.map((item) =>
                item.kind === "tool" ? (
                  <li
                    key={item.call.id}
                    className="rounded-md border border-[var(--color-border)] bg-[var(--color-surface)] px-2.5 py-2"
                  >
                    <div className="flex items-center gap-2">
                      {item.call.status === "running" ? (
                        <Loader2 className="size-3 shrink-0 spin text-[var(--color-amber)]" />
                      ) : (
                        <FileCode2
                          className={`size-3 shrink-0 ${
                            item.call.status === "error"
                              ? "text-[var(--color-red)]"
                              : EFFECT_TONE[item.call.effect]
                          }`}
                        />
                      )}
                      <span className="font-mono text-[11px] font-medium">
                        {item.call.name}
                      </span>
                      <span
                        className="min-w-0 flex-1 truncate font-mono text-[11px] text-[var(--color-muted)]"
                        title={item.call.summary}
                      >
                        {item.call.summary}
                      </span>
                    </div>
                    {item.call.result && (
                      <p className="mt-1.5 line-clamp-2 border-l-2 border-[var(--color-border-strong)] pl-2 font-mono text-[10.5px] leading-relaxed text-[var(--color-muted-2)]">
                        {item.call.result}
                      </p>
                    )}
                  </li>
                ) : (
                  <li
                    key={item.id}
                    className={`whitespace-pre-wrap rounded-md px-2.5 py-2 text-[12.5px] leading-relaxed ${
                      item.kind === "thinking"
                        ? "border border-dashed border-[var(--color-border-strong)] text-[var(--color-muted-2)] italic"
                        : "bg-[var(--color-surface)] text-[var(--color-foreground)]"
                    }`}
                  >
                    {item.text}
                  </li>
                )
              )}
            </ol>
          )}

          {(session.result || session.error) && (
            <div
              className={`mt-3 whitespace-pre-wrap rounded-md border px-3 py-2 text-[12.5px] leading-relaxed ${
                session.error
                  ? "border-[var(--color-red)]/30 bg-[var(--color-red)]/8 text-[var(--color-red)]"
                  : "border-[var(--color-accent)]/25 bg-[var(--color-accent)]/8"
              }`}
            >
              {session.error ?? session.result}
            </div>
          )}
        </div>
      </div>

      {/* Continue the conversation. Each follow-up is a new run resumed from
          the provider's session state, threaded to this one — telemetry stays
          per-turn instead of growing one session without bound. */}
      {canContinue && (
        <div className="safe-b shrink-0 border-t border-[var(--color-border)] bg-[var(--color-surface)] px-3 py-2.5 md:px-4">
          <div className="flex items-end gap-2">
            <MessageSquarePlus className="mb-2 size-4 shrink-0 text-[var(--color-muted-2)]" />
            <textarea
              value={followUp}
              onChange={(e) => setFollowUp(e.target.value)}
              onKeyDown={(e) => {
                if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                  e.preventDefault();
                  sendFollowUp();
                }
              }}
              rows={2}
              spellCheck={false}
              placeholder={`Continue this conversation — same context, “${MODE_LABEL[session.mode ?? "plan"]}” access…`}
              className="ring-focus scroll-thin min-w-0 flex-1 resize-y rounded-md border border-[var(--color-border-strong)] bg-[var(--color-background)] px-3 py-2 text-[13px] leading-relaxed outline-none placeholder:text-[var(--color-muted-2)]"
            />
            <Button
              variant="primary"
              size="sm"
              onClick={sendFollowUp}
              disabled={!followUp.trim() || resuming}
              busy={resuming}
              className="mb-0.5"
            >
              Continue
              <CornerDownLeft className="size-3.5 opacity-70" />
            </Button>
          </div>
          {resumeError && (
            <p className="pt-1.5 text-[11px] text-[var(--color-red)]">{resumeError}</p>
          )}
        </div>
      )}
    </div>
  );
}

