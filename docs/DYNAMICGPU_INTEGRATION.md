# DynamicGPU integration

This document describes how Veyron uses DynamicGPU to move a GPU between the host and a virtual machine.

**Status.** DynamicGPU transfers the GPU of its target laptop in both directions without a restart. That was done repeatedly on 18 and 19 December 2026, and Windows 11 used the GPU in between. Veyron runs the same scripts. A transfer that Veyron itself started has been tested only with simulated scripts and hardware.

## The implementation in DynamicGPU

As of commit `c65730b`:

| Part | What it does |
|---|---|
| `reports/r0/_run_nvidia_to_vfio_once.sh` | Moves the GPU and its audio function from the host drivers to `vfio-pci` |
| `reports/r0/_run_vfio_to_nvidia_once.sh` | Moves both back to `nvidia` and `snd_hda_intel` |
| `nvpcf-proxy` (a systemd service) | Gives `dynamicgpu-win11` the power data that its NVIDIA driver needs. Starts only while both functions are on `vfio-pci`. |
| The `dynamicgpu` program | Inspection, and the guarded reset test. Its commands `switch-to-vm` and `switch-to-host` are not connected to the scripts and exit with code 2. |

The first version of this document looked at the program only and concluded that DynamicGPU cannot transfer a GPU. That was wrong. Some documents in DynamicGPU still say the same, because they were written before the successful runs.

Both scripts:

- need root, and the name of the desktop user;
- are made for one GPU (`0000:02:00.0` and `0000:02:00.1`) and one desktop (KWin on the Intel GPU);
- check the desktop, sound, drivers, IOMMU group, and programs that hold the GPU before the first change, and refuse while any virtual machine runs;
- verify drivers, devices, sound, and desktop afterwards;
- write a log and a status file to `/var/tmp/dynamicgpu`, and refuse to run again while the status file of the last run is there.

A failure in the audio step returns the audio function to the host. Once the GPU itself has left its driver there is no automatic way back. The scripts then stop and say so.

### Evidence

From the status files and logs of the scripts, and independently from the system journal. All of it happened without a restart, and KWin and Xwayland kept running.

| Operation | Successful runs (`EXIT=0`) |
|---|---|
| Host to `vfio-pci` | 18 December 10:39, 11:05, 18:47 |
| `vfio-pci` to host, `nvidia-smi` lists the GPU afterwards | 18 December 10:39, 18:39; 19 December 09:11 |
| `dynamicgpu-win11` ran with the GPU | 18 December 11:09 to 18:39; 18 December 18:48 to 19 December 09:10 |
| Reset of both functions by the kernel when the machine started and stopped | In the journal for both sessions |
| Benchmarks in the guest | Reported by the owner of the computer; no record was found |

## Boundary

| Concern | Owner |
|---|---|
| Binding, recovery, safety checks, verification | DynamicGPU |
| Virtual machine definitions, start, and stop | Veyron |
| Order of transfer and start, record of an open transfer | Veyron |
| Proof of the result | Both: DynamicGPU verifies it, Veyron checks the drivers and displays again |

Nothing is linked or copied, and Veyron repeats none of the steps. DynamicGPU needs no change.

```text
GPUs window ── AppRuntime (veyron-core::gpu::handoff)
                 │  journal and lock (veyron-core::gpu::journal)
                 │  own driver check (veyron-gpu)
                 │  start and power state (veyron-virt)
                 └─ DynamicGpuIntegration ── veyron-ipc ── pkexec ── transfer script
```

## Interface

**Finding it.** Veyron looks when it starts, when the GPUs window reads the hardware, and before each review. It only reads files. A folder chosen in Preferences, GPU (`dynamicgpu_path` in `preferences.json`) is used alone; if it is wrong, Veyron says so instead of using another copy. Otherwise it searches the folders above a `dynamicgpu` program in `PATH`, a `DynamicGPU` folder next to a folder that contains Veyron, the usual places in the home folder, and `/opt`, `/usr/local/share`, `/usr/share`, and `/usr/lib`. The first complete copy wins. `VEYRON_DYNAMICGPU` overrides all of this for development and is never needed.

**Recognizing it.** The scripts must belong to root or the user and must not be writable for everyone. They must contain fixed values for `GPU`, `AUD`, `RUN_ID`, and `LOG_DIR`, and the milestones that Veyron relies on. Otherwise runtime switching stays off and the window says why. Veyron refuses every GPU that the scripts do not name.

**Review.** DynamicGPU has no separate preflight. Its checks are the first part of each script and need root. The review therefore shows Veyron's own checks, the script, its GPU, and the last run, and says that the other checks follow after the authorization.

**Running it.** `pkexec` asks for an administrator password for each direction. The launcher that then runs as root:

1. reads the script and stops if its checksum differs from the checked one (a start also needs the checksum that the review showed);
2. stops if DynamicGPU ran again since the review;
3. moves the status file and log of the last run to `/var/tmp/dynamicgpu/archive-veyron-…`;
4. runs the reviewed text of the script, with `HOST_USER` set to the desktop user, and in a session without a terminal;
5. after a successful transfer to the guest, starts `nvpcf-proxy.service` if it is installed, and waits up to five seconds until it accepts connections. If it does not, the message says so. `dynamicgpu-win11` then does not start, because QEMU cannot connect, and the GPU returns to the host.

Step 3 replaces what was done by hand between the successful runs. It keeps the purpose of DynamicGPU's lock: it happens only if the last run succeeded or stopped before its first change. After any other run somebody has to review the files and move them away.

The two directions also depend on each other. The GPU does not leave the host while the last return still needs a review. It does not return while the transfer to the machine hangs or has no exit code, because another driver change could then block as well.

**Open device files.** Veyron refuses a start while a program of the user has a device file of the GPU open. The script then checks `/dev/nvidia0`, `/dev/nvidiactl`, and the DRM nodes of the GPU for all users, as root. About three seconds pass between that check and the release of the GPU. A program that opens the GPU in this time can make the driver change hang. Do not start programs during a transfer.

**Understanding the result.**

| Script | Veyron |
|---|---|
| Exit code 0 and `TO_VFIO_PASS` or `RESTORE_PASS` | Completed, if Veyron's own check agrees |
| `pkexec` was cancelled, or a refusal by the launcher | Not started |
| A `FATAL` line before the first change (codes 10 and 11) | Not started, with DynamicGPU's reason |
| Audio step failed and `snd_hda_intel` is back (codes 13 and 14) | Undone, if Veyron's own check agrees |
| Code 2: a driver change hangs | Unknown. Only a restart helps. |
| Anything else | Unknown |

`MILESTONE` lines become the progress in the window.

## Flow

### Start with GPU

1. Take the lock. Refuse if another transfer is open.
2. Repeat every check of the review.
3. Write the record: machine, connection, functions, and their present drivers.
4. Run the transfer and show its progress.
5. Verify: DynamicGPU reports success, every function is bound to `vfio-pci`, and every host display that was active still is.
6. Start the virtual machine.
7. If libvirt refuses the start, return the GPU to the host at once and verify that.

This also works for a machine that was not set up by Veyron, such as `dynamicgpu-win11`. Veyron does not change its definition. `managed='yes'` is accepted here, and only here, because the GPU is already on `vfio-pci` when libvirt starts the machine. Several machines may contain the GPU as long as the others are powered off.

### Return to the host

This runs when the machine has stopped while Veyron is open, or on request in the GPUs window. It asks for the password again.

1. Take the lock. Refuse while the machine, or another machine with this GPU, is not powered off.
2. Run the transfer to the host.
3. Verify: DynamicGPU reports success, and every function has the driver that was recorded before.
4. Delete the record.

An automatic return is tried once. If it is cancelled or refused before any change, the GPU stays on `vfio-pci` and **Return GPU to host** tries again.

## Failures

| Failure | What Veyron does |
|---|---|
| DynamicGPU missing, or its scripts are not recognized | Shows the reason. Virtual machines without runtime switching work as usual. |
| A check fails, or programs hold the GPU | Nothing is changed. The reason is shown. |
| Undone, and the recorded drivers are back | Reports the failed transfer and deletes the record. |
| Undone, but the drivers differ | Treats the state as unknown. |
| Failed, no result, or a crash | Treats the state as unknown. |
| Success, but the drivers or a host display do not match | Treats the state as unknown. Does not start the machine. |
| No result 240 seconds after the script began | Reports that DynamicGPU is still running. Never ends it, because an interrupted driver change can block the kernel. |
| Veyron ends during a transfer | The script continues and keeps the lock until it ends. The record shows the open transfer at the next start. |

**Unknown state.** The record stays. Veyron then refuses other transfers, permanent assignments, and machine starts that involve this GPU.

**Recovery.** Open **GPUs** and choose **Return GPU to host**. DynamicGPU checks the present state first. If it refuses, restart the computer: Veyron deletes the record once every function has a host driver after a restart.

## Permanent passthrough and runtime switching

| | Permanent passthrough | Runtime switching |
|---|---|---|
| The host can use the GPU | No | While the machine is off |
| Who binds the drivers | An administrator, at boot | DynamicGPU, at start and stop |
| Needs DynamicGPU | No | Yes |
| Start | **Start** in the main window | **Start with GPU** in the GPUs window |
| Note in the definition | `permanent-passthrough` | `dynamic-handoff`, or none if Veyron did not write it |

Veyron writes `managed='no'` in both modes, so libvirt itself never takes a GPU from the host. Once a GPU is assigned, remove it from the machine before you choose the other mode.

## Files

Veyron keeps the lock, the record, and the output of the last transfer in `$XDG_STATE_HOME/veyron/gpu-transfer/` (normally `~/.local/state/veyron/gpu-transfer/`). Debug builds with simulated hardware use `gpu-transfer-simulated/`.

The lock protects against other windows and other Veyron processes of the same user. It does not stop somebody who runs a script by hand at the same time.

## What is verified

| Operation | Verified with |
|---|---|
| The scripts in both directions, and a guest that uses the GPU | Real hardware, started by hand. See the evidence above. |
| Finding the installed DynamicGPU, recognizing both scripts and their last run, showing the owner | The real installation and GPU, reading only |
| Every result in the table above except a cancelled password, the archive, the checksum, the lock, a slow script | Simulated scripts with the same milestones and exit codes |
| Transfer, refused start, failed transfer, and return in the window | Simulated scripts and hardware, with a disposable machine |
| Start and stop of a machine after a transfer, a cancelled return | Automated tests with a simulated hypervisor |

Not verified yet:

- the scripts started through `pkexec` instead of `sudo`, with the password dialog;
- the start of `nvpcf-proxy.service` by Veyron;
- a physical GPU session that Veyron controls from start to return;
- Veyron itself under Wayland. The session of the target laptop sets `__EGL_VENDOR_LIBRARY_FILENAMES` and `VK_DRIVER_FILES` to Mesa and Intel, so graphics programs do not load the NVIDIA libraries, and none had an NVIDIA file open. Under X11 Veyron opens only the Intel GPU. If it did open the NVIDIA GPU, both checks would refuse the transfer.

## Try it without hardware

Build in debug mode and create a folder with simulated `sys` and `proc` trees that contains a GPU at `0000:e2:00.0` and `.1`. Copy `crates/veyron-ipc/simulation`, replace `@LOG_DIR@` in both scripts with a folder, and set:

```bash
VEYRON_GPU_TEST_ROOT=/path/to/hardware \
VEYRON_DYNAMICGPU=/path/to/copy \
SIMULATION=recovers cargo run -p veyron
```

`SIMULATION` is empty for a transfer that works. The scripts list the other scenarios. A machine never starts with simulated hardware, so **Start with GPU** always ends with the return of the GPU. The file `SIMULATED` makes Veyron run the scripts without root; Veyron never combines them with real hardware.
