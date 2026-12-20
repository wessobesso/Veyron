#!/bin/bash
# Simulates the script of DynamicGPU with the same name: the same milestones,
# exit codes, and one-shot lock. SIMULATION selects what goes wrong.
GPU=0000:e2:00.0
AUD=0000:e2:00.1
RUN_ID='simulated-to-vfio'
LOG_DIR=@LOG_DIR@
. "$(dirname "$0")/common.sh"

milestone "PHASE=START uid=$(id -u) run=$RUN_ID"
milestone "PHASE=PRECHECKS"
[ "$scenario" = held ] && die 10 "holder on /dev/nvidia0"
milestone "PHASE=PRE_PCI_OK"
milestone "PHASE=VFIO_MODULES"
[ -n "${SIMULATION_DELAY:-}" ] && sleep "$SIMULATION_DELAY"
milestone "PHASE=OVERRIDES_VFIO"
milestone "PHASE=AUD_TO_VFIO"
[ "$scenario" = audio-hangs ] && die 2 "HUNG audio unbind from snd_hda_intel — reboot only"
bind "$AUD" vfio-pci
if [ "$scenario" = recovers ]; then
    bind "$AUD" snd_hda_intel
    log "RECOVERY: audio restore attempted; driver=snd_hda_intel"
    die 14 "intel_desktop_gate after audio vfio"
fi
milestone "PHASE=GPU_TO_VFIO"
[ "$scenario" = gpu-fails ] && die 15 "GPU unbind failed rc=1 — do not improvise"
[ "$scenario" = killed ] && kill -9 $$
bind "$GPU" vfio-pci
milestone "PHASE=MID_VFIO_VERIFY"
[ "$scenario" = desktop-fails ] && die 16 "intel_desktop_gate mid_vfio failed — reboot guidance"
[ "$scenario" = silent ] && exit 0
milestone "PHASE=TO_VFIO_DONE"
finish "TO_VFIO_PASS: both on vfio-pci"
