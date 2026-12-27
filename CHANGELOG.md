# Changelog

All notable changes to Veyron. Versions follow [Semantic Versioning](https://semver.org/); the version is set once, in `Cargo.toml`, and the release files are checked against it by the tests.

## 0.1.3 — programs use the GPU by themselves

- The package contains **DynamicGPU 0.2.0**. Its setup can let the programs you open use an NVIDIA primary GPU while Linux has it, and the host GPU while a machine has it. The desktop always stays on the host GPU.
- Neither installing nor upgrading switches this on. `sudo dynamicgpu setup install` does, after showing what it writes. See [Programs on the GPU](docs/USER_GUIDE.md#programs-on-the-gpu).
- Programs started at login, DynamicGPU, Veyron and Brave stay on the host GPU.
- More programs may have the GPU open, and all of them have to be closed before **Start with GPU…**. The checks name them, as before.
- Removing the package also removes these settings, except files you have edited or added.
- The package is built from source tarballs attached to the releases of both projects. They are reproducible, so the PKGBUILD pins both checksums, also Veyron's own.

### Verified

- The tests of both projects, and installing, upgrading, and removing the package in an isolated Arch system without a GPU of its own.
- Temporary copies of the new settings on the reference laptop: OpenGL, EGL and Vulkan programs and Firefox ran on the NVIDIA GPU, KWin and Plasma stayed on the Intel GPU.
- Installed over 0.1.2 on the reference laptop, and the new settings written and loaded there without a logout.
- Not verified on real hardware: which GPU programs use with the installed settings, moving the GPU with this version, and games from Steam.

## 0.1.2 — export, import, and DynamicGPU in the package

Export and import were rebuilt, so that a machine really arrives on another computer. The package now contains DynamicGPU 0.1.0, which can move an NVIDIA GPU by itself.

### Export

- A complete export is the default. It contains every disk as a standalone image, the UEFI variables, and a manifest with the size and SHA-256 of each file. Installation media are left out unless selected.
- The folder is named `….partial` until every image was checked. An interrupted export continues with the disks that are left.
- Disks that belong to another user, such as those of `qemu:///system`, are read through libvirt. Copies are sparse, and share blocks with the original where the file system allows it.
- The package records which physical GPU the machine had, for the import to compare.

### Import

- Everything is checked before the first change, and shown as one plan. One click then runs all steps; the separate confirmation is gone.
- Packed exports (`.tar.gz`, `.tar.zst`, `.tar.xz`) are unpacked, once.
- Folders are created and written through libvirt's storage pool where you may not write yourself.
- Finished disks are kept after a failure or an interruption, and are not copied again.
- Machine type, emulator, firmware, networks, shared folders, and devices that this computer does not have are adapted or removed, and named in the plan.
- UUID and MAC addresses are kept unless they are in use here, or new ones are requested.
- The machine is read back and checked before success is reported. A failed check removes the definition and keeps the disks.
- A GPU is assigned again only if this computer has exactly one of the same model and every check for an assignment passes.

### DynamicGPU

- The package contains **DynamicGPU 0.1.0**, built from its tagged release (`https://github.com/wessobesso/Dynamic_GPU`, tag `v0.1.0`, checksum pinned), at the same places as DynamicGPU's own package, with its menu entry and the hook that stops a removal while the GPU is not with Linux. The package license is now `GPL-3.0-or-later` and `MIT`.
- `provides=dynamicgpu` and `conflicts=dynamicgpu`: there is never a second `/usr/bin/dynamicgpu`. Replacing the separate package keeps the GPU roles but takes back the settings it wrote; open DynamicGPU once afterwards.
- Veyron switches with the `dynamicgpu` program. DynamicGPU's older transfer scripts are used only if no program can switch, or to return a GPU that they moved.
- An unverified computer can switch, with a warning. AMD and Intel GPUs are refused; Veyron never uses DynamicGPU's trial option. Builds from before the 0.1.0 release can only be read.
- The System Check shows whether libvirt also refuses to start a machine whose GPU has not moved.

### Fixed

- An ISO, disk, or other file in a home folder could not be opened by machines of `qemu:///system`, because QEMU runs there as an account of its own. Veyron now lets exactly this account, as libvirt names it, enter the closed folders on the way and read the ISO, with entries in their access lists. This happens when an ISO is chosen for a new or an existing machine and again before every start, so machines that failed before work without a change. The path stays as it was chosen, nobody else gains access, and what no machine needs any more is withdrawn. Only folders of removable drives that belong to root need a password.
- **Start with GPU** checks and prepares these files before the GPU moves. If that fails, nothing is transferred.
- A machine whose GPU was assigned permanently could not use runtime switching unless the GPU was removed and assigned again. **Start with GPU** now accepts it as it is, if DynamicGPU can move exactly that GPU. **Assign for runtime switching** can take such a machine over by changing only Veyron's note; no device is added or changed.
- WirePlumber and the services of the NVIDIA driver no longer block **Start with GPU** when DynamicGPU says that its switch makes them let go. Every other program still does.
- The checks of a GPU that DynamicGPU can move no longer ask for `vfio-pci` at boot.
- A connection to a libvirt daemon that had stopped or restarted was used until Veyron was restarted. Veyron now notices and connects again.
- Removing an element from a definition could damage it if the element contained another one of the same name.
- ACPI tables and other files that extra QEMU options name are part of a package since this version. Their imported copies can now also be read by QEMU of `qemu:///system`, and leaving out one of several equal options no longer damages the order of the others.
- An option that has to be left out, because its file is missing or it connects to the socket of a program that does not run, is a warning that says what the guest loses and how to keep it. An export warns about such sockets.
- Tests that write to `qemu:///system` run only with `VEYRON_TEST_SYSTEM_LIBVIRT=1`.

### Machines that are left alone

- A guest that puts itself to sleep is shown as **Asleep**, not as Paused, and **Resume** wakes it. Before, Resume asked libvirt for something that it always refuses for a sleeping guest.
- New machines do not offer sleep and hibernation to the guest. Windows sleeps by itself after some time without input, and with a passed-through GPU it may not wake up again. Existing machines keep their definition; **Settings > Advanced > Let the guest sleep and hibernate** changes it.
- The details say why a machine is paused: on request, a disk error, the watchdog, a crash of the guest, or stopped by QEMU without a reason.
- Veyron notices every five seconds what happened to machines without it, shows unwanted stops, and writes each change with its time and reason to its log. It never acts on a machine by itself.
- If QEMU cannot continue a machine after an internal error, the message says so and where the reason is.

### Secure Boot

- **New** and **Settings > System** have a switch for Secure Boot beside the firmware, which is now either legacy BIOS or UEFI. **New** also has the switch for the virtual TPM 2.0. A switch that cannot work here is disabled and says why.
- The operating system **Windows 11** selects UEFI, Secure Boot, TPM 2.0, and the processors, memory, and disk size that its Setup requires, and the window says if something is missing.
- Machines with Secure Boot now have keys. Arch's firmware comes without any, so Secure Boot was not active in the guest although the machine was set up for it. New machines get Microsoft's keys.
- **Settings** shows the real state from the machine's UEFI variables, and can enroll the keys in an existing machine. They go into a new file; the present one is never written, and existing keys are never replaced.
- The UEFI variables of machines in `qemu:///system`, which only QEMU's account may read, are read and created through libvirt. This works also if the storage pool does not list the file yet, as after the first start of a machine; it failed with *Storage source conflict with pool*. Exports of such machines had the same problem.
- A file with new keys is created for the account that runs QEMU, read back, and compared before the definition names it. It is removed again if the settings are not saved.
- Installed UEFI firmware is found through the descriptions that distributions provide for QEMU, not only by file name.
- The firmware of a machine can be changed also where libvirt had added its own description of it.
- A machine with legacy BIOS gets a TPM with the TIS interface. The other one needs UEFI.

### Windows installation

- Windows Setup showed an empty list of disks in new machines, because it has no driver for the VirtIO disk that they used. **New** now finds the disc with these drivers (`virtio-win.iso`), checks that it has the right one for the disk, and attaches it as a second drive.
- Without a usable driver disc, a Windows machine gets a SATA disk and an Intel network adapter, which Windows supports by itself. The window says so. The connection of the disk can also be chosen: VirtIO, VirtIO SCSI, or SATA.
- VirtIO without drivers has to be confirmed for a Windows machine.
- The steps for Windows Setup, with the folder of the driver, are shown before and after the creation. A button opens the download page; nothing is downloaded by itself.
- **Settings > Storage** shows, attaches, replaces, and detaches the driver disc. Both ISO paths have a file dialog.
- The bus of an existing disk can be changed. libvirt refused it, because the disk kept its place on the old controller and could get the name of the CD drive.
- An ISO that was deleted no longer keeps other settings from being saved.

### Runtime GPU switching

- A GPU that was returned without Veyron, for example with `sudo dynamicgpu`, still counted as away, and its machine could not start until the computer was restarted. Veyron now checks the bound drivers, the machines, and DynamicGPU's state, and closes the transfer if all agree that Linux has the GPU. In any doubt it stays open.
- **Return GPU to host** ran the older transfer scripts for such a GPU. They refused, and the GPU was marked as not verified. Now nothing is run for a GPU that is already back.

### Networks

- Guests got no address and no internet where UFW is on, as on CachyOS: UFW drops their DHCP and DNS requests and forwarded connections, without a log entry. **Networks** now names this and the exact missing rules, and can add them after you enter your password. They are limited to the bridge and subnet of the network.
- A missing or failed `dnsmasq`, a stopped network, and switched-off forwarding are named too, also in the System Check.
- Creating or starting a machine warns if its network cannot work.

### Console

- Captured keyboard and mouse stay with the machine again until **Right Alt+Enter**: the mouse cannot leave the picture of the machine, not even to the buttons above it. The behavior of 0.1.0 and 0.1.1, which releases them on such a click, can be chosen for each machine in the console window (**Automatic release**).
- **Fullscreen** shows only the picture of the machine. The bar with the buttons appears when the free mouse touches the top edge.
- If a laptop sends volume, brightness, or another symbol instead of F1 to F12 while the keyboard is captured, the console says so and names Fn and Fn lock. Such keys were ignored without a word before.
- The desktop of the guest follows the size of the console window, also after a reconnect. It gets the real pixels of the display, and is then shown pixel by pixel instead of scaled.
- New machines with a SPICE display have the channel of the SPICE agent. Without it nothing in the guest could learn the size of the window.
- A VNC server is asked for another size only if it offers that.

### Verified

- Console capture and full screen: a KWin 6.8 session of its own with simulated input, with VNC and SPICE machines. Not done: with a mouse by hand, on X11, or with other desktops.
- Console: a running Windows 11 with a VirtIO GPU, beside a passed-through NVIDIA GPU, followed the window from 1350×945 to 2561×1496 on a display with 150 %, and accepted 3840×2160. Positions of the pointer were exact.
- Networks: in a network namespace of its own, with the UFW rules of a CachyOS installation, dnsmasq, and real DHCP packets, a guest got no answer before the repair, and an address, DNS, and connections to the outside after it. Other services of the host stayed closed. Not done: the repair on a running host.
- Windows installation: the directories of the published driver disc 0.1.302 and a Windows 11 ISO were read. Definitions with both discs, and every change of the disk bus, were accepted by libvirt. Not done: running Windows Setup.
- Guest sleep: a machine that puts itself to sleep, wakes, and is stopped by QEMU ran against real libvirt. Not done: Windows 11 with a passed-through GPU left alone for hours after guest sleep was turned off.
- Automated: 627 tests. Export and import ran against real libvirt with disposable machines on `qemu:///session`: complete round trips with UEFI, Secure Boot, and TPM, damaged and incomplete packages, cancellation and resumption, name, UUID, and MAC conflicts, folders without write permission, and a restarted libvirt daemon. A private libvirt daemon in a user namespace stands in for `qemu:///system`, with a storage pool and a disk that belong to root.
- Secure Boot: definitions with Secure Boot, TPM 2.0, and added keys were accepted by libvirt, and the variable files were read by `virt-fw-vars` of virt-firmware with the same keys that it enrolls itself. A libvirt daemon of its own, with a pool of root and variables of another account, stands in for `qemu:///system`: enrollment, repeated changes, missing permission, a refused definition, and damaged variables. Not done: starting a machine or Windows 11 Setup with them.
- GPU switching with DynamicGPU 0.1.0, started from Veyron: 13 moves for a Windows 11 guest and 12 returns on the reference laptop, all completed. The guest ran after 12 of the moves; after one it stopped within a second.
- Failure recovery, and the restoration of a GPU at import: simulated hardware and a simulated `dynamicgpu` only.
- On the reference laptop, reading only: the installed DynamicGPU 0.1.0 is recognized, and the import plan of a real 46 GB Windows 11 package from Veyron 0.1.1 was computed through a read-only connection. That package was not imported again.
- The package was built with `build-local.sh`, with the tests of Veyron and DynamicGPU, and with pacman, its install scripts, and its hook installed, upgraded from 0.1.1, exchanged with the separate `dynamicgpu` package, and removed in a separate root. It was also installed over 0.1.1 on the reference laptop.

### Known limitations

- TPM contents and passwords are not exported. Running machines, block devices, network disks, and encrypted images cannot be exported. Snapshots are not imported.
- GPU switching has been tried on one computer only. Restoring a GPU at import, and recovery from a failed switch, have not been tried on real hardware.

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
