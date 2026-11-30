"use client";

import { Loader2 } from "lucide-react";

/** Shared primitives so the panes stay consistent without repeating classes. */

export function Button({
  children,
  onClick,
  variant = "default",
  size = "md",
  disabled,
  busy,
  type = "button",
  title,
  className = "",
}: {
  children: React.ReactNode;
  onClick?: () => void;
  variant?: "default" | "primary" | "danger" | "ghost";
  size?: "sm" | "md";
  disabled?: boolean;
  busy?: boolean;
  type?: "button" | "submit";
  title?: string;
  className?: string;
}) {
  const variants: Record<string, string> = {
    default:
      "border border-[var(--color-border-strong)] bg-[var(--color-surface-2)] text-[var(--color-foreground)] font-medium hover:bg-[var(--color-surface-3)]",
    primary:
      "border border-transparent bg-[var(--color-accent)] text-[var(--color-accent-fg)] font-medium hover:brightness-110",
    danger:
      "border border-[var(--color-red)]/35 bg-[var(--color-red)]/10 text-[var(--color-red)] hover:bg-[var(--color-red)]/20",
    ghost:
      "text-[var(--color-muted)] hover:bg-[var(--color-surface-2)] hover:text-[var(--color-foreground)]",
  };
  const sizes: Record<string, string> = {
    sm: "h-[26px] px-2.5 text-xs gap-1.5",
    md: "h-8 px-3 text-[13px] gap-[7px]",
  };
  return (
    <button
      type={type}
      onClick={onClick}
      disabled={disabled || busy}
      title={title}
      className={`ring-focus pressable inline-flex items-center justify-center whitespace-nowrap rounded-lg cursor-pointer disabled:cursor-not-allowed disabled:opacity-45 ${variants[variant]} ${sizes[size]} ${className}`}
    >
      {busy && <Loader2 className="size-3.5 spin" />}
      {children}
    </button>
  );
}

export function IconButton({
  children,
  onClick,
  label,
  active,
  disabled,
  tone = "default",
}: {
  children: React.ReactNode;
  onClick?: () => void;
  label: string;
  active?: boolean;
  disabled?: boolean;
  tone?: "default" | "danger";
}) {
  return (
    <button
      onClick={onClick}
      aria-label={label}
      title={label}
      disabled={disabled}
      className={`ring-focus pressable grid size-8 shrink-0 place-items-center rounded-lg border cursor-pointer disabled:cursor-not-allowed disabled:opacity-40 ${
        active
          ? "border-[var(--color-accent)]/50 bg-[var(--color-accent)]/12 text-[var(--color-accent)]"
          : tone === "danger"
            ? "border-[var(--color-border-strong)] text-[var(--color-muted)] hover:bg-[var(--color-red)]/10 hover:text-[var(--color-red)]"
            : "border-[var(--color-border-strong)] text-[var(--color-muted)] hover:bg-[var(--color-surface-2)] hover:text-[var(--color-foreground)]"
      }`}
    >
      {children}
    </button>
  );
}

export function Badge({
  children,
  tone = "muted",
  title,
}: {
  children: React.ReactNode;
  tone?: "muted" | "accent" | "blue" | "violet" | "amber" | "red" | "ok";
  title?: string;
}) {
  // Same pills as the native app: a wash of the state colour, no border.
  const tones: Record<string, string> = {
    muted: "",
    accent: "accent",
    blue: "accent",
    violet: "plan",
    amber: "warn",
    red: "danger",
    ok: "ok",
  };
  return (
    <span title={title} className={`dd-chip shrink-0 ${tones[tone]}`}>
      {children}
    </span>
  );
}

export function EmptyState({
  icon,
  title,
  hint,
}: {
  icon: React.ReactNode;
  title: string;
  hint?: React.ReactNode;
}) {
  return (
    <div className="grid place-items-center px-6 py-16 text-center">
      <div className="mb-3 text-[var(--color-muted-2)]">{icon}</div>
      <p className="text-sm text-[var(--color-muted)]">{title}</p>
      {hint && (
        <p className="mt-1.5 max-w-md text-xs text-[var(--color-muted-2)]">{hint}</p>
      )}
    </div>
  );
}

export function ErrorNote({ children }: { children: React.ReactNode }) {
  if (!children) return null;
  return (
    <p className="rounded-md border border-[var(--color-red)]/30 bg-[var(--color-red)]/8 px-3 py-2 text-xs text-[var(--color-red)]">
      {children}
    </p>
  );
}

export function PaneHeader({
  title,
  count,
  children,
}: {
  title: string;
  count?: number;
  children?: React.ReactNode;
}) {
  return (
    <div className="flex items-center justify-between gap-3 border-b border-[var(--color-border)] px-4 py-3">
      <div className="flex items-center gap-2">
        <h3 className="text-[14px] font-semibold text-[var(--color-foreground)]">
          {title}
        </h3>
        {count != null && (
          <span className="dd-count tabular-nums">{count}</span>
        )}
      </div>
      <div className="flex items-center gap-1.5">{children}</div>
    </div>
  );
}

/* Same palette and hash as the native app's kit::avatar_color, so a project
   keeps its colour across both apps. */
const AVATAR_PALETTE = [
  "#7aa2ff", "#4cc38a", "#e5a54b", "#b08cff", "#f0707a",
  "#5ad1d1", "#e58fd3", "#9fd36a", "#d6b36a",
];

export function avatarColor(name: string): string {
  let h = 5381;
  for (const b of new TextEncoder().encode(name)) h = (Math.imul(h, 33) ^ b) >>> 0;
  return AVATAR_PALETTE[h % AVATAR_PALETTE.length];
}

export function Avatar({ name, size = 18 }: { name: string; size?: number }) {
  const initial = (name.match(/[a-z0-9]/i)?.[0] ?? "?").toUpperCase();
  return (
    <span
      aria-hidden
      className="grid shrink-0 place-items-center font-semibold text-[#0d0f12]"
      style={{
        width: size,
        height: size,
        borderRadius: Math.round(size * 0.28),
        background: avatarColor(name),
        fontSize: Math.round(size * 0.56),
      }}
    >
      {initial}
    </span>
  );
}
