# DynamicGPU integration

This document describes how Veyron moves a GPU between the host and a virtual machine through DynamicGPU, and what DynamicGPU has to offer for that.

**Status.** Veyron's side is implemented and tested with a simulated DynamicGPU. The DynamicGPU that exists today (commit `c65730b`, December 2026) can inspect hardware but cannot transfer a GPU. Veyron detects this, shows the ownership that DynamicGPU reports, and refuses every transfer. No physical GPU has been transferred through this integration.

## What DynamicGPU supports today

This comes from its source code, not from its plans.

| Area | State |
|---|---|
| GPU discovery (PCI, IOMMU, drivers, DRM) | Implemented, read-only: `status`, `inspect`, `diagnostics --format json` |
| Reset discovery | Implemented, read-only |
| Reset preflight and verification | Implemented for a function-level reset, for the fixed addresses `0000:02:00.0` and `0000:02:00.1`; `reset preflight` also writes files below its working folder |
| Function-level reset | Implemented behind root, a confirmation text, and a passing preflight; not a transfer |
| Binding to `vfio-pci`, release, acquisition | Not implemented |
| `switch-to-host`, `switch-to-vm`, `vm start`, `vm stop` | Placeholders that exit with code 2 |
| Rollback | Only for the reset test |
| Virtual machines | Not implemented; its definitions are managed by hand |
| Stable interface for other programs | None |

Its documents also call the live release from `nvidia` to `vfio-pci` unsupported on the target laptop: the NVIDIA driver can wait forever while it is unbound, and an empty list of users does not prove that the GPU is free. A restart selects the owner there. The integration therefore cannot assume that a transfer is possible because drivers can be bound in principle.

## Boundary

| Concern | Owner |
|---|---|
| Binding, unbinding, reset, rollback, privileges | DynamicGPU |
| Deciding whether this GPU can be transferred at all | DynamicGPU |
| Virtual machine definitions, start, and stop | Veyron |
| Order of transfer and start, record of an open transfer | Veyron |
| Proof of the result | Both: DynamicGPU reports it, Veyron checks the drivers itself |

Veyron runs DynamicGPU as a separate program and reads JSON from it. Nothing is linked or copied. Veyron does not run it as root. If DynamicGPU needs privileges, it has to obtain them itself, for example through polkit.

```text
GPUs window ── AppRuntime (veyron-core::gpu::handoff)
                 │  journal and lock (veyron-core::gpu::journal)
                 │  own driver check (veyron-gpu)
                 │  start and power state (veyron-virt)
                 └─ DynamicGpuIntegration ── veyron-ipc ── `dynamicgpu integration …`
```

## Contract, version 1

This is Veyron's proposal. DynamicGPU does not implement it yet. `simulation/dynamicgpu` in `crates/veyron-ipc` implements it for tests.

Veyron uses the program in `VEYRON_DYNAMICGPU`, or `dynamicgpu` from `PATH`. The file must belong to root or the user and must not be writable for everyone. Every command prints JSON to standard output and exits with 0 if it did what was asked. Unknown fields are ignored.

### `dynamicgpu integration describe`

```json
{"protocol": "dynamicgpu-integration", "version": 1, "dynamicgpu_version": "0.3.0",
 "live_transfer": true, "reason": "", "simulated": false}
```

`live_transfer` is true only if DynamicGPU has verified that this computer can transfer a GPU in both directions without a restart. Otherwise `reason` says why not. `simulated` is true for test programs; Veyron never combines simulated and real hardware.

### `dynamicgpu integration status --device ADDRESS…`

```json
{"owner": "host", "detail": "nvidia is bound and responds"}
```

`owner` is `host`, `guest` (bound to `vfio-pci`), `transitioning`, or `unknown`.

### `dynamicgpu integration preflight --to guest|host --device ADDRESS…`

Changes nothing.

```json
{"passed": true, "token": "…",
 "checks": [{"title": "Driver references", "result": "passed", "detail": "…"}]}
```

`result` is `passed`, `warning`, or `failed`. The token belongs to the checked state. Veyron refuses the transfer if `passed` is false, if any check failed, or if the token is missing.

### `dynamicgpu integration transfer --to guest|host --device ADDRESS… --token TOKEN --operation ID`

Prints one JSON object per line.

```json
{"event": "progress", "step": "Releasing 0000:02:00.1"}
{"event": "result", "outcome": "completed", "owner": "guest", "usable": true, "detail": "…"}
```

| `outcome` | Meaning |
|---|---|
| `completed` | The GPU has the requested owner. `usable` is true only if this was verified, not assumed from a driver name. |
| `rolled_back` | The transfer failed and the previous owner has a usable GPU again. |
| `failed` | The transfer failed and the GPU is in another state. `detail` says which. |

DynamicGPU has to:

- refuse a token that does not match the current state;
- refuse a second transfer while one is running, also from other programs and users;
- never end a program, restart the desktop or a driver stack, or restart the computer to free the GPU;
- keep running if Veyron ends. Standard input and output are files and stay valid;
- not exit while a kernel operation is still pending.

## Flow

### Start with GPU

1. Take the lock. Refuse if another transfer is open.
2. Repeat every check of Veyron and the preflight of DynamicGPU.
3. Write the record: machine, connection, functions, and their present drivers.
4. Run the transfer and show its progress.
5. Verify: DynamicGPU reports `completed`, `guest`, and `usable`; every function is bound to `vfio-pci`; every host display that was active still is.
6. Start the virtual machine.
7. If libvirt refuses the start, return the GPU to the host at once and verify that.

### Return to the host

This runs when the machine has stopped while Veyron is open, or on request in the GPUs window.

1. Take the lock. Refuse while the machine, or another machine with this GPU, is not powered off.
2. Run the preflight and the transfer to the host.
3. Verify: `completed`, `host`, and `usable`; every function has the driver that was recorded before.
4. Delete the record.

An automatic return is tried once. After a failure Veyron waits for the user.

## Failures

| Failure | What Veyron does |
|---|---|
| DynamicGPU missing, too old, or too new | Shows the reason. Virtual machines without runtime switching work as usual. |
| Preflight fails, or programs hold the GPU | Nothing is changed. The review shows every reason. |
| `rolled_back`, and the recorded drivers are back | Reports the failed transfer and that the GPU is with the host again. Deletes the record. |
| `rolled_back`, but the drivers differ | Treats the state as unknown. |
| `failed`, no result, or a crash | Treats the state as unknown. |
| `completed`, but the drivers, the usable state, or a host display do not match | Treats the state as unknown. Does not start the machine. |
| No result in time | Reports that DynamicGPU is still running. Never ends it, because an interrupted driver change can block the kernel. |
| Veyron ends during a transfer | The lock stays with DynamicGPU until it ends. The record shows the open transfer at the next start. |

**Unknown state.** The record stays. Veyron then refuses other transfers, permanent assignments, and machine starts that involve this GPU.

**Recovery.** Open **GPUs** and choose **Return GPU to host**. DynamicGPU checks the present state first. If it refuses, restart the computer: Veyron deletes the record once every function has a host driver after a restart.

## Permanent passthrough and runtime switching

| | Permanent passthrough | Runtime switching |
|---|---|---|
| The host can use the GPU | No | While the machine is off |
| Who binds the drivers | An administrator, at boot | DynamicGPU, at start and stop |
| Needs DynamicGPU | No | Yes |
| Start | **Start** in the main window | **Start with GPU** in the GPUs window |
| Note in the definition | `permanent-passthrough` | `dynamic-handoff` |

Both use `managed='no'`, so libvirt itself never takes a GPU from the host. A GPU belongs to one machine in either mode. Once a GPU is assigned, remove it from the machine before you choose the other mode.

## Files

Veyron keeps the lock, the record, and the output of the last transfer in `$XDG_STATE_HOME/veyron/gpu-transfer/` (normally `~/.local/state/veyron/gpu-transfer/`). Debug builds with simulated hardware use `gpu-transfer-simulated/`.

The lock protects against other windows and other Veyron processes of the same user. Only DynamicGPU can protect against a transfer that somebody starts without Veyron, which is why the contract requires it.

## What is verified

| Operation | Verified with |
|---|---|
| Detecting today's DynamicGPU and showing the owner it reports | The real program and the real GPU, reading only |
| Saving an assignment for runtime switching | Real libvirt with disposable machines and simulated PCI devices |
| Transfer, progress, rollback, crash, timeout, wrong or missing result | Simulated DynamicGPU and simulated hardware |
| Return after a refused start, after a stop, on request, and after Veyron was restarted | Simulated DynamicGPU; the stop with a real disposable machine that had no GPU device |
| Start of a machine after a successful transfer | Automated tests with a simulated hypervisor only |
| Any transfer of a physical GPU | **Not verified** |
| A guest that uses the transferred GPU | **Not verified** |

## Try it without hardware

Build in debug mode, create a folder with simulated `sys` and `proc` trees, and set:

```bash
VEYRON_GPU_TEST_ROOT=/path/to/folder \
VEYRON_DYNAMICGPU=$PWD/crates/veyron-ipc/simulation/dynamicgpu \
SIMULATION=rolls-back cargo run -p veyron
```

`SIMULATION` is empty for a transfer that works. The script lists the other scenarios. A machine never starts with simulated hardware, so **Start with GPU** always ends with the return of the GPU.
