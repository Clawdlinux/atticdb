#!/usr/bin/env bash
# Starts and stops the Azure bench VM under a spend cap.
#
#   bench/vm.sh start <budget-usd>   start the VM; it is deallocated when the budget runs out
#   bench/vm.sh stop                 deallocate now and drop the local watchdog
#   bench/vm.sh status               power state and the shutdown time
#   bench/vm.sh plan <budget-usd>    print the cap and change nothing
#
# The budget becomes a time cap at the VM's hourly price. 2 things stop the VM at the cap:
# Azure's own auto-shutdown, which runs even if this machine is off, and a local watchdog.
# A budget is required, and a cap over ZDB_MAX_USD is refused.
set -euo pipefail

RG="${ZDB_RG:-ZERODB-BENCH-RG}"
VM="${ZDB_VM:-zdb-g1}"
# Standard_L8s_v3, Central India, pay as you go. Check before changing the VM size.
RATE_USD="${ZDB_RATE_USD:-0.792}"
MAX_USD="${ZDB_MAX_USD:-10}"
STATE="${ZDB_STATE_DIR:-$HOME/.cache/atticdb-bench}"
PIDFILE="$STATE/watchdog.pid"

die() { echo "vm.sh: $*" >&2; exit 1; }

# Whole minutes the budget buys, at least 1 under the budget so rounding never overspends.
minutes_for() {
  awk -v b="$1" -v r="$RATE_USD" -v m="$MAX_USD" 'BEGIN {
    if (b !~ /^[0-9]+(\.[0-9]+)?$/ || b <= 0) { print "bad"; exit }
    if (b > m) { print "over"; exit }
    n = int(b / r * 60) - 1
    print (n < 10 ? "small" : n)
  }'
}

plan() {
  local budget="${1:-}" mins
  [ -n "$budget" ] || die "give a budget in USD, such as: bench/vm.sh start 1.50"
  mins=$(minutes_for "$budget")
  case "$mins" in
    bad) die "budget must be a positive number of USD, got $budget" ;;
    over) die "budget \$$budget is over the cap of \$$MAX_USD. Set ZDB_MAX_USD to raise it" ;;
    small) die "budget \$$budget buys under 10 minutes at \$$RATE_USD/h" ;;
  esac
  STOP_AT=$(date -u -v+"${mins}"M +%H%M 2>/dev/null || date -u -d "+${mins} minutes" +%H%M)
  MINUTES=$mins
  echo "budget \$$budget at \$$RATE_USD/h: $mins minutes, shutdown at $STOP_AT UTC"
}

kill_watchdog() {
  if [ -f "$PIDFILE" ]; then
    kill "$(cat "$PIDFILE")" 2>/dev/null || true
    rm -f "$PIDFILE"
  fi
}

power() {
  az vm get-instance-view -g "$RG" -n "$VM" \
    --query "instanceView.statuses[?starts_with(code,'PowerState')].displayStatus" -o tsv
}

case "${1:-}" in
  plan)
    plan "${2:-}"
    ;;
  start)
    plan "${2:-}"
    mkdir -p "$STATE"
    # Azure's schedule first, so the cap holds even if this machine sleeps or the watchdog dies.
    az vm auto-shutdown -g "$RG" -n "$VM" --time "$STOP_AT" -o none
    kill_watchdog
    nohup sh -c "sleep $((MINUTES * 60)); az vm deallocate -g '$RG' -n '$VM' -o none" \
      >"$STATE/watchdog.log" 2>&1 &
    echo $! >"$PIDFILE"
    az vm start -g "$RG" -n "$VM" -o none
    echo "started $VM at $(date -u +%H:%M) UTC. Stop early with: bench/vm.sh stop"
    ;;
  stop)
    az vm deallocate -g "$RG" -n "$VM" -o none
    kill_watchdog
    echo "$VM: $(power)"
    ;;
  status)
    echo "$VM: $(power)"
    az resource show -g "$RG" -n "shutdown-computevm-$VM" \
      --resource-type Microsoft.DevTestLab/schedules \
      --query "{shutdown_utc:properties.dailyRecurrence.time,status:properties.status}" -o tsv
    if [ -f "$PIDFILE" ] && kill -0 "$(cat "$PIDFILE")" 2>/dev/null; then
      echo "local watchdog: running (pid $(cat "$PIDFILE"))"
    else
      echo "local watchdog: none"
    fi
    ;;
  *)
    sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac
