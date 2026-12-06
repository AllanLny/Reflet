#!/bin/bash
# Passive capture for any app process. Usage: capture-app.sh PROCESS_NAME [seconds] [base]
set -u
NAME="${1:?process name}"
DURATION="${2:-3600}"
BASE="${3:-$HOME/Applications/rea-captures}"
D="$BASE/$(date +%Y%m%d-%H%M%S)-$NAME"
mkdir -p "$D"
echo "capture_dir=$D process=$NAME"
log stream --style compact --info --debug --predicate "process == \"$NAME\"" > "$D/unified.log" 2>&1 &
LOG_PID=$!
end=$((SECONDS + DURATION))
while [ $SECONDS -lt $end ]; do
  P="$(pgrep -x "$NAME" | head -1)"
  {
    printf '\n== %s pid=%s\n' "$(date +%H:%M:%S)" "${P:-none}"
    [ -n "${P:-}" ] && lsof -nP -a -p "$P" -i
  } >> "$D/sockets.log" 2>&1
  sleep 5
done
kill "$LOG_PID" 2>/dev/null; wait "$LOG_PID" 2>/dev/null
echo "capture_done=$D"
