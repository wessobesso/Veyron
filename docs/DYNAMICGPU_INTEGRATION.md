# DynamicGPU integration

This document describes how Veyron uses DynamicGPU to move a GPU between the host and a virtual machine, and to start single programs on that GPU while Linux has it.

**Status.** Veyron 0.1.3 contains DynamicGPU 0.2.0, whose `dynamicgpu` program moves NVIDIA GPUs with the same steps as that of 0.1.0. No real switch had been made with 0.2.0 when Veyron 0.1.3 was prepared. DynamicGPU 0.1.0 has been used on one laptop (Intel Arrow Lake with its integrated GPU, NVIDIA RTX 5060 Laptop GPU). Between 2026-12-24 and 2026-12-26, Veyron 0.1.2 started 13 moves of this GPU to a Windows 11 guest with it, and 12 of the 13 returns; all completed. The guest ran after 12 of the 13 moves; after one it stopped within a second. After one return, systemd refused to start `nvidia-powerd.service` again, because it had been started too often. It then stayed off. DynamicGPU's older transfer scripts moved the same GPU repeatedly, with a Windows 11 guest using it in between, and on 2026-12-20 Veyron 0.1.0 completed a real round trip with them (see [A round trip started from Veyron](#a-round-trip-started-from-veyron)). DynamicGPU's modules for AMD and Intel GPUs are experimental, and Veyron does not offer them.

Since Veyron 0.1.1, **Run on GPU** starts a program on an NVIDIA primary GPU through `dynamicgpu run` while the desktop stays on the host GPU, and such programs keep the GPU from moving to a virtual machine. On 2026-12-21 Veyron's own launch code started `vulkaninfo` and `glxinfo` on the NVIDIA GPU of the same computer with the real DynamicGPU, and its tracking found a started program and its child there (see [Programs on the primary GPU](#programs-on-the-primary-gpu)). A real transfer refused because of such a program has not been tried.

## DynamicGPU today

DynamicGPU is a separate project (MIT license) for computers with two GPUs, shipped inside Veyron's package since 0.1.2 (see [Distribution](#distribution)):

| Role | What it is |
|---|---|
| Host GPU | Usually integrated. Always stays with Linux and drives the desktop. |
| Primary GPU | The GPU that moves between Linux and a virtual machine. |

It treats the processor vendor, the host GPU vendor, and the primary GPU vendor as three independent facts, and picks one implementation for each part:

| Part | Implementations | What it covers |
|---|---|---|
| Platform | Intel, AMD | IOMMU and platform advice |
| Host GPU | Intel, AMD, NVIDIA | Keeping the desktop on the host GPU, and checking that the compositor does not use the primary GPU |
| Switching | NVIDIA, AMD, Intel | Releasing, resetting, and binding the primary GPU and the devices that belong to it |

Its workflow is **Detect → Select → Check → Run → Confirm**. Its `dynamicgpu` program answers the first three in JSON (`discover --json`, `check --json`, `status --json`), runs a switch with `switch-to-vm` and `switch-to-host`, and confirms the result itself before it reports success. For programs such as Veyron, both switch commands have a non-interactive interface: `--json --authorize <command>:<primary GPU address>`. It never asks a question and prints one `dynamicgpu.switch.v1` JSON object for every outcome (DynamicGPU's `docs/INTEGRATION.md`). Its `run -- <program>` starts one program on the primary GPU as the user who runs it (DynamicGPU's `docs/OFFLOAD.md`); every version since 0.1.0 has it.

DynamicGPU decides how far each combination may go:

| DynamicGPU status | Meaning | Veyron |
|---|---|---|
| Verified | This hardware passed a physical round trip | Allows a transfer |
| Unverified, revalidation required | Supported, but this computer has not been verified, or something changed since | Allows a transfer, with a warning in the review to save your work first |
| Experimental | The AMD and Intel switching modules, which DynamicGPU runs only as a supervised trial (`--trial`) | Refuses. Veyron never passes `--trial` |
| Roles unconfirmed | The suggested host and primary GPU have not been confirmed, or no longer match the hardware | Refuses, and gives no authorization; asks you to open DynamicGPU to confirm them |
| Action needed, not implemented, roles unclear, unsupported | Something must change first, or the combination is not supported | Refuses, with DynamicGPU's reasons |

Builds from before the 0.1.0 release name themselves `(normal build)` or `(hardware test build)`. Veyron reads their findings, but does not let them switch, because their interface and safety checks differ.

## Distribution

Since Veyron 0.1.2, the `veyron` Arch package contains DynamicGPU; since 0.1.3 it is **DynamicGPU 0.2.0**. The PKGBUILD downloads the source tarball attached to DynamicGPU's release (`https://github.com/wessobesso/Dynamic_GPU`, release `v0.2.0`, checksum pinned), builds it as DynamicGPU's own package does (`cargo build --release --package dynamicgpu-cli`), runs DynamicGPU's own tests, and installs it to the same places:

| Path | What |
|---|---|
| `/usr/bin/dynamicgpu` | The program |
| `/usr/share/applications/dynamicgpu.desktop` | Its entry in the application menu |
| `/usr/share/libalpm/hooks/dynamicgpu-remove.hook` | Asks `dynamicgpu setup may-remove` before pacman removes the package, and stops the removal while the GPU is not with Linux. Its target is `veyron` instead of `dynamicgpu` |
| `/usr/share/doc/dynamicgpu/` | Its README, changelog, and user documentation |
| `/usr/share/licenses/veyron/DynamicGPU-LICENSE` | Its MIT license |

The package `provides=dynamicgpu=0.2.0` and `conflicts=dynamicgpu`, so there is never a second `/usr/bin/dynamicgpu`: DynamicGPU's own package, built from its repository, remains an alternative that pacman swaps in or out, and both use the same state in `/var/lib/dynamicgpu`. DynamicGPU's menu, `setup`, its libvirt check (`/etc/libvirt/hooks/qemu.d/50-dynamicgpu`, which calls `/usr/bin/dynamicgpu`), and `dynamicgpu run` therefore work unchanged.

DynamicGPU's old transfer scripts are not packaged, because they contain one laptop's PCI addresses. Veyron still finds them in a DynamicGPU checkout (see [Interface](#interface)).

**Settings of DynamicGPU's setup.** An upgrade keeps them. Removing the package runs `dynamicgpu setup remove`, as DynamicGPU's own package does, which deletes only files DynamicGPU wrote and nobody has edited. Replacing the separate `dynamicgpu` package with Veyron's removes them as well, so DynamicGPU has to be opened once afterwards; the GPU roles are kept.

**Automatic offloading.** DynamicGPU 0.2.0 can let every program opened from the desktop use the primary GPU while Linux has it, through a systemd settings file for `app-*.service` units, a udev rule, and files in `/etc/dynamicgpu`. The package only brings the program; `dynamicgpu setup install` writes the files after a `yes`, and `setup remove`, which the removal of the package runs, deletes them. DynamicGPU keeps Veyron itself on the host GPU, because Veyron would otherwise have the GPU open and block its own transfers. Programs that use the GPU this way carry no `DYNAMICGPU_OFFLOAD` mark; Veyron's and DynamicGPU's checks find them by the device files they have open.

**The check in libvirt.** One of these settings is a libvirt hook (`/etc/libvirt/hooks/qemu.d/50-dynamicgpu`). It refuses the start of any machine whose GPU has not moved, whichever program starts it. Veyron makes the same check before its own starts, and the System Check shows whether the hook is there.

## Supported hardware

What Veyron can do depends on what DynamicGPU says, so this table repeats DynamicGPU's own claims (from its `docs/COMPATIBILITY.md`). Veyron adds no hardware rules of its own beyond those noted under [Vendor handling in Veyron](#vendor-handling-in-veyron).

| Processor | Host GPU | Primary GPU | DynamicGPU implementation | Physically verified | Veyron |
|---|---|---|---|---|---|
| Intel | Intel iGPU | NVIDIA | Scripts and Rust | **Scripts only**, on one computer | Transfer scripts; or the program, as a trial |
| AMD | AMD iGPU | NVIDIA | Rust | No | Program, as a trial, simulated only |
| Intel or AMD | Intel or AMD iGPU | AMD | Rust | No | Program, as a trial, simulated only |
| Intel or AMD | Intel or AMD iGPU | Intel discrete (Arc) | Rust | No | Program, as a trial, simulated only |
| Intel or AMD | Discrete host GPU of another vendor | NVIDIA, AMD, or Intel | Rust | No | Program, as a trial, simulated only |
| Any | NVIDIA | NVIDIA | Refused by DynamicGPU | — | Refused |

Single-GPU computers are out of scope for DynamicGPU and therefore for runtime switching. Permanent passthrough works without DynamicGPU on any vendor.

## Two engines

Veyron runs DynamicGPU in one of two ways. Both run as root through `pkexec`, as a separate process.

| Engine | What runs | When Veyron uses it |
|---|---|---|
| Transfer scripts | `reports/r0/_run_nvidia_to_vfio_once.sh` and `_run_vfio_to_nvidia_once.sh`, unchanged | Only for the GPU the scripts name, if no program can switch, and to return a GPU that they moved |
| `dynamicgpu` program | `dynamicgpu switch-to-vm --json --authorize …` or `switch-to-host --json --authorize …` | Whenever a program is found that can switch |

A GPU always returns with the engine that moved it, as DynamicGPU requires. Veyron reads its own record and DynamicGPU's (`status --json`) before either direction: if DynamicGPU's shows the GPU on the VM side, or a program switch that did not finish (`moving`, `needs_attention`, `reboot_required`), the program is responsible, and the scripts never touch the GPU, even the one they name. If a program is found but its `status` cannot be read, Veyron refuses rather than guess.

### The transfer scripts

| Part | What it does |
|---|---|
| `reports/r0/_run_nvidia_to_vfio_once.sh` | Moves the GPU and its audio function from the host drivers to `vfio-pci` |
| `reports/r0/_run_vfio_to_nvidia_once.sh` | Moves both back to `nvidia` and `snd_hda_intel` |
| `nvpcf-proxy` (a systemd service) | Gives the Windows guest of DynamicGPU the power data that its NVIDIA driver needs. Starts only while both functions are on `vfio-pci`. |

Both scripts:

- need root, and the name of the desktop user;
- are made for one computer: they contain the PCI addresses of one GPU and its audio function, and expect KWin on an integrated Intel GPU;
- check the desktop, sound, drivers, IOMMU group, and programs that hold the GPU before the first change, and refuse while any virtual machine runs;
- verify drivers, devices, sound, and desktop afterwards;
- write a log and a status file to `/var/tmp/dynamicgpu`, and refuse to run again while the status file of the last run is there.

A failure in the audio step returns the audio function to the host. Once the GPU itself has left its driver there is no automatic way back. The scripts then stop and say so.

#### Evidence

From the status files and logs of the scripts, and independently from the system journal. All of it happened without a restart, and KWin and Xwayland kept running.

| Operation | Result (`EXIT=0`) |
|---|---|
| Host to `vfio-pci` | Three successful runs |
| `vfio-pci` to host, `nvidia-smi` lists the GPU afterwards | Three successful runs |
| The Windows 11 guest ran with the GPU | Two sessions of more than seven hours each |
| Reset of both functions by the kernel when the machine started and stopped | In the journal for both sessions |
| Benchmarks in the guest | Reported, but not recorded |

#### A round trip started from Veyron

On 2026-12-20, with the installed `veyron 0.1.0-1` package on the same computer (Intel Arrow Lake processor, Intel integrated GPU `0000:00:02.0` driving the laptop panel, NVIDIA RTX 5060 Laptop GPU `0000:02:00.0` with its audio function `0000:02:00.1`, IOMMU group 12), under a KDE Plasma Wayland session. The engine was the transfer scripts, which Veyron chose because they name this GPU. From DynamicGPU's logs and status files in `/var/tmp/dynamicgpu`, Veyron's transfer output, and the system journal:

| Step | Time | Result |
|---|---|---|
| **Start with GPU…** for `dynamicgpu-win11`: `pkexec` session through Veyron's launcher, authorized in the polkit dialog | 22:41:47 | Accepted |
| Host to `vfio-pci` by the script | 22:41:47–22:41:53 | `TO_VFIO_PASS`: both functions on `vfio-pci`, `/dev/vfio/12` free, Intel desktop intact |
| Veyron started the machine | 22:41:54 | `dynamicgpu-win11` running; the user saw the NVIDIA GeForce RTX 5060 Laptop GPU in the guest's Device Manager |
| The machine stopped | 22:43:33 | Guest ran for about 1 min 40 s |
| **Return GPU to host…**: `pkexec` session through Veyron's launcher | 22:43:40 | Accepted |
| `vfio-pci` to host by the script | 22:43:40–22:43:47 | `RESTORE_PASS EXIT=0`: `nvidia` and `snd_hda_intel` bound again, `nvidia-smi` lists the GPU, desktop and sound checks passed |

KWin, Xwayland, and Plasma kept running on the Intel GPU throughout, and no restart was needed. Afterwards both machines were shut off and the drivers were the same as before the test. This verifies Veyron's control of the transfer scripts, its authorization through `pkexec`, its start of the machine after a verified transfer, and its return, on this one computer. It says nothing about the `dynamicgpu` program or other hardware. The guest session was short, and no workload or benchmark ran in it.

## Boundary

| Concern | Owner |
|---|---|
| Detection, role selection, vendor implementations, compatibility checks | DynamicGPU |
| Binding, release, reset, recovery, safety checks, verification | DynamicGPU |
| Confirming GPU roles, setup, and verification records | DynamicGPU, in its own terminal menu |
| Virtual machine definitions, start, and stop | Veyron |
| Order of transfer and start, record of an open transfer | Veyron |
| Showing DynamicGPU's findings and asking for consent | Veyron |
| Proof of the result | Both: DynamicGPU verifies it, Veyron reads DynamicGPU's record and checks the drivers and displays again |
| The environment of a program started on the primary GPU, and the checks under DynamicGPU's lock | DynamicGPU (`dynamicgpu run`) |
| What a program is started with, its output, the checks shown before, and the list of started programs | Veyron |

Nothing of DynamicGPU is linked, and Veyron repeats none of its switching steps; it runs DynamicGPU as a separate process. DynamicGPU's terminal interface (its menu and its interactive commands) is not used; Veyron reads its JSON and shows the result in its own windows. DynamicGPU needs no change. Two small pieces follow DynamicGPU's code instead of calling it, because no command offers them: how a process started with `dynamicgpu run` is recognized (`veyron-gpu`, so that the GPUs window can list them without root), and the same test in the launcher of the transfer scripts, which predate `dynamicgpu run`. Veyron does not set the offload variables itself; only DynamicGPU does.

```text
GPUs window ── AppRuntime (veyron-core::gpu::handoff)
                 │  journal and lock (veyron-core::gpu::journal)
                 │  own driver check (veyron-gpu)
                 │  start and power state (veyron-virt)
                 └─ DynamicGpuIntegration ── veyron-ipc ─┬─ dynamicgpu discover/check/status --json (as the user)
                                                         ├─ dynamicgpu run -- <program> (as the user)
                                                         └─ pkexec ── transfer script, or dynamicgpu switch-to-…
```

In the code, `veyron-core::integration::dynamicgpu` holds the port and the types Veyron understands (`TransferEngine`, `DynamicGpuSelection`, `SelectionStatus`, `ImplementationMatch`, `OffloadAvailability`, `OffloadStarted`). `veyron-core::gpu::offload` holds the checks before a start and one file for each vendor (`nvidia.rs`, `amd.rs`, `intel.rs`). `veyron-ipc::dynamicgpu` is the adapter: `mod.rs` finds DynamicGPU and chooses the engine, `scripts.rs` runs the scripts, `program.rs` reads the program's JSON and runs its switch, and `run.rs` starts programs. `veyron-gpu::programs` recognizes started programs.

## Interface

**Finding it.** Veyron looks when it starts, when the GPUs window reads the hardware, and before each review. A folder chosen in Preferences, GPU (`dynamicgpu_path` in `preferences.json`) is used alone; if it is wrong, Veyron says so instead of using another copy. Otherwise it searches, in this order: a `dynamicgpu` program in `PATH`, the packaged `/usr/bin/dynamicgpu` (also when `PATH` does not contain `/usr/bin`), a `DynamicGPU` folder next to a folder that contains Veyron, `~/DynamicGPU`, `~/Documents/DynamicGPU`, `~/Projects/DynamicGPU`, `~/.local/share/dynamicgpu`, and `/opt/dynamicgpu`, `/opt/DynamicGPU`, `/usr/local/share/dynamicgpu`, `/usr/share/dynamicgpu`, `/usr/lib/dynamicgpu`. In folders it looks for the transfer scripts and for `target/release/dynamicgpu`. The first program found is used, unless a later one can switch and it cannot. The scripts come from the first folder that has them. The window and the System Check name the copy in use. `VEYRON_DYNAMICGPU` overrides all of this for development and is never needed.

**Recognizing it.** Every file must belong to root or the user and must not be writable for everyone.

- The scripts must contain fixed values for `GPU`, `AUD`, `RUN_ID`, and `LOG_DIR`, and the milestones that Veyron relies on.
- The program must be a real executable, never the menu launcher `dynamicgpu` at the top of a source folder. `dynamicgpu --version` must answer `dynamicgpu <version>`. It can switch only if `dynamicgpu switch-to-vm --help` offers `--authorize`, and if its version does not name an earlier build.
- Every JSON answer is read field by field. A value that Veyron does not know, such as a new status, makes Veyron refuse that DynamicGPU and say so.

Otherwise runtime switching stays off and the window says why. A test copy (marked by a `SIMULATED` file) is never combined with a real one.

**GPU roles.** DynamicGPU decides which GPU stays with Linux (the host GPU) and which moves (the primary GPU), and the user confirms this once in DynamicGPU's guided setup, from the application menu or with `dynamicgpu` in a terminal. Veyron never saves or changes roles. It reads whether they are confirmed from `check --json` each time, so a DynamicGPU that was never set up, or whose roles no longer match the hardware, counts as unconfirmed: the review then carries no authorization. The transfer scripts are made for one fixed GPU and do not use these roles.

**Detect, select, check.** Veyron runs `dynamicgpu discover --json`, `check --json`, and `status --json` as the desktop user. These commands only read. The GPUs window shows, for the selected GPU, whether it is DynamicGPU's host or primary GPU, the processor vendor, both GPU roles and whether they are confirmed, the selected platform, host GPU, and switching implementations, DynamicGPU's status with its reasons, and what changed since a verification. Veyron refuses every GPU that is not DynamicGPU's primary GPU, or that the scripts do not name.

**Review.** DynamicGPU's own checks need root and run first in every switch, so the review shows what can be known before the authorization:

| Engine | Checks in the review |
|---|---|
| Both | Veyron's checks of the machine, the GPU, open device files, host displays, and the lock |
| Scripts | The script, its GPU, its last run; DynamicGPU's record of an unfinished switch; changes since the scripts were verified |
| Program | The version, the three implementations, the GPU roles, the devices that move, the GPU that the confirmation authorizes, DynamicGPU's record of the last switch, its verification status |

**Running it.** `pkexec` asks for an administrator password for each direction.

With the scripts, the launcher that runs as root:

1. reads the script and stops if its checksum differs from the checked one (a start also needs the checksum that the review showed);
2. stops if DynamicGPU ran again since the review;
3. if `/var/lib/dynamicgpu` exists, takes DynamicGPU's lock (`/var/lib/dynamicgpu/lock`) exclusively, without waiting, and keeps it until the script has ended, as DynamicGPU's own switch does. If a switch of the program or a starting `dynamicgpu run` holds it, the transfer is refused before any change;
4. for a transfer to the guest only, while holding that lock, refuses while any process carries the mark of `dynamicgpu run` for this GPU, and, as root, while any process cannot be inspected (see [Programs on the primary GPU](#programs-on-the-primary-gpu));
5. moves the status file and log of the last run to `/var/tmp/dynamicgpu/archive-veyron-…`;
6. runs the reviewed text of the script, with `HOST_USER` set to the desktop user, and in a session without a terminal;
7. after a successful transfer to the guest, starts `nvpcf-proxy.service` if it is installed, and waits up to five seconds until it accepts connections. If it does not, the message says so. A guest that uses the proxy then does not start, because QEMU cannot connect, and the GPU returns to the host.

Step 5 replaces what was done by hand between the successful runs. It keeps the purpose of DynamicGPU's lock: it happens only if the last run succeeded or stopped before its first change. After any other run somebody has to review the files and move them away.

With the program, the launcher that runs as root:

1. copies the program into a private folder and stops if its checksum differs from the one the review showed;
2. runs, in a session without a terminal, one of

   ```text
   dynamicgpu switch-to-vm --json --authorize switch-to-vm:<primary GPU>
   dynamicgpu switch-to-host --json --authorize switch-to-host:<primary GPU>
   ```

   Nothing is written to its standard input, which is Veyron's lock and is never read.

**Authorization.** The review names the primary GPU that DynamicGPU's confirmed roles move, and an *Authorization* check says that confirming the review authorizes this command for this GPU only. The address travels in the review's token, so the authorization is always for the GPU you saw. DynamicGPU checks the form first, then compares the address with its confirmed primary GPU under its own lock. If the roles were confirmed again for another GPU in between, it refuses (`authorization.state: "mismatch"`), nothing changes, and Veyron asks you to review again. Veyron cannot authorize a switch without confirmed roles: the review then has no token. Every other check of DynamicGPU still applies; the authorization only replaces the typed `yes` of its terminal commands.

The two directions also depend on each other. The GPU does not leave the host while the last return still needs a review. It does not return while the transfer to the machine hangs or has no exit code, because another driver change could then block as well.

**Open device files.** Veyron refuses a start while a program of the user has a device file of the GPU open (`/dev/nvidia*`, the DRM nodes of the GPU, and `/dev/kfd` for AMD GPUs). DynamicGPU then checks all users, as root. A program that opens the GPU between that check and the release can make the driver change hang. Do not start programs during a transfer.

**Started programs.** Independently of open files, a start is refused while a program started with **Run on GPU** or `dynamicgpu run`, or anything it started, still runs on this GPU, whether it has opened the GPU yet or not. See [Programs on the primary GPU](#programs-on-the-primary-gpu).

**Understanding the result.**

| Scripts | Veyron |
|---|---|
| Exit code 0 and `TO_VFIO_PASS` or `RESTORE_PASS` | Completed, if Veyron's own check agrees |
| `pkexec` was cancelled, or a refusal by the launcher | Not started |
| A `FATAL` line before the first change (codes 10 and 11) | Not started, with DynamicGPU's reason |
| Audio step failed and `snd_hda_intel` is back (codes 13 and 14) | Undone, if Veyron's own check agrees |
| Code 2: a driver change hangs | Unknown. Only a restart helps. |
| Anything else | Unknown |

`MILESTONE` lines become the progress in the window.

The program answers with one JSON object. Veyron reads it field by field and never looks at its messages to decide; they are only shown to you.

1. The object runs from the first `{` to the last `}` of what DynamicGPU printed. Anything around it is kept for the message.
2. It must name the format `dynamicgpu.switch.v1`, have every field with a known value, be for the command that ran, and its `exit_code` must equal the real exit code. Otherwise it is unusable (see below).
3. `result` decides, checked against the other fields:

| `result` (exit code) | Veyron |
|---|---|
| `completed` (0) | Completed only if `succeeded` is true, `error` is empty, the authorization was `accepted`, `verification.performed` and `verification.passed` are true, `record.position` is the requested side (`vm` or `host`), and `assignment` shows the reviewed GPU with the right owner (`vfio` or `vm` on the VM side, `linux` back home). Then Veyron's own driver and display check must agree as well. Anything else is Unknown |
| `completed` with `record_mismatch` (5) | Unknown: moved and verified, but not recorded |
| `refused` (1), `usage` (2) | Not started, with `error.code` and DynamicGPU's reasons, if `started` is false. Otherwise Unknown |
| `unauthorized` (3) | Not started. For `mismatch`: DynamicGPU's primary GPU is no longer the reviewed one; review again |
| `rolled_back` (4) | Undone, only if `rollback.succeeded` is true and the record and owner show the GPU back on Linux. Otherwise Unknown |
| `needs_attention` (5) | Unknown, with the verification and rollback problems |
| `reboot_required` (6) | Unknown: a driver is stuck; restart the computer and do not try again |
| `interrupted` (7) | Unknown: DynamicGPU stopped part-way |
| `ready`, or anything that does not fit | Unknown |

Every message for you contains DynamicGPU's error message and details, the error code, the problems that its verification and rollback found, and its advice.

**No usable answer.** If DynamicGPU printed no JSON, for example because it was killed, or the answer is cut off, malformed, in another format version, or contradicts its exit code, Veyron reads `dynamicgpu status --json`:

| Saved state | Veyron |
|---|---|
| A switch is running, or the record shows `moving`, `needs_attention`, or `reboot_required` | Unknown, with DynamicGPU's advice. Nothing is retried |
| The record and the owner show the GPU unchanged (Linux before a switch to the VM side, VFIO before a return) | Not started |
| Anything else, including a record that shows the requested side | Unknown. Without an answer, the verification is not confirmed, so this is never taken as success |
| `status` cannot be read | Unknown |

While DynamicGPU runs, the window shows that it is switching the GPU. The JSON interface reports no steps in between.

## Programs on the primary GPU

The desktop of a computer set up for DynamicGPU runs on the host GPU, and its desktop file keeps graphics programs there too (`VK_DRIVER_FILES`, `__EGL_VENDOR_LIBRARY_FILENAMES`), so that the primary GPU stays free to move. **Run on GPU** starts one program on the primary GPU anyway, while Linux has it, without changing anything for the rest of the session.

**Starting.** In the GPUs window, select the primary GPU, type the program and its arguments (for example `vkcube`, `~/GravityMark/GravityMark.x64 -vk`, or `sh -c 'env | grep NV'`), and choose **Run on GPU**. Veyron splits the line like a terminal (quotes, backslashes, `~/`), but runs no shell: variables, pipes, and redirections are refused with a hint to use `sh -c`. It then runs, as the desktop user, without `pkexec`:

```text
dynamicgpu run -- <program> <arguments…>
```

in the program's own folder (the home folder for a name looked up in `PATH`), with standard input closed and the output in `~/.local/state/veyron/programs/<program>.log`, emptied at each start of that program. The program is not ended when Veyron quits.

**What the program receives.** DynamicGPU, not Veyron, sets the environment, for that program only: it removes `VK_DRIVER_FILES`, `VK_ICD_FILENAMES`, `__EGL_VENDOR_LIBRARY_FILENAMES`, and `DISABLE_LAYER_NV_OPTIMUS_1`, sets `__NV_PRIME_RENDER_OFFLOAD=1`, `__GLX_VENDOR_LIBRARY_NAME=nvidia`, and `__VK_LAYER_NV_optimus=NVIDIA_only` (Vulkan, OpenGL through GLX, and EGL on Wayland), and marks it with `DYNAMICGPU_OFFLOAD=<GPU address>`. KWin's settings and everything else pass unchanged. Veyron's own environment, the desktop's, and every other program's stay as they are.

**Checks.** The GPUs window shows them, in this order, and **Run on GPU** is enabled only when all pass. Veyron checks them again under its lock right before the start, and DynamicGPU checks again under its own lock:

| Check | Passes when |
|---|---|
| GPU roles | DynamicGPU's roles are confirmed and this is its primary GPU (never the host GPU) |
| GPU vendor | DynamicGPU can start programs on this vendor: NVIDIA only |
| DynamicGPU | A DynamicGPU with `run` was found (a test copy only together with simulated hardware) |
| Owner | Linux has every function of the GPU: no `vfio-pci`, no open transfer in Veyron's record, DynamicGPU's owner is Linux, and the GPU is on the `nvidia` driver |
| Device files | The GPU's render node, `/dev/nvidiaN`, and `/dev/nvidiactl` exist |

A refusal starts nothing and names the failed check. When DynamicGPU itself refuses (exit code 125, 126, or 127 with a `dynamicgpu run:` line), Veyron shows that line, for example *The primary GPU is with the VM side. Return it first*.

**Result.** Veyron waits until it sees its program carry the mark, up to 15 seconds, and then reports it as running on the GPU with its process ID. A program that ends before is reported with its exit code; one that is not seen in time is reported as started but not yet confirmed. When a program ends, the GPUs window reads the hardware again.

**Tracking.** Every process that a started program creates inherits the mark, children and grandchildren included. Veyron finds them as DynamicGPU does, by reading the environment each process was started with (`/proc/<pid>/environ`) and matching the whole entry, the GPU's address included:

- nothing is written down: a program that has exited or crashed is no longer found, but its children are, because they may still render;
- a zombie, or a process whose first thread has exited, is read through a thread that still runs; with none left, it cannot use the GPU and is not counted;
- processes of other users cannot be read without root; the window says how many, and the switch, run as root, checks them;
- a process number that is used again belongs to a new process with its own environment.

The GPUs window lists started programs under **Programs on this GPU** and in the runtime details, and the review of **Start with GPU** refuses while any is listed (*Programs on the GPU*). If processes could not be read, that check is shown as not verified, and the root side decides.

**Locks.** Within Veyron, a start and a transfer take the same lock (`gpu-transfer/lock`), so a program cannot start during a transfer, and a transfer does not begin while a start is being checked. `dynamicgpu run` holds DynamicGPU's lock shared from its checks until the program has started; DynamicGPU's switch, and now also Veyron's launcher of the transfer scripts, hold it exclusively and look for marked programs while holding it. A start from a terminal therefore cannot slip between the check and the transfer either.

**Vendors.** Each vendor has its own place in `veyron-core::gpu::offload`, with the drivers and device files it needs, mirroring DynamicGPU's `offload/<vendor>.rs`:

| Primary GPU | Veyron |
|---|---|
| NVIDIA, `nvidia` driver | Supported, as verified by DynamicGPU on the reference laptop with an Intel host GPU |
| AMD | Prepared, refused: DynamicGPU does not start programs on AMD primary GPUs yet |
| Intel | Prepared, refused: DynamicGPU does not start programs on Intel primary GPUs yet |

Neither Veyron nor DynamicGPU claims more. A vendor is enabled only after DynamicGPU has added and verified it.

**Limits** (from DynamicGPU's `docs/OFFLOAD.md`):

- A program that hands its work to a copy that is already running, such as a second Steam, stays on the host GPU. Close the running copy first.
- A program that overwrites its own environment loses its mark; the check for open device files still stops a transfer while it uses the GPU.
- Vulkan still lists the Intel GPU after the NVIDIA GPU; a program that picks a device by number should use device 0.
- Desktop entries and Steam are not changed. For Steam, use the launch option `dynamicgpu run -- %command%`.
- A terminal started on the GPU counts as a started program, and so does everything run from it. So does Veyron, if it was itself started with `dynamicgpu run`.
- Monitoring tools that open `/dev/nvidia*` for sensors block a transfer through the device-file check, even when they render on the host GPU.

### Troubleshooting

| Symptom | What to do |
|---|---|
| **Run on GPU** is disabled | The checks above it say why. The System Check says whether the DynamicGPU found has `dynamicgpu run`; an older DynamicGPU needs an update. |
| *DynamicGPU cannot start programs on an AMD/Intel primary GPU yet* | Not supported yet, by design |
| *Linux does not have the whole GPU* | The GPU is on `vfio-pci` or has no driver. **Return GPU to host** first, or check `dynamicgpu status` |
| *uses X, but programs can only start on it with nvidia* | Install and load the NVIDIA driver (`nvidia-utils` and the kernel module) |
| *Device files: … is missing* | The NVIDIA module is not loaded completely; `nvidia-smi` should list the GPU |
| *a GPU transfer is running right now* | Wait until the transfer has finished |
| The program still reports Intel or Mesa | It handed its work to a copy already running, or rewrote its environment. Try `sh -c 'env \| grep -E "VK_\|EGL\|NV_\|GLX\|DYNAMICGPU"'` with **Run on GPU**: `VK_DRIVER_FILES` and `__EGL_VENDOR_LIBRARY_FILENAMES` must be missing from its log |
| **Start with GPU** says programs are still running | Close them, and what they started; the GPUs window lists them. `sudo dynamicgpu status` lists those of every user |
| *DynamicGPU is busy right now* when a transfer starts | A switch of the program or a starting `dynamicgpu run` holds DynamicGPU's lock. Try again in a moment |
| Is the GPU really used? | `nvidia-smi pmon -c 1` shows the program with type `G` or `C+G` and a non-zero `sm` value while it renders |

## Vendor handling in Veyron

Veyron reads the vendor of each GPU from its PCI vendor ID (Intel `8086`, AMD `1002`, NVIDIA `10de`). DynamicGPU makes every switching decision; Veyron adds only these checks of its own:

| Vendor | Veyron |
|---|---|
| NVIDIA | Counts `/dev/nvidia*` users as users of the GPU. Two NVIDIA GPUs are refused by DynamicGPU. |
| AMD | Counts `/dev/kfd` (ROCm) users as users of every `amdgpu` GPU, because that device is shared. Tells an AMD integrated GPU apart from an AMD card also when the integrated GPU reports itself as a VGA device, by its AMD processor sibling functions. |
| Intel | Refuses a definition with `managed='yes'` for an Intel GPU, also for **Start with GPU**, because libvirt would then replace `vfio-pci` with Intel's own VFIO driver, as DynamicGPU's VM guard also refuses. Intel Arc audio on a separate bus belongs to the GPU when the kernel links it to the card; which devices a VM receives is decided in its own definition. |

## Flow

### Start with GPU

1. Take the lock. Refuse if another transfer is open.
2. Repeat every check of the review.
3. Write the record: machine, connection, functions, and their present drivers.
4. Run the transfer and show its progress.
5. Verify: DynamicGPU reports success, every function is bound to `vfio-pci`, and every host display that was active still is. With the program, DynamicGPU's record must also show the GPU on the VM side.
6. Start the virtual machine.
7. If libvirt refuses the start, return the GPU to the host at once and verify that.

This also works for a machine that was not set up by Veyron. Veyron does not change its definition. `managed='yes'` is accepted here, and only here, because the GPU is already on `vfio-pci` when libvirt starts the machine. Intel GPUs are the exception: see [Vendor handling in Veyron](#vendor-handling-in-veyron). Several machines may contain the GPU as long as the others are powered off.

### Return to the host

This runs when the machine has stopped while Veyron is open, or on request in the GPUs window. It asks for the password again.

1. Take the lock. Refuse while the machine, or another machine with this GPU, is not powered off.
2. Run the transfer to the host.
3. Verify: DynamicGPU reports success, and every function has the driver that was recorded before.
4. Delete the record.

**A return without Veyron**, for example with `sudo dynamicgpu` in a terminal. The record is only a note; the drivers that the kernel has bound decide who has the GPU. Whenever Veyron reads an open record, it compares it with the computer and deletes it if all of this is true:

- every recorded function has exactly the driver from before the transfer, and none is `vfio-pci`;
- no transfer of Veyron holds the lock;
- Veyron is connected to the libvirt of the machine, and every machine with this GPU is powered off;
- `dynamicgpu status` says that Linux has the GPU, and no switch of it runs, is unfinished, or contradicts the drivers.

If one of these is false or cannot be read, the record and all refusals stay. **Return GPU to host** for a GPU that is already back moves nothing and runs no script. The devices in a definition of a powered-off machine say nothing about who has the GPU.

An automatic return is tried once. If it is cancelled or refused before any change, the GPU stays on `vfio-pci` and **Return GPU to host** tries again.

## Failures

| Failure | What Veyron does |
|---|---|
| DynamicGPU missing, or its scripts or program are not recognized | Shows the reason. Virtual machines without runtime switching work as usual. |
| A DynamicGPU from before its 0.1.0 release | Shows its findings, and says that switching needs DynamicGPU 0.1.0 or newer |
| An AMD or Intel primary GPU | Shows DynamicGPU's findings, and refuses to move it |
| DynamicGPU's status does not allow switching | Shows DynamicGPU's reasons. Roles, setup, and verification are done with DynamicGPU in a terminal. |
| DynamicGPU's record shows an unfinished switch | Refuses both directions and shows DynamicGPU's advice |
| A check fails, or programs hold the GPU | Nothing is changed. The reason is shown. |
| Undone, and the recorded drivers are back | Reports the failed transfer and deletes the record. |
| Undone, but the drivers differ | Treats the state as unknown. |
| Failed, no result, or a crash | Treats the state as unknown. |
| Success, but the drivers or a host display do not match | Treats the state as unknown. Does not start the machine. |
| No result 240 seconds after DynamicGPU began | Reports that DynamicGPU is still running. Never ends it, because an interrupted driver change can block the kernel. |
| Veyron ends during a transfer | DynamicGPU continues and keeps the lock until it ends. The record shows the open transfer at the next start. |

**Unknown state.** The record stays. Veyron then refuses other transfers, permanent assignments, and machine starts that involve this GPU.

**Recovery.** Open **GPUs** and choose **Return GPU to host**. DynamicGPU checks the present state first. If the GPU is verifiably back already, Veyron only deletes the record. If it refuses, restart the computer: Veyron deletes the record once every function has a host driver after a restart.

## Permanent passthrough and runtime switching

| | Permanent passthrough | Runtime switching |
|---|---|---|
| The host can use the GPU | No | While the machine is off |
| Who binds the drivers | An administrator, at boot | DynamicGPU, at start and stop |
| Needs DynamicGPU | No | Yes |
| Start | **Start** in the main window | **Start with GPU** in the GPUs window |
| Note in the definition | `permanent-passthrough` | `dynamic-handoff`; a GPU without a note, or with the permanent one, can be switched as well |

Veyron writes `managed='no'` in both modes, so libvirt itself never takes a GPU from the host. The devices in the definition are the same in both modes; only the note differs.

**An existing assignment.** A machine that already has exactly the GPU that DynamicGPU moves, with every function, is offered **Start with GPU** while the host has the GPU, whatever its note says. Its definition is not changed. If every function is on `vfio-pci` already, a permanent assignment starts with the ordinary **Start**. Without a DynamicGPU that can move this GPU, the assignment stays permanent, and the start is refused until the GPU is bound to `vfio-pci`.

**Adopting it.** **Assign for runtime switching** on such a machine replaces only the note, after a review. The `<hostdev>` elements, their addresses, and `managed='no'` stay as they are, and no device is added. It is refused if the machine has only a part of the GPU, other host PCI devices, or `managed='yes'`. To go back to the permanent note, remove the GPU and assign it again.

**Files of the machine.** A machine that cannot open its ISO or a disk would fail only after the GPU has moved. The review therefore shows *Files of the machine*, and after the confirmation Veyron first prepares the access (see [Files of system machines](ARCHITECTURE.md#files-of-system-machines)), repeats all checks if that changed anything, and only then writes its record and starts the transfer. A file that is missing or cannot be opened, or a cancelled password dialog, ends the start with the GPU still at the host.

**Processes on the GPU.** `dynamicgpu status --json` says why each process has the GPU open. Veyron does not block a start for the reasons `sound` (WirePlumber, holding only audio controls) and `service` (services of the NVIDIA driver), because DynamicGPU's switch makes them let go. The reasons `program` and `desktop`, any other reason, and an answer without one block it. DynamicGPU checks all of them again as root.

## Exported and imported machines

An export never contains a GPU. It records what each passed-through PCI device was: vendor and device ID, name, function, and which GPU it belonged to. An import compares this with the GPUs of the new computer and shows the result in its plan:

| This computer has | What the import does |
|---|---|
| Exactly one GPU of the same model with the same functions, bound to `vfio-pci` | Assigns it as the original machine had it |
| The same, used by Linux, and DynamicGPU can move it now | Assigns it for runtime switching |
| The same, used by Linux, but DynamicGPU cannot move it | Leaves it out and says what is missing |
| Two or more of them, none, or a package from before 0.1.2 | Leaves it out and says how to assign one later |

An integrated GPU is never chosen. The assignment happens after the machine was imported and verified, through the same review as in the GPUs window; if any check blocks it, the machine stays without a GPU and the result says why. An import never moves a GPU. This has passed simulated tests only.

## Files

The package installs DynamicGPU as listed under [Distribution](#distribution); DynamicGPU keeps its roles, lock, and switch record in `/var/lib/dynamicgpu`, which no package owns and removal keeps.

Veyron keeps the lock, the record, and the output of the last transfer in `$XDG_STATE_HOME/veyron/gpu-transfer/` (normally `~/.local/state/veyron/gpu-transfer/`). Debug builds with simulated hardware use `gpu-transfer-simulated/`. The output of programs started on the GPU is in `$XDG_STATE_HOME/veyron/programs/`.

Veyron's lock protects against other windows and other Veyron processes of the same user, for transfers and for starts. DynamicGPU's own lock (`/var/lib/dynamicgpu/lock`) is held by the program's switch, by `dynamicgpu run` while it starts a program, and since 0.1.1 by Veyron's launcher of the transfer scripts. It does not stop somebody who runs a script by hand at the same time.

## What is verified

| Operation | Verified with |
|---|---|
| The scripts in both directions, and a guest that uses the GPU | Real hardware, started by hand. See the evidence above. |
| A round trip started from Veyron with the scripts: **Start with GPU**, the guest with the GPU, **Return GPU to host**, each through `pkexec` and the polkit dialog | Real hardware, with the installed package, on the one tested computer. See [A round trip started from Veyron](#a-round-trip-started-from-veyron). |
| Round trips started from Veyron 0.1.2 with the `dynamicgpu` program: 13 moves for the guest and 12 returns. Windows 11 ran after 12 of the moves; after one it stopped within a second | Real hardware, with the installed package, on the one tested computer: the system journal, matched with DynamicGPU's own logs |
| The real `dynamicgpu` program's read-only JSON (`discover`, `check`, `status`, `--check` of both directions), with an earlier build also its refusal of a switch through Veyron's real `pkexec` launcher | Real hardware, without a switch |
| Finding the installed DynamicGPU, recognizing both scripts and their last run, showing the owner | The real installation and GPU, reading only (before this version) |
| Every script result in the table above except a cancelled password, the archive, the checksum, the lock, a slow script | Simulated scripts with the same milestones and exit codes |
| Reading `discover`, `check`, and `status`; the authorization, also for another GPU; every switch result above, a record mismatch, a killed process, a malformed or newer answer; the refusal of experimental modules and of builds from before the release, the checksum, the lock, the choice of engine and the recovery | A simulated `dynamicgpu` program that implements the `dynamicgpu.switch.v1` interface with the same fields, results, and exit codes, for every mix of Intel or AMD processor and Intel, AMD, or NVIDIA host and primary GPU, and hand-written responses |
| Vendor detection, two AMD GPUs, `/dev/kfd`, the Intel `managed='yes'` refusal | Automated tests with simulated `sys` and `proc` trees and a simulated hypervisor |
| Transfer, refused start, failed transfer, and return in the window | Simulated scripts and hardware, with a disposable machine |
| Start and stop of a machine after a transfer, a cancelled return | Automated tests with a simulated hypervisor |
| The 0.1.2 and 0.1.3 packages | See *Verified* for each version in the [changelog](../CHANGELOG.md) |
| **Run on GPU** through Veyron's launch code with an earlier DynamicGPU build on the tested computer, Linux owning the GPU: `vulkaninfo --summary` lists the NVIDIA GPU first, `glxinfo -B` reports the NVIDIA renderer, the program carries `DYNAMICGPU_OFFLOAD`, and its exit code arrives (2026-12-21) | Real hardware, without a switch: `VEYRON_REAL_DYNAMICGPU=<DynamicGPU folder> cargo test -p veyron-ipc -- --ignored real_dynamicgpu` |
| Veyron's inventory lists a shell started with the real `dynamicgpu run` and its child on the NVIDIA GPU, nothing on the Intel GPU, every NVIDIA device file present, and nothing once they have ended (2026-12-21) | Real hardware: the same with `-p veyron-gpu` |
| The checks before a start (roles, host GPU, vendor, VM side, open transfer, `vfio-pci`, wrong driver, missing device files, unconfirmed roles, a test copy with real hardware), an empty command, and that a start and a transfer exclude each other, also when a program starts after the review | Automated tests with simulated hardware and a fake DynamicGPU (`veyron-core`) |
| `dynamicgpu run` through the adapter: the environment a program receives and what stays unchanged, arguments, exit codes, a crash, a missing program, the output file, refusals on the VM side, after an unfinished switch, during a switch, without confirmed roles, for AMD and Intel, and a DynamicGPU without `run` | A simulated `dynamicgpu` that implements `run` like DynamicGPU's (`veyron-ipc`) |
| Recognizing started programs: whole-entry matching, children that outlive their parent, real zombies, exited first threads, unreadable processes | Unit tests and real processes of the test (`veyron-gpu`) |
| The launcher of the transfer scripts holds DynamicGPU's lock during the script, refuses while it is busy, and refuses a transfer to the guest while a marked program runs, but not because of zombies | Simulated scripts and real processes, without root (`veyron-ipc`) |

Not verified yet:

- a failed, rolled back, or interrupted switch by the `dynamicgpu` program on real hardware; Veyron's handling of these results was tested with a simulated program that has the same fields. A test that asks the installed DynamicGPU runs only when `VEYRON_TEST_INSTALLED_DYNAMICGPU` is set, and never switches;
- a round trip on any other computer, or with an automatic return when the machine stops while Veyron is open; the verified return used **Return GPU to host**;
- any AMD or Intel primary GPU, any AMD processor, any host GPU other than an Intel integrated GPU;
- a real transfer refused because a started program still runs, by Veyron's review or by the launcher of the scripts as root; DynamicGPU has not verified its own refusal on hardware either. The launcher's lock and scan ran in tests as the user only;
- **Run on GPU** clicked in the window of an installed package; the launch code underneath it ran on hardware, the window with simulated hardware;
- the start of `nvpcf-proxy.service` by Veyron;
- Veyron itself under X11, or under a Wayland session set up differently. During the verified round trip Veyron ran under Wayland and held no NVIDIA file. The desktop session of the tested computer sets `__EGL_VENDOR_LIBRARY_FILENAMES` and `VK_DRIVER_FILES` to Mesa and Intel, so graphics programs do not load the NVIDIA libraries, and none had an NVIDIA file open. Under X11 Veyron opens only the Intel GPU. If it did open the NVIDIA GPU, both checks would refuse the transfer.

## Try it without hardware

Build in debug mode and create a folder with simulated `sys` and `proc` trees that contains a GPU at `0000:e2:00.0` and `.1`. Copy `crates/veyron-ipc/simulation`, replace `@LOG_DIR@` in both scripts with a folder, and set:

```bash
VEYRON_GPU_TEST_ROOT=/path/to/hardware \
VEYRON_DYNAMICGPU=/path/to/copy \
SIMULATION=recovers cargo run -p veyron
```

`SIMULATION` is empty for a transfer that works. The scripts list the other scenarios. A machine never starts with simulated hardware, so **Start with GPU** always ends with the return of the GPU. The file `SIMULATED` makes Veyron run the scripts without root; Veyron never combines them with real hardware.

The simulated program also implements `run`, with the same refusals and environment as DynamicGPU's; its scenario `no-run` is a DynamicGPU without it. **Run on GPU** then starts real programs, as you, with that environment.

To try the program engine instead, remove `reports/` from the copy and set `VEYRON_DYNAMICGPU=/path/to/copy/bin/dynamicgpu`. `SIMULATION_CPU`, `SIMULATION_HOST`, and `SIMULATION_PRIMARY` (`intel`, `amd`, `nvidia`) choose the hardware it reports, and `SIMULATION` its scenario; the program lists them all, for example `unverified`, `refused`, `rolls-back`, `attention`, `stuck`, `killed`, `malformed`, or `schema`. It keeps its record in `SIMULATION_STATE`, or in a folder under `/tmp`.
