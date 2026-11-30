#!/usr/bin/env bash
# Build a releasable DevDeck: one .app that carries its own Node runtime,
# agent-log-db (hooks, MCP server, drainer), the memory explorer and clawd,
# wrapped in a .dmg. Signs and notarizes when credentials are present.
#
#   ./scripts/release.sh                 # host arch, unsigned (ad-hoc)
#   ./scripts/release.sh --no-clawd      # leave clawd out
#   ./scripts/release.sh --no-explorer   # leave the explorer out
#
# Signing / notarization (all optional):
#   DEVDECK_SIGN_IDENTITY="Developer ID Application: Name (TEAMID)"
#   NOTARY_PROFILE=<xcrun notarytool store-credentials profile>
#     or NOTARY_KEY=<path .p8> NOTARY_KEY_ID=<id> NOTARY_ISSUER=<uuid>
#
# Inputs are pinned in scripts/release.env. Builds one architecture — the
# host's — because node_modules carry native addons for the arch they were
# installed on. Run it on an Intel Mac (or CI runner) for an x86_64 build.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$(pwd)

WITH_CLAWD=1
WITH_EXPLORER=1
for a in "$@"; do
  case "$a" in
    --no-clawd) WITH_CLAWD=0 ;;
    --no-explorer) WITH_EXPLORER=0 ;;
    *) echo "unknown option: $a" >&2; exit 2 ;;
  esac
done

say() { printf '\033[1;32m==>\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33mwarning:\033[0m %s\n' "$*" >&2; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

# shellcheck source=release.env
source scripts/release.env

ARCH=${ARCH:-$(uname -m)}
case "$ARCH" in
  arm64 | aarch64) ARCH=arm64; NARCH=arm64; TRIPLE=aarch64-apple-darwin ;;
  x86_64) NARCH=x64; TRIPLE=x86_64-apple-darwin ;;
  *) die "unsupported arch $ARCH" ;;
esac
HOST=$(uname -m)
[[ "$HOST" == "$ARCH" ]] \
  || die "building $ARCH on a $HOST host would ship $HOST native addons; build on a matching machine"

VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
WORK="$ROOT/target/release-build/$ARCH"
SRC="$WORK/src"
OUT="$ROOT/target/dist"
APP="$OUT/$ARCH/DevDeck.app"
RES="$APP/Contents/Resources"
DMG="$OUT/DevDeck-$VERSION-$ARCH.dmg"
rm -rf "$WORK" "$OUT/$ARCH"
mkdir -p "$SRC" "$OUT/$ARCH"

# ── Node runtime (also used for every build step below) ─────────────────
NODE_CACHE="$ROOT/target/node-cache"
NODE_NAME="node-v$NODE_VERSION-darwin-$NARCH"
mkdir -p "$NODE_CACHE"
if [[ ! -x "$NODE_CACHE/$NODE_NAME/bin/node" ]]; then
  say "Downloading Node $NODE_VERSION ($NARCH)"
  base="https://nodejs.org/dist/v$NODE_VERSION"
  curl -fsSL "$base/$NODE_NAME.tar.gz" -o "$NODE_CACHE/$NODE_NAME.tar.gz"
  curl -fsSL "$base/SHASUMS256.txt" -o "$NODE_CACHE/SHASUMS256-$NODE_VERSION.txt"
  (cd "$NODE_CACHE" && grep " $NODE_NAME.tar.gz\$" "SHASUMS256-$NODE_VERSION.txt" | shasum -a 256 -c -) \
    || die "Node tarball checksum mismatch"
  tar -xzf "$NODE_CACHE/$NODE_NAME.tar.gz" -C "$NODE_CACHE"
fi
NODE_HOME="$NODE_CACHE/$NODE_NAME"
export PATH="$NODE_HOME/bin:$PATH"
export COREPACK_ENABLE_DOWNLOAD_PROMPT=0
export NEXT_TELEMETRY_DISABLED=1
say "Using $(node --version) for builds"

# ── Sources at their pinned refs ────────────────────────────────────────
# A local checkout is exported with `git archive` (committed files only, so
# .env and other untracked secrets never reach the bundle); otherwise cloned.
fetch() { # name local repo ref dest → prints commit sha
  local name=$1 local=$2 repo=$3 ref=$4 dest=$5
  mkdir -p "$dest"
  if [[ -z "${CI:-}" && -d "$local/.git" ]]; then
    [[ -z "$(git -C "$local" status --porcelain)" ]] \
      || warn "$name: $local has uncommitted changes; building committed $ref only"
    git -C "$local" archive --format=tar "$ref" | tar -x -C "$dest"
    git -C "$local" rev-parse "$ref"
  else
    [[ -n "$repo" ]] || die "$name: no checkout at $local and no repo URL in scripts/release.env"
    git clone --quiet "$repo" "$dest"
    git -C "$dest" checkout --quiet "$ref"
    git -C "$dest" rev-parse HEAD
    rm -rf "$dest/.git"
  fi
}

say "Fetching agent-log-db@$AGENTLOG_REF"
AGENTLOG_SHA=$(fetch agent-log-db "$AGENTLOG_LOCAL" "$AGENTLOG_REPO" "$AGENTLOG_REF" "$SRC/agentlog")
CLAWD_SHA=""
if [[ $WITH_CLAWD == 1 ]]; then
  say "Fetching clawd@$CLAWD_REF"
  CLAWD_SHA=$(fetch clawd "$CLAWD_LOCAL" "$CLAWD_REPO" "$CLAWD_REF" "$SRC/clawd")
fi

# ── agent-log-db ────────────────────────────────────────────────────────
say "Building agent-log-db"
AL="$SRC/agentlog"
(
  cd "$AL"
  if [[ -f pnpm-lock.yaml ]]; then
    PM="corepack pnpm@$PNPM_VERSION"
    $PM install --frozen-lockfile
    $PM run build
    rm -rf node_modules
    # Hoisted = a flat node_modules with no symlink farm, which copies and
    # signs cleanly inside an app bundle.
    $PM install --prod --frozen-lockfile --config.node-linker=hoisted
  else
    npm ci
    npm run build
    npm prune --omit=dev
  fi
)
[[ -f "$AL/dist/server.js" ]] || die "agent-log-db build did not produce dist/server.js"
for s in stop-hook session-recall prompt-recall summarize; do
  [[ -f "$AL/scripts/$s.mjs" ]] || die "agent-log-db is missing scripts/$s.mjs"
done

# Bundle the embedding model so recall works offline and never has to write
# a cache into the (read-only, signed) app bundle at runtime.
# EMBED_MODEL= (empty) skips this.
EMBED_MODEL=${EMBED_MODEL-Xenova/all-MiniLM-L6-v2}
if [[ -n "$EMBED_MODEL" ]]; then
  say "Pre-fetching embedding model $EMBED_MODEL"
  (cd "$AL" && node --input-type=module -e "
    const t = await import('@huggingface/transformers');
    await t.pipeline('feature-extraction', process.argv[1]);
    console.log('model cache: ' + t.env.cacheDir);
  " "$EMBED_MODEL") \
    || warn "could not pre-fetch the embedding model; recall will download it on first use"
fi

# Drop other platforms' prebuilt binaries (onnxruntime ships linux/win too).
shopt -s nullglob
for d in "$AL"/node_modules/onnxruntime-node/bin/napi-v*/; do
  find "$d" -mindepth 1 -maxdepth 1 ! -name darwin -exec rm -rf {} +
done
shopt -u nullglob

# ── explorer (agent-log-db/web) ─────────────────────────────────────────
if [[ $WITH_EXPLORER == 1 ]]; then
  say "Building explorer"
  # The explorer refuses to load without a reader URL, and `next build` loads
  # every route. The export has no .env, so give the build a placeholder; the
  # real value is read from the environment when the server starts and nothing
  # connects during the build.
  (cd "$AL/web" && npm ci \
    && DATABASE_URL_AGENT_READER="${DATABASE_URL_AGENT_READER:-postgres://build:build@localhost/build}" npm run build \
    && npm prune --omit=dev && rm -rf .next/cache)
fi

# ── clawd ───────────────────────────────────────────────────────────────
if [[ $WITH_CLAWD == 1 ]]; then
  say "Installing clawd"
  (cd "$SRC/clawd" && npm ci --omit=dev)
fi

# ── DevDeck ─────────────────────────────────────────────────────────────
say "Building DevDeck $VERSION ($TRIPLE)"
rustup target add "$TRIPLE" >/dev/null 2>&1 || true
cargo build --release --target "$TRIPLE"

say "Assembling $APP"
mkdir -p "$APP/Contents/MacOS" "$RES/runtime"
cp "target/$TRIPLE/release/devdeck" "$APP/Contents/MacOS/DevDeck"
cp "$NODE_HOME/bin/node" "$RES/runtime/node"
cp "$NODE_HOME/LICENSE" "$RES/runtime/NODE-LICENSE"

mkdir -p "$RES/agentlog"
copy_present() { # from-dir to-dir names...
  local from=$1 to=$2; shift 2
  for p in "$@"; do
    if [[ -e "$from/$p" ]]; then cp -R "$from/$p" "$to/"; fi
  done
}
copy_present "$AL" "$RES/agentlog" package.json dist scripts db node_modules
if [[ $WITH_EXPLORER == 1 ]]; then
  mkdir -p "$RES/explorer"
  copy_present "$AL/web" "$RES/explorer" package.json next.config.mjs next.config.js .next public node_modules
fi
if [[ $WITH_CLAWD == 1 ]]; then
  mkdir -p "$RES/clawd"
  (cd "$SRC/clawd" && tar -cf - --exclude=docs --exclude=.env --exclude='.env.*' .) | tar -xf - -C "$RES/clawd"
fi

# Icon (same recipe as bundle-macos.sh).
ICONSET="$WORK/DevDeck.iconset"
mkdir -p "$ICONSET"
for size in 16 32 128 256 512; do
  sips -z $size $size assets/icon-1024.png --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
  sips -z $((size * 2)) $((size * 2)) assets/icon-1024.png --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$RES/DevDeck.icns"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>DevDeck</string>
  <key>CFBundleDisplayName</key><string>DevDeck</string>
  <key>CFBundleIdentifier</key><string>dev.devdeck.app</string>
  <key>CFBundleExecutable</key><string>DevDeck</string>
  <key>CFBundleIconFile</key><string>DevDeck</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

DEVDECK_SHA=$(git rev-parse HEAD 2>/dev/null || echo unknown)
cat > "$RES/release.json" <<JSON
{
  "version": "$VERSION",
  "arch": "$ARCH",
  "builtAt": "$(date -u +%Y-%m-%dT%H:%M:%SZ)",
  "node": "$NODE_VERSION",
  "devdeck": "$DEVDECK_SHA",
  "agentlog": "$AGENTLOG_SHA",
  "clawd": "${CLAWD_SHA:-not bundled}",
  "explorer": $([[ $WITH_EXPLORER == 1 ]] && echo true || echo false)
}
JSON

# ── Sign ────────────────────────────────────────────────────────────────
if [[ -n "${DEVDECK_SIGN_IDENTITY:-}" ]]; then
  say "Signing with $DEVDECK_SIGN_IDENTITY"
  sign() { codesign --force --timestamp --options runtime --sign "$DEVDECK_SIGN_IDENTITY" "$@"; }
  # Every nested Mach-O first (native addons, dylibs, vendored CLIs), then
  # node with its JIT entitlements, then the app itself.
  while IFS= read -r -d '' f; do
    if file -b "$f" | grep -q 'Mach-O'; then sign "$f"; fi
  done < <(find "$RES" -type f \( -name '*.node' -o -name '*.dylib' -o -name '*.so' -o -perm -u+x \) ! -path "$RES/runtime/node" -print0)
  sign --entitlements scripts/node.entitlements.plist "$RES/runtime/node"
  sign "$APP"
  codesign --verify --deep --strict --verbose=2 "$APP"
else
  warn "DEVDECK_SIGN_IDENTITY not set: ad-hoc signing (runs on this Mac; Gatekeeper will block it elsewhere)"
  codesign --force --deep --sign - "$APP"
fi

# ── DMG ─────────────────────────────────────────────────────────────────
say "Creating $DMG"
STAGE="$WORK/dmg"
mkdir -p "$STAGE"
cp -R "$APP" "$STAGE/"
ln -s /Applications "$STAGE/Applications"
rm -f "$DMG"
hdiutil create -volname "DevDeck" -srcfolder "$STAGE" -ov -format UDZO "$DMG" >/dev/null

if [[ -n "${DEVDECK_SIGN_IDENTITY:-}" ]]; then
  codesign --force --timestamp --sign "$DEVDECK_SIGN_IDENTITY" "$DMG"
  if [[ -n "${NOTARY_PROFILE:-}" ]]; then
    say "Notarizing (keychain profile $NOTARY_PROFILE)"
    xcrun notarytool submit "$DMG" --keychain-profile "$NOTARY_PROFILE" --wait
  elif [[ -n "${NOTARY_KEY:-}" ]]; then
    say "Notarizing (API key $NOTARY_KEY_ID)"
    xcrun notarytool submit "$DMG" --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER" --wait
  else
    warn "no notary credentials: signed but not notarized"
  fi
  if [[ -n "${NOTARY_PROFILE:-}${NOTARY_KEY:-}" ]]; then
    xcrun stapler staple "$DMG"
  fi
fi

du -sh "$APP" "$DMG"
say "Done: $DMG"
