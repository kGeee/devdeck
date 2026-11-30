import { NextResponse } from "next/server";

/**
 * Cross-site request guard for mutating routes.
 *
 * These routes can commit, push and merge PRs using the user's ambient git and
 * `gh` credentials. Without a guard, ANY page open in the browser could issue a
 * cross-origin POST to localhost:4321 and drive them — the typed confirmation
 * dialogs defend against the user, not against a malicious page.
 *
 * Two independent checks, either of which is sufficient to reject:
 *  - `Sec-Fetch-Site` must not be cross-site (sent by all current browsers and
 *    not forgeable by page JavaScript).
 *  - `Origin`, when present, must be loopback or this machine's tailnet name.
 *
 * The server still binds 127.0.0.1 only. Tailnet access arrives through
 * `tailscale serve`, which terminates TLS and proxies to loopback, so the
 * browser's Origin is the MagicDNS name rather than localhost — hence the
 * second allowance. It is deliberately narrow: a tailnet MagicDNS host
 * (*.ts.net) or a CGNAT address in 100.64.0.0/10, which only Tailscale
 * assigns. Nothing on the public internet or the local LAN matches either.
 */

const ALLOWED_HOSTS = new Set(["localhost", "127.0.0.1", "[::1]", "::1"]);

/** 100.64.0.0/10 — the CGNAT range Tailscale assigns tailnet addresses from. */
function isTailnetIp(host: string): boolean {
  const m = host.match(/^(\d{1,3})\.(\d{1,3})\.\d{1,3}\.\d{1,3}$/);
  if (!m) return false;
  const a = Number(m[1]);
  const b = Number(m[2]);
  return a === 100 && b >= 64 && b <= 127;
}

function isAllowedHost(host: string): boolean {
  if (ALLOWED_HOSTS.has(host)) return true;
  // MagicDNS names, e.g. kg.tail659788.ts.net. Additional names can be added
  // through DEVDECK_ALLOWED_HOSTS as a comma-separated list.
  if (host.endsWith(".ts.net")) return true;
  if (isTailnetIp(host)) return true;
  const extra = process.env.DEVDECK_ALLOWED_HOSTS;
  return extra
    ? extra.split(",").map((h) => h.trim().toLowerCase()).filter(Boolean).includes(host)
    : false;
}

function hostOf(value: string): string | null {
  try {
    return new URL(value).hostname.toLowerCase();
  } catch {
    return null;
  }
}

/** Returns an error response when the request must be refused, else null. */
export function assertLocalRequest(req: Request): NextResponse | null {
  const site = req.headers.get("sec-fetch-site");
  // "same-origin" and "none" (direct navigation) are fine; a missing header
  // means a non-browser client such as curl, which we allow.
  if (site && site !== "same-origin" && site !== "none") {
    return NextResponse.json(
      { error: "Cross-site requests are not allowed" },
      { status: 403 }
    );
  }

  const origin = req.headers.get("origin");
  if (origin) {
    const host = hostOf(origin);
    if (!host || !isAllowedHost(host)) {
      return NextResponse.json(
        { error: "Requests must originate from localhost or this tailnet" },
        { status: 403 }
      );
    }
  }

  return null;
}
