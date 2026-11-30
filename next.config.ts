import path from "node:path";
import type { NextConfig } from "next";

const nextConfig: NextConfig = {
  // This dashboard manages local processes; keep it server-only.
  reactStrictMode: true,

  // Without this, Next walks up looking for a lockfile and settles on the home
  // directory, because a stray ~/bun.lock sits there with no package.json next
  // to it. Output file tracing would then treat all of $HOME as the workspace.
  outputFileTracingRoot: path.resolve(process.cwd()),

  // A production build and `next dev` both write to .next by default, and a
  // build run while the dev server is up corrupts it for both — the build fails
  // collecting page data while dev regenerates underneath it. Pointing the
  // production build at its own directory lets the two coexist.
  distDir: process.env.DEVDECK_DIST_DIR || ".next",

  // The server stays bound to 127.0.0.1; phones reach it through
  // `tailscale serve`, which proxies from the tailnet to loopback. To dev
  // tooling those requests look cross-origin (the browser's origin is the
  // MagicDNS name), so HMR and the dev endpoints need them allowed explicitly.
  // Extra names can be added via DEVDECK_ALLOWED_HOSTS.
  allowedDevOrigins: [
    "*.ts.net",
    ...(process.env.DEVDECK_ALLOWED_HOSTS?.split(",").map((h) => h.trim()).filter(Boolean) ?? []),
  ],
};

export default nextConfig;
