"use client";

import { useEffect, useRef, useState } from "react";
import { ArrowUp, Brain, Check, Eye, Pencil, TriangleAlert, Zap } from "lucide-react";
import type { AgentProvider, ProviderInfo } from "@/lib/agents/types";
import type { RecallHit } from "@/lib/agentlog/recall";
import { Button, ErrorNote } from "../ui";
import { PROVIDER_LABEL } from "./shared";
import { relativeTime } from "../format";

/** Attached memory entries rendered into the prompt the agent receives. */
function formatRecallContext(hits: RecallHit[]): string {
  const lines = hits.map((h) => {
    const date = new Date(h.createdAt).toISOString().slice(0, 10);
    const parts = [`- [${date} · ${h.repo}] ${h.intent}`];
    if (h.reasoning) parts.push(`  Why: ${h.reasoning}`);
    if (h.files.length > 0) parts.push(`  Touched: ${h.files.join(", ")}`);
    return parts.join("\n");
  });
  return `## Context from past agent work (shared memory)\n${lines.join("\n")}`;
}

const MODES = [
  { id: "plan", label: "Just look", icon: Eye, hint: "Reads and answers. Can't change files. Good for questions and plans." },
  { id: "edit", label: "Make changes", icon: Pencil, hint: "Edits files in this project. Best when you'll review the diff." },
  { id: "full", label: "Full access", icon: Zap, hint: "Runs anything without asking. Use with care." },
] as const;

export type Mode = (typeof MODES)[number]["id"];

/**
 * Prompt box for launching a run against the selected project.
 *
 * Providers that failed preflight are rendered disabled with the reason
 * attached, rather than hidden — "why is Gemini missing" is a worse question
 * to leave the user with than "Gemini needs GOOGLE_CLOUD_PROJECT set".
 */
export default function AgentComposer({
  project,
  providers,
  busy,
  error,
  onSubmit,
  seed,
}: {
  /** Text to drop into the prompt (a suggestion chip was clicked). */
  seed?: { text: string; n: number };
  project: string;
  providers: ProviderInfo[];
  busy: boolean;
  error: string | null;
  onSubmit: (input: { provider: AgentProvider; prompt: string; mode: Mode }) => void;
}) {
  const [prompt, setPrompt] = useState("");
  useEffect(() => {
    if (seed) setPrompt(seed.text);
  }, [seed]);
  const [mode, setMode] = useState<Mode>("plan");
  const [provider, setProvider] = useState<AgentProvider>("claude");

  /* Shared-memory recall: as the prompt takes shape, surface past entries the
     agent-log already has about this work, and let the user attach them as
     context. The query is debounced and best-effort — a dead memory DB must
     never get in the way of launching a run. */
  const [hits, setHits] = useState<RecallHit[]>([]);
  const [attached, setAttached] = useState<Set<string>>(new Set());
  const debounce = useRef<ReturnType<typeof setTimeout> | null>(null);

  useEffect(() => {
    if (debounce.current) clearTimeout(debounce.current);
    const q = prompt.trim();
    if (q.length < 10) {
      setHits([]);
      return;
    }
    debounce.current = setTimeout(async () => {
      try {
        const res = await fetch(
          `/api/agentlog/recall?q=${encodeURIComponent(q)}&project=${encodeURIComponent(project)}`,
          { cache: "no-store" }
        );
        if (!res.ok) return;
        const data = (await res.json()) as { hits: RecallHit[] };
        setHits(data.hits ?? []);
      } catch {
        /* recall is a bonus, never a blocker */
      }
    }, 500);
    return () => {
      if (debounce.current) clearTimeout(debounce.current);
    };
  }, [prompt, project]);

  const toggleAttach = (id: string) => {
    setAttached((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  // Land on a provider that can actually run, so the default isn't a dead end.
  useEffect(() => {
    const current = providers.find((p) => p.id === provider);
    if (current && !current.ready) {
      const usable = providers.find((p) => p.ready);
      if (usable) setProvider(usable.id);
    }
  }, [providers, provider]);

  const active = providers.find((p) => p.id === provider);
  const canSend = prompt.trim().length > 0 && !busy && (active?.ready ?? false);

  const send = () => {
    if (!canSend) return;
    const chosen = hits.filter((h) => attached.has(h.id));
    const finalPrompt =
      chosen.length > 0
        ? `${prompt.trim()}\n\n${formatRecallContext(chosen)}`
        : prompt.trim();
    onSubmit({ provider, prompt: finalPrompt, mode });
    setPrompt("");
    setHits([]);
    setAttached(new Set());
  };

  return (
    <div className="dd-card p-4 md:p-5">
      {/* Which agent. Ones that failed preflight stay visible with the reason. */}
      <div className="flex flex-wrap items-center gap-1.5">
        {providers.map((p) => {
          const selected = p.id === provider;
          return (
            <button
              key={p.id}
              onClick={() => p.ready && setProvider(p.id)}
              disabled={!p.ready}
              aria-pressed={selected}
              title={p.reason ?? `${p.label} ${p.version ?? ""}`.trim()}
              className={`ring-focus inline-flex h-7 items-center gap-1.5 rounded-md border px-2.5 text-[13px] cursor-pointer disabled:cursor-not-allowed ${
                selected
                  ? "border-[var(--color-accent)]/60 bg-[var(--color-accent)]/12 text-[var(--color-accent)]"
                  : p.ready
                    ? "border-[var(--color-border-strong)] text-[var(--color-fg-2)] hover:bg-[var(--color-surface-2)]"
                    : "border-[var(--color-border)] text-[var(--color-faint)]"
              }`}
            >
              {PROVIDER_LABEL[p.id]}
              {!p.ready && <TriangleAlert className="size-3 text-[var(--color-amber)]" />}
            </button>
          );
        })}
      </div>

      <textarea
        value={prompt}
        onChange={(e) => setPrompt(e.target.value)}
        onKeyDown={(e) => {
          if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
            e.preventDefault();
            send();
          }
        }}
        rows={3}
        placeholder="Describe the change, or paste an error…"
        className="scroll-thin mt-3 w-full resize-none bg-transparent px-1 text-[15px] leading-relaxed outline-none placeholder:text-[var(--color-muted-2)]"
      />

      {hits.length > 0 && (
        <div className="mb-3 overflow-hidden rounded-lg border border-[var(--color-border)] bg-[var(--color-background)]/60">
          <p className="dd-label flex items-center gap-1.5 border-b border-[var(--color-border)] px-3 py-2">
            <Brain className="size-3" />
            From shared memory — attach as context
          </p>
          {hits.map((h) => {
            const on = attached.has(h.id);
            return (
              <button
                key={h.id}
                onClick={() => toggleAttach(h.id)}
                aria-pressed={on}
                title={h.reasoning ?? h.intent}
                className={`ring-focus flex w-full items-start gap-2.5 px-3 py-2 text-left cursor-pointer ${
                  on ? "bg-[var(--color-accent)]/8" : "hover:bg-[var(--color-surface-2)]"
                }`}
              >
                <span
                  aria-hidden
                  className={`mt-0.5 grid size-4 shrink-0 place-items-center rounded border ${
                    on
                      ? "border-[var(--color-accent)] bg-[var(--color-accent)] text-[var(--color-accent-fg)]"
                      : "border-[var(--color-border-strong)]"
                  }`}
                >
                  {on && <Check className="size-3" />}
                </span>
                <span className="min-w-0">
                  <span className="block truncate text-[13px]">{h.intent}</span>
                  <span className="mt-0.5 block truncate text-[11.5px] text-[var(--color-muted-2)]">
                    {h.repo} · {h.agent} · {relativeTime(h.createdAt)}
                  </span>
                </span>
              </button>
            );
          })}
        </div>
      )}

      {/* How much it may do, said in plain words. */}
      <div className="grid gap-2 sm:grid-cols-3">
        {MODES.map((m) => {
          const on = mode === m.id;
          const Icon = m.icon;
          const danger = m.id === "full";
          return (
            <button
              key={m.id}
              onClick={() => setMode(m.id)}
              aria-pressed={on}
              className={`ring-focus rounded-[10px] border px-3.5 py-3 text-left cursor-pointer transition-colors ${
                on
                  ? danger
                    ? "border-[var(--color-red)]/60 bg-[var(--color-red)]/8"
                    : "border-[var(--color-accent)]/60 bg-[var(--color-accent)]/8"
                  : "border-[var(--color-border-strong)] hover:bg-[var(--color-surface-2)]"
              }`}
            >
              <span
                className={`flex items-center gap-2 text-[14px] ${
                  on ? (danger ? "text-[var(--color-red)]" : "text-[var(--color-foreground)]") : "text-[var(--color-fg-2)]"
                }`}
              >
                <Icon className="size-4" />
                {m.label}
              </span>
              <span className="mt-1 block text-[12.5px] leading-snug text-[var(--color-muted-2)]">{m.hint}</span>
            </button>
          );
        })}
      </div>

      <div className="mt-3 flex items-center justify-end gap-3">
        {active && !active.ready && active.reason && (
          <p className="mr-auto text-[12px] text-[var(--color-amber)]">{active.reason}</p>
        )}
        <kbd className="hidden font-mono text-[12px] text-[var(--color-muted-2)] md:inline">⌘ Enter</kbd>
        <Button variant="primary" onClick={send} disabled={!canSend} busy={busy}>
          {!busy && <ArrowUp className="size-3.5" />}
          Start
        </Button>
      </div>

      {error && (
        <div className="pt-3">
          <ErrorNote>{error}</ErrorNote>
        </div>
      )}
    </div>
  );
}
