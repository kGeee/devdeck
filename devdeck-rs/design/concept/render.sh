#!/usr/bin/env bash
# Render concept screens at the app's size (1380x860 pt, 2x) to PNG.
#   ./render.sh [page.html ...]   (default: every NN-*.html)
set -euo pipefail
cd "$(dirname "$0")"
chrome="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
mkdir -p out
pages=("$@"); [ ${#pages[@]} -eq 0 ] && pages=([0-9][0-9]-*.html)
for p in "${pages[@]}"; do
  "$chrome" --headless=new --disable-gpu --hide-scrollbars --force-device-scale-factor=2 \
    --window-size=1380,860 --virtual-time-budget=4000 --allow-file-access-from-files \
    --screenshot="$PWD/out/${p%.html}.png" "file://$PWD/$p" >/dev/null 2>&1
  echo "out/${p%.html}.png"
done
