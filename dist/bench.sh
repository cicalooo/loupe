#!/bin/sh
# Times a full-screen capture to a PNG file: the installed loupe against Spectacle.
# Usage: dist/bench.sh [RUNS]  (default 5). Note: `loupe full` also puts each shot on the clipboard.
set -eu
runs=${1:-5}
case "$runs" in
  ''|*[!0-9]*) echo "usage: $0 [RUNS]" >&2; exit 2 ;;
esac
if [ "$runs" -le 0 ]; then
  echo "usage: $0 [RUNS] (must be >= 1)" >&2
  exit 2
fi
bin=$(command -v loupe || echo "$HOME/.local/bin/loupe")
tmp=$(mktemp -d)
trap 'rm -f "$tmp"/*.png; rmdir "$tmp"' EXIT

ms() { date +%s%3N; }

time_runs() { # name, command...
  name=$1; shift
  total=0; best=
  i=0
  while [ "$i" -lt "$runs" ]; do
    t0=$(ms); "$@"; t=$(( $(ms) - t0 ))
    total=$((total + t)); { [ -z "$best" ] || [ "$t" -lt "$best" ]; } && best=$t
    i=$((i + 1))
  done
  printf '%-10s mean %5d ms   best %5d ms   (%d runs)\n' "$name" $((total / runs)) "$best" "$runs"
}

loupe_full() { f=$("$bin" full); [ -n "$f" ] && rm -f "$f"; } # loupe saves to Pictures/Screenshots; drop the test shot
time_runs loupe loupe_full

if command -v spectacle >/dev/null; then
  spectacle_full() { spectacle -b -n -m -o "$tmp/s.png" >/dev/null 2>&1; }
  time_runs spectacle spectacle_full
else
  echo "spectacle not installed; skipped"
fi
