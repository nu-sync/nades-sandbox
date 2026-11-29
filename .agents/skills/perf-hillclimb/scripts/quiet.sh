#!/bin/bash
# Waits until this Mac is quiet enough to time something: the GPU under 25% for four samples a second apart and the
# one-minute load under $1 (default 3.5). Gives up after $2 seconds (default 900) and exits 1.
#   .agents/skills/perf-hillclimb/scripts/quiet.sh [load] [seconds] && python3 bench/video.py ...
limit=${1:-3.5}
deadline=$(( $(date +%s) + ${2:-900} ))
gpu() { ioreg -r -c IOAccelerator -d 1 | grep -o '"Device Utilization %"=[0-9]*' | head -1 | cut -d= -f2; }
calm=0
while [ "$(date +%s)" -lt "$deadline" ]; do
  load=$(sysctl -n vm.loadavg | awk '{print $2}')
  use=$(gpu)
  if [ "${use:-100}" -lt 25 ] && awk "BEGIN{exit !($load < $limit)}"; then calm=$((calm + 1)); else calm=0; fi
  if [ "$calm" -ge 4 ]; then echo "quiet (load $load, GPU ${use}%)"; exit 0; fi
  /bin/sleep 1
done
echo "not quiet (load $load, GPU ${use:-?}%)"
exit 1
