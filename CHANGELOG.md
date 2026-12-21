# Changelog

All notable changes to Veyron. Versions follow [Semantic Versioning](https://semver.org/); the version is set once, in `Cargo.toml`, and the release files are checked against it by the tests.

## 0.1.1 — programs on the primary GPU

Integrates the newest DynamicGPU: starting single programs on its primary GPU with `dynamicgpu run`, and the protection of transfers against such programs.

### Programs on the primary GPU

- **Run on GPU** in the GPUs window starts one program, with its arguments, on DynamicGPU's primary GPU while Linux has it. Veyron runs `dynamicgpu run -- <program>` as the desktop user. DynamicGPU removes the desktop's limits to the host GPU (`VK_DRIVER_FILES`, `VK_ICD_FILENAMES`, `__EGL_VENDOR_LIBRARY_FILENAMES`) from that program's environment only, adds NVIDIA's PRIME render offload settings for Vulkan, OpenGL (GLX), and EGL on Wayland, and marks the program. KDE Plasma, KWin, and every other program stay on the host GPU; nothing session-wide changes.
- Before a start, Veyron checks that the GPU is DynamicGPU's confirmed primary GPU, that Linux has every part of it (not `vfio-pci`, no open transfer, DynamicGPU's own owner and record agree), that it is on the `nvidia` driver, and that its render device, `/dev/nvidiaN`, and `/dev/nvidiactl` exist. DynamicGPU checks again under its lock. A refusal starts nothing and says why.
- The GPUs window lists the programs started on the GPU, and everything they started, while they run, with the checks that decide whether another can start. Each program's output goes to `~/.local/state/veyron/programs/<program>.log`.
- Only NVIDIA primary GPUs are supported, as in DynamicGPU. AMD and Intel primary GPUs have their own place in the code, but are refused until they have been tried on real hardware.
- The System Check says whether the DynamicGPU found has `dynamicgpu run`.

### Switching protection

- A transfer to a virtual machine is refused while a program started on the GPU, or anything it started, still runs, whether it has opened the GPU yet or not. Programs are found by the mark that `dynamicgpu run` gives them, as DynamicGPU does: a program that has exited or crashed is no longer counted, its children still are, and zombies are not. Veyron checks this in the review, and again under its lock right before the transfer.
- The launcher of DynamicGPU's transfer scripts, which knows nothing of `dynamicgpu run`, now takes DynamicGPU's lock exclusively for the whole transfer, as DynamicGPU's own switch does, and, as root, refuses a transfer to the machine while marked programs run or while a process cannot be inspected. The return to the host is never held up by them.
- Within Veyron, a start and a transfer hold the same lock, so they cannot overlap; `dynamicgpu run` itself refuses during any switch.

### Other changes

- Preferences shows the real version instead of a fixed one.

### Verified

- Automated: the tests in this release cover the checks before a start, the refusals (VM side, unfinished switch, running switch, unconfirmed roles, AMD and Intel, missing program, missing device files, wrong driver), the environment a program receives, arguments and exit codes, crashes, tracking of children, exited processes and real zombies, the scripts' lock and their refusal while marked programs run, and that starts and transfers exclude each other. They use simulated hardware, a simulated `dynamicgpu` and simulated transfer scripts, and real processes of the test itself.
- On the reference laptop (Intel Arrow Lake with its integrated GPU, NVIDIA RTX 5060 Laptop GPU, KDE Plasma on Wayland), with the real DynamicGPU: see `docs/DYNAMICGPU_INTEGRATION.md` for what was run through Veyron's own code. DynamicGPU itself verified the rendering of `dynamicgpu run` with Vulkan, OpenGL, and EGL on that laptop on 2026-12-21.

### Known limitations

- A real transfer refused because of a running started program has not been tried on hardware, neither by Veyron nor by DynamicGPU; it has passed simulated tests and the scripts' scan has run against real processes.
- AMD and Intel primary GPUs cannot start programs, by design, until they are verified.
- A program that hands its work to a copy that is already running (for example a second Steam), or that rewrites its own environment, is not tracked by the mark; the check for open device files still stops a transfer while it uses the GPU.

## 0.1.0 — first release

The first release, for Arch Linux and Arch-based distributions.

### Virtual machines

- Create, configure, start, stop, and remove QEMU/KVM machines through libvirt, on `qemu:///session` or `qemu:///system`.
- Disks, storage pools, virtual networks, USB devices and controllers, virtual TPM 2.0, UEFI with Secure Boot, CPU topology and pinning, shared folders (VirtIO-FS), and SPICE guest integration.
- Consoles for SPICE and VNC in Veyron's own windows, or in an external viewer.
- Clones, templates, and export and import of machines.
- Removing a machine keeps its disks unless you choose otherwise.

### GPUs

- A GPUs window that shows which GPU drives the Linux desktop and which one can be given to a machine, and why an operation is blocked.
- Permanent assignment of a whole GPU to a powered-off machine, after a review of the exact change.
- Runtime switching with the separate DynamicGPU project: its physically verified transfer scripts, or its `dynamicgpu` program through the non-interactive `--json --authorize` interface (`dynamicgpu.switch.v1`). Every switch is reviewed first, authorized once with your password through polkit, and counted as done only when DynamicGPU's verification, its saved record, and Veyron's own look at the drivers agree.

### Desktop application

- Installs as an Arch package with a desktop entry, icon, and AppStream metadata; starts from the application menu.
- A System Check that opens on the first start, and whenever something required is missing. It lists what is missing, says which package or command fixes it, and changes nothing itself. Also available as `veyron --system-check`.
- Startup failures and crashes are written to `~/.local/state/veyron/veyron.log`, and a failed start is shown as a desktop notification.
- `veyron --version` and `veyron --help`.

### Verified on real hardware

- A full runtime GPU round trip from within Veyron, with the transfer scripts. On a laptop with an Intel Arrow Lake processor and integrated GPU and an NVIDIA RTX 5060 Laptop GPU, the installed 0.1.0 package moved the NVIDIA GPU and its audio function into a Windows 11 guest with **Start with GPU…** (the GPU appeared in the guest's Device Manager), and returned both to the host drivers with **Return GPU to host…**. Each direction was authorized through `pkexec` and the desktop's polkit dialog, and passed DynamicGPU's own verification (`TO_VFIO_PASS`, `RESTORE_PASS`), without a restart; the desktop stayed on the Intel GPU.
- The `dynamicgpu` program's read-only JSON (`discover`, `check`, `status`, and `--check` of both directions) and its refusal of a switch in a normal build, through Veyron's real `pkexec` launcher.

### Known limitations

- Supported on Arch Linux and Arch-based distributions only.
- Real GPU switching from Veyron has been verified only with the transfer scripts, on the one computer above. Switching with the `dynamicgpu` program has passed simulated tests only, and no other hardware combination has been verified; see `docs/DYNAMICGPU_INTEGRATION.md`.
- Running a guest with a permanently assigned GPU has not been tested.
