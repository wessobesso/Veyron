# shellcheck shell=bash
# Shared by the simulated transfer scripts. Never touches hardware: it only
# moves driver links in the folder that VEYRON_GPU_TEST_ROOT names, if it is set.
root=${VEYRON_GPU_TEST_ROOT:-}
case $root in
    /sys*|/proc*|/) echo "refusing to use a real system folder" >&2; exit 2 ;;
esac
LOG=$LOG_DIR/$RUN_ID.log STATUS=$LOG_DIR/$RUN_ID.status
mkdir -p "$LOG_DIR"
[ -e "$STATUS" ] && { echo "REFUSE: prior completed STATUS exists: $STATUS" >&2; exit 99; }
: >"$LOG"; : >"$STATUS"
log() { printf '%s\n' "$*" | tee -a "$LOG"; }
milestone() { log "MILESTONE $(date -Is) $*"; printf '%s\n' "$*" >>"$STATUS"; }
die() { rc=$1; shift; log "FATAL rc=$rc: $*"; echo "EXIT=$rc" >>"$STATUS"; exit "$rc"; }
finish() { echo "EXIT=0" >>"$STATUS"; log "$1"; exit 0; }
bind() { # address driver
    [ -n "$root" ] || return 0
    mkdir -p "$root/sys/bus/pci/drivers/$2"
    ln -sfn "$root/sys/bus/pci/drivers/$2" "$root/sys/bus/pci/devices/$1/driver"
}
scenario=${SIMULATION:-}
if [ -n "${SIMULATION_FILE:-}" ]; then scenario=$(cat "$SIMULATION_FILE"); fi
