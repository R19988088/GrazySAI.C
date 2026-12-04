#!/bin/bash
# Кадры Акварели на большом холсте через скрытый X11 и встроенное виртуальное перо.
# Использование: tools/watercolor-frame-check.sh [путь к GrazySAI]
set -euo pipefail
APP=${1:-$(dirname "$0")/../target/release/GrazySAI}
if ! command -v Xvfb >/dev/null 2>&1; then
    export PATH="$HOME/.local/opt/xtools/root/usr/bin:$PATH"
    export LD_LIBRARY_PATH="$HOME/.local/opt/xtools/root/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
fi
tmp=$(mktemp -d)
trap 'kill "${xv:-}" 2>/dev/null || true; rm -rf "$tmp"' EXIT
python3 - "$tmp/stroke.csv" <<'PY'
import sys
with open(sys.argv[1], 'w') as f:
    for i in range(81):
        phase = 'down' if i == 0 else 'up' if i == 80 else 'move'
        f.write(f'{i * 8},{350 + i * 12},450,1,{phase}\n')
PY
Xvfb :78 -screen 0 1600x1000x24 -nolisten tcp >"$tmp/xvfb.log" 2>&1 & xv=$!
sleep 2
kill -0 "$xv"
for size in 400 1000 2000; do
    for run in 1 2 3; do
        DISPLAY=:78 LIBGL_ALWAYS_SOFTWARE=1 PAINT_VIRTUAL_PEN="$tmp/stroke.csv" \
            PAINT_VIRTUAL_PEN_OUT="$tmp/stroke.png" PAINT_FRAMES=1 PAINT_BRUSH=3 \
            PAINT_BRUSH_SIZE="$size" PAINT_CANVAS=2480x3508 \
            timeout 100 taskset -c 0-3 "$APP" 2>"$tmp/app.log"
        grep '^FRAMES ' "$tmp/app.log" | sed "s/^/size=$size run=$run /"
    done
done
