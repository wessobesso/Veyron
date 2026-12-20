#!/bin/bash
# Simulates the script of DynamicGPU with the same name.
GPU=0000:e2:00.0
AUD=0000:e2:00.1
RUN_ID='simulated-restore'
LOG_DIR=@LOG_DIR@
. "$(dirname "$0")/common.sh"

milestone "PHASE=RESTORE_START uid=$(id -u) run=$RUN_ID"
[ "$scenario" = still-running ] && die 10 "qemu still running — refuse restore"
milestone "PHASE=RESTORE_PRE_OK"
[ -n "${SIMULATION_DELAY:-}" ] && sleep "$SIMULATION_DELAY"
[ "$scenario" = return-fails ] && die 17 "gpu nvidia bind fail"
bind "$GPU" amdgpu
milestone "PHASE=GPU_HOST_OK"
bind "$AUD" snd_hda_intel
milestone "PHASE=AUD_HOST_OK"
milestone "PHASE=DONE"
finish "RESTORE_PASS EXIT=0"
