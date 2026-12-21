# Changelog

All notable changes to Veyron. Versions follow [Semantic Versioning](https://semver.org/); the version is set once, in `Cargo.toml`, and the release files are checked against it by the tests.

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
