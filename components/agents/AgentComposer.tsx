"use client";

import { useEffect, useRef, useState } from "react";
import { Brain, Check, CornerDownLeft, ShieldAlert, TriangleAlert } from "lucide-react";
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
  { id: "plan", label: "Plan only", hint: "Reads and reasons. Cannot change files." },
  { id: "edit", label: "Edit files", hint: "May write inside this project." },
  { id: "full", label: "Full access", hint: "No guardrails. Runs any command." },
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
}: {
  project: string;
  providers: ProviderInfo[];
  busy: boolean;
  error: string | null;
  onSubmit: (input: { provider: AgentProvider; prompt: string; mode: Mode }) => void;
}) {
  const [prompt, setPrompt] = useState("");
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
    <div className="border-b border-[var(--color-border)] bg-[var(--color-surface)] px-3 py-3 md:px-4">
      <div className="flex flex-wrap items-center gap-1.5 pb-2.5">
        {providers.map((p) => {
          const selected = p.id === provider;
          return (
            <button
              key={p.id}
              onClick={() => p.ready && setProvider(p.id)}
              disabled={!p.ready}
              title={p.reason ?? `${p.label} ${p.version ?? ""}`.trim()}
              className={`ring-focus pressable inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1 text-xs cursor-pointer disabled:cursor-not-allowed ${
                selected
                  ? "border-[var(--color-accent)]/50 bg-[var(--color-accent)]/10 text-[var(--color-foreground)]"
                  : p.ready
                    ? "border-[var(--color-border-strong)] bg-[var(--color-surface-2)] text-[var(--color-muted)] hover:text-[var(--color-foreground)]"
                    : "border-[var(--color-border)] bg-[var(--color-surface-2)] text-[var(--color-muted-2)] opacity-60"
              }`}
            >
              {PROVIDER_LABEL[p.id]}
              {!p.ready && <TriangleAlert className="size-3 text-[var(--color-amber)]" />}
            </button>
          );
        })}

        <span className="mx-1 h-4 w-px bg-[var(--color-border-strong)]" aria-hidden />

        {MODES.map((m) => (
          <button
            key={m.id}
            onClick={() => setMode(m.id)}
            title={m.hint}
            className={`ring-focus pressable rounded-md border px-2.5 py-1 text-xs cursor-pointer ${
              mode === m.id
                ? m.id === "full"
                  ? "border-[var(--color-red)]/50 bg-[var(--color-red)]/10 text-[var(--color-red)]"
                  : "border-[var(--color-accent)]/50 bg-[var(--color-accent)]/10 text-[var(--color-foreground)]"
                : "border-[var(--color-border-strong)] bg-[var(--color-surface-2)] text-[var(--color-muted)] hover:text-[var(--color-foreground)]"
            }`}
          >
            {m.label}
          </button>
        ))}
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
        spellCheck={false}
        placeholder={`Ask ${PROVIDER_LABEL[provider]} to do something in ${project}…`}
        className="ring-focus scroll-thin w-full resize-y rounded-md border border-[var(--color-border-strong)] bg-[var(--color-background)] px-3 py-2 text-[13px] leading-relaxed outline-none placeholder:text-[var(--color-muted-2)]"
      />

      {hits.length > 0 && (
        <div className="mt-2 rounded-md border border-[var(--color-border)] bg-[var(--color-background)]/60">
          <p className="flex items-center gap-1.5 border-b border-[var(--color-border)] px-2.5 py-1.5 text-[10px] uppercase tracking-wider text-[var(--color-muted-2)]">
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
                className={`ring-focus flex w-full items-start gap-2 px-2.5 py-1.5 text-left transition-colors cursor-pointer border-l-2 ${
                  on
                    ? "border-l-[var(--color-accent)] bg-[var(--color-accent)]/5"
                    : "border-l-transparent hover:bg-[var(--color-surface-2)]/60"
                }`}
              >
                <span
                  aria-hidden
                  className={`mt-0.5 grid size-3.5 shrink-0 place-items-center rounded border ${
                    on
                      ? "border-[var(--color-accent)] bg-[var(--color-accent)] text-[var(--color-accent-fg)]"
                      : "border-[var(--color-border-strong)]"
                  }`}
                >
                  {on && <Check className="size-2.5" />}
                </span>
                <span className="min-w-0">
                  <span className="block truncate text-[12px]">{h.intent}</span>
                  <span className="mt-0.5 block truncate font-mono text-[10px] text-[var(--color-muted-2)]">
                    {h.repo} · {h.agent} · {relativeTime(h.createdAt)}
                  </span>
                </span>
              </button>
            );
          })}
        </div>
      )}

      <div className="flex items-center justify-between gap-3 pt-2">
        <p className="flex items-center gap-1.5 text-[11px] text-[var(--color-muted-2)]">
          {mode === "full" ? (
            <>
              <ShieldAlert className="size-3.5 text-[var(--color-red)]" />
              <span className="text-[var(--color-red)]">
                Full access — the agent can run any command on your machine.
              </span>
            </>
          ) : (
            <span>{MODES.find((m) => m.id === mode)?.hint}</span>
          )}
        </p>
        <Button variant="primary" size="sm" onClick={send} disabled={!canSend} busy={busy}>
          Run
          <CornerDownLeft className="size-3.5 opacity-70" />
        </Button>
      </div>

      {active && !active.ready && active.reason && (
        <p className="pt-2 text-[11px] text-[var(--color-amber)]">{active.reason}</p>
      )}
      {error && (
        <div className="pt-2">
          <ErrorNote>{error}</ErrorNote>
        </div>
      )}
    </div>
  );
}
