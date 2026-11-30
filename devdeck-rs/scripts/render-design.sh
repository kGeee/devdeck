#!/usr/bin/env bash
# Render every DevDeck screen into design/passes/<pass>/ for the design gallery.
#
#   scripts/render-design.sh 01-theme-fix [project]
#
# Builds the release binary, runs the DEVDECK_SHOTS walk, then writes a
# 1600px JPEG of each screen next to the full PNG folder (kept out of git).
set -euo pipefail
cd "$(dirname "$0")/.."

pass="${1:?usage: render-design.sh <pass-name> [project]}"
project="${2:-projects}"
raw="design/raw/$pass"
out="design/passes/$pass"

cargo build --release --quiet
rm -rf "$raw" "$out"
mkdir -p "$raw" "$out"

DEVDECK_SHOTS="$PWD/$raw" DEVDECK_SHOT_PROJECT="$project" ./target/release/devdeck >/dev/null 2>&1 &
pid=$!
for _ in $(seq 1 120); do
  kill -0 "$pid" 2>/dev/null || break
  sleep 1
done
kill "$pid" 2>/dev/null || true

for f in "$raw"/*.png; do
  sips -Z 1600 -s format jpeg -s formatOptions 82 "$f" --out "$out/$(basename "${f%.png}").jpg" >/dev/null
done
echo "$(ls "$out" | wc -l | tr -d ' ') screens in $out"
