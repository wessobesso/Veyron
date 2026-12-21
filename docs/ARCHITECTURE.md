# Veyron architecture

Veyron is an open-source Linux desktop virtualization manager using QEMU/KVM through libvirt. It covers VM lifecycle and configuration, storage and networking, hardware settings, safe removal, virtual NVMe disks, limited live attachment of VirtIO disks and network interfaces, offline VirtIO-FS shared-folder settings, guest agent reporting, GPU inventory, and permanent GPU assignment. Runtime switching through DynamicGPU, and programs started on its primary GPU, are described in [DYNAMICGPU_INTEGRATION.md](DYNAMICGPU_INTEGRATION.md).

Related documents:

- [PRODUCT_DESIGN.md](PRODUCT_DESIGN.md) — desktop layout and workflows
- [LICENSING.md](LICENSING.md) — GPL and Slint arrangement

## Product and technical direction

- Veyron owns VM creation, configuration, lifecycle, storage, and virtual network management.
- The hypervisor path is QEMU/KVM through libvirt.
- Both `qemu:///session` and `qemu:///system` are supported.
- Veyron saves permanent GPU assignments in VM definitions. Host GPU isolation and driver binding are not managed here, and Veyron refuses to start guests whose GPU is not ready.
- Runtime switching is done by DynamicGPU, which Veyron runs as a separate program: its transfer scripts, unchanged, or its `dynamicgpu` program. DynamicGPU detects the hardware, selects the GPU roles and the vendor implementations, and checks compatibility; Veyron shows the result and keeps the VM lifecycle.
- New VMs default to Q35 and UEFI, with advanced configuration available.
- Console support includes SPICE and VNC. Looking Glass remains a separate future feature for guests that have independently configured passthrough and shared memory.
- The UI follows familiar VirtualBox desktop patterns and is implemented independently.

## Goals

- Manage virtual machines without DynamicGPU installed or running.
- Keep VM management, GPU management, UI, and service communication separate.
- Remain lightweight: a desktop process, modest dependencies, minimal idle work.
- Grow to VirtualBox-comparable configuration depth without collapsing crate boundaries.

## Non-goals for the current codebase

- Live reconfiguration beyond the explicitly supported disk and NIC attach cases
- Overwriting existing disk volumes
- Deleting a volume without explicit confirmation
- Changing storage configuration on a running virtual machine
- Removing or editing VM network interfaces on a running virtual machine
- Modifying host bridges, interfaces, routes, or firewall rules
- Overwriting existing virtual network definitions
- Deleting a virtual network that still has connected guests
- Binding, unbinding, or resetting PCI devices
- Linked DynamicGPU code, or Veyron's own version of its switching steps or of its offload settings
- Running a privileged helper or resident service

## System context

```text
                 ┌─────────────────────────────────────┐
                 │              Veyron                 │
                 │  Slint UI  →  application runtime   │
                 └───────┬─────────────┬──────────┬────┘
                         │             │          │
                         ▼             ▼          ▼
                   veyron-virt    veyron-gpu   veyron-ipc
                         │             │          │
                         ▼             ▼          ▼
                  QEMU/KVM +      host GPU     optional
                    libvirt      inventory    DynamicGPU
                   session or                 (external,
                    system                    MIT)
```

DynamicGPU remains a separate repository and licensing domain. Veyron talks to it only through the `DynamicGpuIntegration` port. The adapter is `DynamicGpuProgram`, which reads DynamicGPU's JSON (`discover`, `check`, `status`), and runs either its transfer scripts or its `dynamicgpu switch-to-… --json --authorize …` commands, and `dynamicgpu run -- <program>` as the user for **Run on GPU**. The checks before such a start live in `veyron-core::gpu::offload`, with one file per GPU vendor; `veyron-gpu` recognizes the programs it started by DynamicGPU's mark.

## Crate boundaries

### `veyron-core`

Owns the domain model, ports, and orchestration:

- `VmManager`
- `GpuManager`
- `DynamicGpuIntegration`
- `AppRuntime`

It does not own Slint, libvirt calls, GPU binding, or DynamicGPU protocol details.

### `veyron-virt`

Virtualization adapters. `LibvirtHypervisor` implements `VmManager` with a libvirt connection. `DisconnectedHypervisor` remains the fallback when libvirt is unused or unavailable.

It supports both libvirt URIs. Creation allocates new storage volumes, generates domain XML, and defines inactive guests. GPU assignment is stored in domain metadata. This crate does not bind GPUs or call DynamicGPU.

### `veyron-gpu`

Read-only host GPU inventory from sysfs and procfs (`SysfsGpuManager`): PCI functions, IOMMU groups, drivers, display outputs, reset methods, and programs that use a GPU. The compatibility rules live in `veyron-core` (`gpu::passthrough`), and the definition changes in `veyron-virt` (`gpu_xml`).

Debug builds read `VEYRON_GPU_TEST_ROOT`, a folder with simulated `sys` and `proc` trees. The inventory is then marked as simulated and cannot be used to start a VM.

Runtime unbind/rebind of a GPU that the host is using belongs to DynamicGPU, for VMs that are set up for runtime switching. The order of transfer and start, the record of an open transfer, and the check of the result live in `veyron-core` (`gpu::handoff` and `gpu::journal`).

### `veyron-ipc`

Service communication: the client for DynamicGPU (`src/dynamicgpu/`). It finds the transfer scripts and the `dynamicgpu` program, checks that it knows them, reads what DynamicGPU detected, selected, and checked, chooses the engine that moves the GPU, runs it as root through `pkexec`, and turns its output and DynamicGPU's record into results that the core can judge. A transfer is never ended, and it keeps the lock if Veyron ends first.

The interface is described in [DYNAMICGPU_INTEGRATION.md](DYNAMICGPU_INTEGRATION.md). The owner of a GPU comes from `dynamicgpu status --json`.

### `veyron`

Desktop composition root. The UI never calls libvirt or DynamicGPU directly.

## libvirt connections

Veyron supports:

| URI | Role |
|---|---|
| `qemu:///session` | Unprivileged per-user VMs |
| `qemu:///system` | System libvirt, typical requirement for PCI/GPU passthrough |

The active connection is an application preference. VM lists apply to the selected URI. The manager reconnects when the preference changes and can refresh inventory on demand.

A VM that uses host PCI devices or GPU passthrough is expected to live on a connection that can attach those devices, usually `qemu:///system`. Veyron reports a clear configuration error if the selected connection cannot satisfy the VM’s device assignment.

## VM lifecycle

Veyron owns the lifecycle. libvirt is the execution backend. DynamicGPU never starts or stops a VM.

```text
                 define / register
   [no VM] ─────────────────────────► Shut off
                                         │
                          start          │
                    ┌────────────────────┤
                    ▼                    │
                 Running ◄── resume ── Paused
                    │                    ▲
                    │ pause              │
                    ├────────────────────┘
                    │
                    │ ACPI shutdown / power off
                    ▼
                 Shut off
                    │
                    │ save state
                    ▼
                  Saved ── start/restore ──► Running

   Any active state ── unexpected failure ──► Crashed / shut off
   Shut off or saved ── remove ──► [no VM]
```

### States

| State | Meaning |
|---|---|
| Shut off | Defined, not running, no saved runtime |
| Running | Domain is active |
| Paused | Domain is active and frozen |
| Saved | Runtime saved to disk; next start restores |
| Crashed | Last run ended abnormally |

### Operations

| Operation | Owner | Notes |
|---|---|---|
| Create / define | Veyron + `veyron-virt` | Wizard or expert settings produce a `VmConfig` |
| Reconfigure | Veyron | Offline changes always allowed; live changes only where libvirt and the guest support them |
| Start | `veyron-virt` | VMs with a host GPU are checked first; VMs with runtime switching start only from the GPUs window |
| Pause / resume | `veyron-virt` | |
| ACPI shutdown | `veyron-virt` | Preferred stop path |
| Force off | `veyron-virt` | Confirmed fallback |
| Save state | `veyron-virt` | Later milestone if needed after basic lifecycle |
| Remove | Veyron | Unregister, with optional storage deletion |
| Console attach | `veyron-virt` discovery and clients; window in `veyron` | After the VM is running or paused |

Storage lifecycle is also Veyron’s:

- create, attach, detach, and delete virtual disks
- attach and eject installation media
- keep disk files in a per-user or administrator-chosen machine folder

**Lifecycle** — Veyron starts, pauses, resumes, shuts down, and force-stops existing virtual machines. ACPI shutdown never falls through to force stop. Force stop requires explicit confirmation and uses libvirt domain destroy, not `virsh`. Start refuses guests whose host GPU is not ready or that need a transfer first.

**Settings** — Veyron edits inactive domain definitions. Settings load from `VIR_DOMAIN_XML_INACTIVE`. Supported fields are applied surgically so unknown XML, metadata, PCI host devices, and existing disk volume paths stay intact. Saves require confirmation, refuse running guests, and use libvirt define with validation. Existing disk volumes are never created, overwritten, or deleted by the settings path.

**Storage** — Managed through `veyron-virt`. Pools and volumes are listed for both `qemu:///session` and `qemu:///system`. New volumes are qcow2 or raw and never overwrite an existing name or path. Disks can be attached or detached on powered-off guests. Detach leaves the volume in place. Resize refuses any size that does not grow virtual capacity. Delete requires confirmation, warns when the volume contains data, and refuses attached volumes. CD/DVD drives can be added or removed, and ISO images can be attached or ejected. PCI host devices, GPU metadata, and remaining disk identities stay intact.

**Networks** — Virtual networks are managed through `veyron-virt`. Networks are listed for both libvirt URIs with name, UUID, state, mode, bridge, addressing, DHCP, DNS, and connected guests. New networks never overwrite an existing name. Bridged networks use only discovered host bridges. Inactive definitions can be edited. Start and stop operate on libvirt networks. Delete requires confirmation and refuses networks that still have connected guests. VM interfaces are attached, detached, and edited while the guest is powered off, after review; the one live exception is described below. Host bridges, routes, and firewall rules stay unchanged. PCI host devices, GPU metadata, and disk identities stay intact.

**Hardware** — Host USB devices are discovered without changing physical USB configuration. USB 2.0 and 3.0 controllers and host-device assignments can be edited on powered-off guests. Conflicting assignments are refused and devices are never detached from other guests or applications. Emulator-backed TPM 2.0 can be enabled with chipset and firmware validation. Existing TPM storage paths and UEFI NVRAM files are preserved and never recreated or overwritten. CPU topology and model, pinning, NUMA, ballooning, controllers, input, serial and parallel ports, watchdog, RNG, and clock timers are edited surgically. Unsupported hardware is listed on Review. Running guests keep hardware configurations unchanged.

**Removal** — A saved state can be discarded and a VM unregistered, after confirmation. Removal requires a powered-off VM, preserves storage by default, and only deletes explicitly selected storage after ownership/usage checks.

**Virtual NVMe** — These disks are backed by regular virtual disk images. Physical NVMe passthrough is not implemented.

**Live disk attachment** — Veyron supports live attachment of an existing regular-file VirtIO disk only on tested running i440fx guests, updating and verifying both live and persistent XML. Live disk detach is refused because libvirt reported success without the running device actually disappearing in the tested environment. Live USB, CPU, and memory changes remain unavailable.

**Shared folders and agent channels** — Veyron exposes offline VirtIO-FS shared-folder mappings and SPICE guest-agent/clipboard channel configuration. Host paths are validated and included in settings review; the guest still needs the appropriate guest-side driver/service and mounting configuration.

### Live network interface attachment

The only supported live change is adding a VirtIO interface with QEMU user-mode networking to a running, persistent Q35 guest. No host bridge, interface, route, or firewall rule is involved. User-mode networking gives the guest outbound access through QEMU; it is not a network without connectivity.

1. Refuse unless the guest is running, the request is confirmed, and live and saved interface lists already agree.
2. Refuse when no PCIe root port is free. libvirt creates few spare ports, and shared folders and agent channels use them, so many guests need a power-off instead.
3. Save the new definition, then hotplug the device.
4. Check every interface in live XML, saved XML, and QEMU's own device list (`info network`). This uses libvirt's QEMU monitor call, which marks the running domain as tainted in the libvirt log.
5. On any failure, restore the previous definition, request removal of the device, wait, and report what is actually present.

Live removal stays disabled. libvirt accepts the request before the guest releases the device. A running Linux guest did release it in testing; a guest without an operating system never does.

### Saved definitions and console passwords

Definitions that will be saved again are read with `VIR_DOMAIN_XML_SECURE`. Without it libvirt omits SPICE and VNC passwords, and saving the result would remove them. That XML must not be logged or displayed. Clones keep the console password. Exports omit it.

### Export and import

A complete export needs a powered-off VM. Each disk is copied as a standalone image, so data from a backing file is included. Package disk paths are relative, and import resolves them against the package directory. A converted disk gets the matching driver type in the definition. A cancelled or failed copy removes the files and folders it created and defines nothing.

A package never refers to a disk file of the original computer. A data disk that is left out is removed from the exported definition, left-out media leaves an empty drive, and both are listed in `metadata.json` and shown at import. Leaving out the boot disk is refused, as are disks that cannot be copied, such as block devices, network disks, and encrypted images. The definition is checked again before the package is finished. Import refuses a package that names a disk outside of itself when that file is missing. ISO files of a package are copied. The ISO of a plain domain XML stays where it is.

Exporting only the domain definition copies no disks and still refers to the original files.

### Cancelling copies

Clone, export, and import copy disks with a `qemu-img` process that Veyron can stop at any point. A clone into storage that `qemu-img` cannot write directly is copied by libvirt, which can stop only after the current disk. Quitting Veyron cancels running copies and waits for their cleanup.

### Feedback

Every change is recorded in an in-memory operation log (`activity.rs`). Its newest entry is the notification in the main window, and View, Recent operations lists all of them. Both open the complete message, which can be copied. The status bar counts the errors, and the log drops routine results before errors. Confirmation dialogs remember what they asked about and refuse to act when the selection changed in the meantime. Storage, network, and settings windows act on the machine they display.

### File dialogs

Browse buttons use the XDG desktop portal, then `kdialog` or `zenity` when no portal answers.

### Connection locking

Changes to VMs, networks, and storage run one at a time. Reads use their own handle to the connection and do not wait for a change, so the interface stays responsive during a long disk copy.

### Snapshots

Internal snapshots cannot be renamed. libvirt would rename only its own record, while the qcow2 image keeps the original tag, which makes the snapshot impossible to restore. Deleting a snapshot with children deletes the leaves first, because libvirt rejects deleting a tree that contains external snapshots.

### Guest integration

Three states are reported separately: the channel is configured, the agent answers, and the data the agent returned. Veyron only reads from the QEMU guest agent. The agent does not report VirtIO-FS mounts, so a mount can be confirmed only inside the guest.

| Function | Verified in an Alpine Linux guest |
|---|---|
| VirtIO-FS read-write and read-only mounts | Yes |
| Guest agent OS, hostname, and addresses | Yes |
| Live-attached interface with DHCP lease | Yes |
| SPICE text clipboard, both directions | Yes, embedded client with `spice-vdagent` under X11 |
| SPICE display resize | Yes; the guest receives the size as its preferred mode and its desktop must apply it |

The embedded SPICE and VNC client is a `veyron-virt` library component. `console_ui.rs` shows it in one window for each VM, and `console_worker.rs` runs the blocking client on its own thread: it waits for the endpoint, reconnects after a lost connection as long as the VM runs, and gives up when another viewer takes the console again.

Input of the console:

- **Pointer** — Absolute positions are used whenever the server offers them. SPICE only announces this when the guest starts its tablet driver, so the client asks again at that time. Otherwise the pointer is locked and raw movement is sent, never a difference between positions. The guest gets input from the mouse only while it is captured.
- **Shape of the pointer** — Most emulated graphics cards leave the pointer in the picture. Others, such as virtio and QXL, send it separately, over the cursor channel of SPICE or as the cursor encoding of VNC. The window then draws it where the mouse is. Without absolute positions it is drawn where SPICE reports it; VNC does not report a position, so such a guest has no visible pointer.
- **Capture shortcut** — The modifiers that begin the shortcut are withheld until another key, a click, or their release shows that something else was meant. Combinations with AltGr therefore still work.
- **Title bar** — KWin draws it and does not tell the window about clicks on it. Veyron releases the capture when the pointer leaves through the top edge, and when the window is resized or moved while the pointer is outside.
- **Delay** — The worker sleeps until the server or the window has something for it, so input is sent at once. One update of the picture is shown before the next one is read.
- **Keys** — `console_host.rs` reads physical keys from winit and sends scancodes, so the guest applies its own layout. VNC uses the key extension of QEMU if the server has it.
- **Desktop shortcuts** — While the keyboard is captured, Veyron asks the compositor for them with the Wayland protocol keyboard-shortcuts-inhibit. Only the compositor can decide this. Without its agreement the Super key is not sent to the guest. X11 sessions have no such grab in Veyron.

libvirt prints each error before the caller sees it. Veyron therefore does not ask for a current snapshot or a guest agent that the known state already rules out. `report.rs` keeps "not found" quiet for lookups that expect it. All other errors are still printed.

The external viewer remains available for consoles that the client cannot open, such as TLS-only ones. The window does not use clipboard sharing and resizing of the guest yet. Windows and Wayland guests were not tested.

### Start sequence

Emulated or permanent-passthrough VM:

1. Validate `VmConfig`.
2. Confirm the selected libvirt connection can satisfy the configuration.
3. For permanent passthrough, confirm that Veyron saved the assignment, that it is complete, that every function is bound to `vfio-pci`, and that no running VM uses the GPU. Refuse a definition with `managed='yes'`, because libvirt would detach the host driver. **Start with GPU** accepts it, because DynamicGPU has moved the GPU before libvirt starts the VM.
4. Start the domain through libvirt.
5. Open the console window, if the preference allows it. This happens after the start has been reported and cannot change its result.

VM with runtime switching (**Start with GPU**):

1. Take the lock, and refuse if another transfer is open.
2. Check the VM, the GPU, the host displays, and the programs that use the GPU. Check what DynamicGPU selected and allows, and the script or program that will run.
3. Record the present drivers, then let DynamicGPU run its own checks and transfer the GPU.
4. Continue only if DynamicGPU verified the transfer and Veyron sees every function on `vfio-pci` and no lost host display.
5. Start the domain. If that fails, return the GPU and check that too.
6. When the VM stops, return the GPU to the host and delete the record.

If DynamicGPU is missing, step 2 fails and nothing changes. Other VMs remain manageable.

## GPU assignment modes

| Mode | When it is used | Who isolates the GPU | Who attaches it to the VM | Requires DynamicGPU |
|---|---|---|---|---|
| Emulated display | Default | Not applicable | `veyron-virt` presents virtio/VGA/QXL/ramfb | No |
| Permanent passthrough | Administrator or user assigns a host GPU that stays with VFIO/the VM | Host/boot or administrator configuration | `veyron-virt` adds PCI devices to the definition | No |
| Runtime switching | User explicitly enables it for that VM | DynamicGPU, at each start | `veyron-virt` adds PCI devices to the definition | Yes, for that VM only |

### Emulated display

The guest uses a virtual adapter. Console access is SPICE or VNC. This is the default for new VMs.

### Permanent passthrough

The GPU is dedicated to passthrough use. Veyron inventories the device, checks isolation, and adds the PCI functions to the domain. Veyron does not become a second runtime GPU-rebinding service. DynamicGPU is not required for this mode.

**Checks.** Each check reports *Supported*, *Not verified*, *Requires configuration*, or *Unsupported*. These prevent an assignment: no active IOMMU, an IOMMU group with foreign devices (PCI bridges are allowed), a GPU that shows the host display, missing VFIO support, a GPU that another VM has, and a VM that is not powered off or already has host devices. Conflicts are searched on both libvirt connections; the one that is not in use is opened read-only. Reset support is never better than *Not verified*, because only a real guest can prove it.

**Functions.** The display function and the functions that belong to it, such as audio and USB controllers, are assigned together. On Q35 they share one slot of a PCIe root port with `multifunction='on'`. A free port is reused before one is added.

**Saving.** The review shows the exact XML and keeps a fingerprint of the definition. Applying it repeats every check, refuses a definition that changed since the review, saves, and reads the result back. If the stored definition differs from the review, the previous one is restored.

**Host driver.** Veyron writes `managed='no'`, so libvirt never detaches a host driver. An assignment can be saved while the host still uses the GPU, but the VM does not start until an administrator has bound every function to `vfio-pci`. Host devices that Veyron did not assign are shown, never changed.

**Saved and working are different.** A saved assignment is a verified definition. It does not show that the guest driver accepts the GPU, that the GPU has a usable firmware image, or that it survives a guest restart. No physical GPU has been passed to a guest with Veyron so far.

Clones, imports, and VMs made from templates do not inherit the GPU.

### Runtime switching

The host has the GPU while the VM is off, and the guest has it while the VM runs. The definition is the same as for permanent passthrough, with `managed='no'`, and carries the note `dynamic-handoff`. A VM that already contains the GPU works too, and its definition is not changed. DynamicGPU owns the transition; Veyron keeps the start, the stop, and the proof of the result. Failures, recovery, and what has been verified are in [DYNAMICGPU_INTEGRATION.md](DYNAMICGPU_INTEGRATION.md).

Runtime switching is never implied by permanent passthrough, and never enabled globally for every VM.

## Veyron and DynamicGPU boundary

| Concern | Veyron | DynamicGPU |
|---|---|---|
| VM create, configure, storage, start, stop | Owns | Out of scope for Veyron’s product |
| Emulated graphics | Owns | No |
| Permanent GPU passthrough | Owns | No |
| Live host ↔ guest GPU ownership transfer | Requests and checks, only for VMs with runtime switching | Owns |
| Desktop UI for VM management | Owns | Independent |
| Detection, GPU roles, vendor implementations, compatibility | Shows them | Owns |
| Licensing | GPL-3.0-or-later | MIT, separate project |
| Source tree | This repository | Separate repository |

Integration rules:

- Veyron must function fully without DynamicGPU.
- Veyron looks for DynamicGPU at startup by reading files only.
- DynamicGPU is run only by the GPUs window, to show its state, and for VMs with runtime switching.
- `veyron-ipc` is the only crate that speaks DynamicGPU’s interface.
- Unknown scripts, unknown JSON values, and incomplete results are refused.
- DynamicGPU's terminal interface is not used.
- DynamicGPU is not linked into the Veyron binary.

DynamicGPU today: transfer scripts that are physically verified on one computer (Intel + Intel iGPU + NVIDIA), and a program that detects the hardware, selects the GPU roles and a platform, host GPU, and switching implementation for Intel, AMD, and NVIDIA, and switches in its hardware test build. Its Rust switching modules have passed simulated tests only.

## Guest display and console plan

| Path | Use |
|---|---|
| SPICE | Default console for emulated guests |
| VNC | Alternative console |
| Looking Glass | Optional later console for passthrough guests |
| Physical GPU output | Available when a passed-through GPU drives a monitor |
| None | Headless or externally viewed guests |

Console clients are launched from the manager. They are not required for VM lifecycle.

## Configuration defaults

New VMs default to:

- chipset Q35
- firmware UEFI
- host CPU passthrough where appropriate
- virtio storage and networking when the guest OS supports them
- SPICE display
- emulated GPU
- NAT networking

Advanced options remain available: i440fx, BIOS, Secure Boot, additional controllers, bridged/host-only/macvtap networking, USB, TPM, extra PCI devices, and the two GPU assignment modes.

## Runtime model

The manager is a desktop process. There is no Veyron daemon in the current plan. Privileged operations, if later required, will be isolated behind a small helper rather than running the GUI as root.

Ports stay synchronous at the boundary. Blocking libvirt calls run on a worker thread, and results return to the Slint event loop so the window stays responsive.

Idle behavior stays quiet: no continuous GPU polling, and DynamicGPU runs only for the GPUs window. While a VM has a transferred GPU, its power state is read every five seconds.

## Dependency policy

Current runtime dependencies:

- `slint` / `slint-build` in the desktop crate
- `thiserror` in core
- `virt` 0.5.0 in `veyron-virt`, linking the system libvirt library
- `libc`, `rand`, `rsa`, and `sha1` in `veyron-virt`, for the SPICE and VNC clients
- `uuid` in core
- `serde` and `serde_json` for stored and exchanged data
- `zbus` in the desktop crate, for the file dialog of the desktop portal
- `wayland-client` and `wayland-protocols` in the desktop crate, for the desktop shortcuts in a console

No async runtime, HTTP stack, or database is required for the manager core.

## Licensing

Veyron is `GPL-3.0-or-later`. Slint is used under GNU GPLv3. DynamicGPU (MIT) remains outside this source tree. See [LICENSING.md](LICENSING.md).

## Resolved decisions

1. License: GPL-3.0-or-later; Slint under GPLv3.
2. Hypervisor: QEMU/KVM through libvirt.
3. Connections: both `qemu:///session` and `qemu:///system`.
4. Permanent passthrough is independent of DynamicGPU.
5. Runtime switching is opt-in per VM.
6. DynamicGPU stays separate. Veyron runs its scripts or its program and does not repeat their steps. The program runs through its non-interactive interface (`--json --authorize`); Veyron's review is the confirmation, and the JSON answer, not text, decides the result.
7. Default machine: Q35 + UEFI.
8. Consoles: SPICE, VNC, and optional Looking Glass.

## Distribution

Veyron is distributed as an Arch Linux package (`packaging/arch/PKGBUILD`), published on the AUR and optionally as a release `.pkg.tar.zst`. The package installs one binary, a desktop entry, AppStream metadata, and an icon under the application id `io.github.wessobesso.Veyron`, which the binary also sets as its Wayland app id. It installs no service, polkit rule, sudo rule, or setuid file: the GUI always runs as the logged-in user, and the only privileged step, a GPU transfer, goes through `pkexec` with a fixed launcher and a checksum-verified private copy of DynamicGPU. Configuration, state, and data stay in the XDG folders of the user, so upgrades and removal never touch them. A System Check (`veyron-virt::probe` and `veyron::diagnostics`) reports missing dependencies on the first start and names the Arch package or command that fixes each; it changes nothing. See [INSTALL.md](INSTALL.md) and [RELEASING.md](RELEASING.md).

## Unresolved decisions

1. Default libvirt URI on first launch: `qemu:///session` is the safer desktop default; `qemu:///system` is more convenient for passthrough.
2. Copyright holder name for GPL notices and the About box.
3. Whether Looking Glass is launched by Veyron or only documented as an external viewer.
4. Whether a privileged helper will be needed for system libvirt or VFIO checks on the target distributions.

## Remaining work

1. **Live changes** — limited to verified VirtIO disk and user-mode NIC attachment. Live removal, USB, CPU, and memory changes are not available.
2. **Console and guest integration** — connect clipboard sharing and guest resizing to the console window, and test them with Windows and Wayland guests. `veyron-virt` contains guest agent commands that change a guest; they stay unused until they have a reviewed workflow.
3. **General usability** — address concrete gaps in VM workflows and operation feedback; retain unavailable states for unverified functionality.
4. **GPU management** — a guest start with a permanently assigned physical GPU still has to be tested on suitable hardware.
5. **DynamicGPU integration** — Veyron runs the scripts that transferred the physical GPU, and DynamicGPU's program for other hardware. The program's real read-only JSON and its switch refusals were read on real hardware, and Veyron's `pkexec` launcher was run for real against a normal build, which refused as designed. A full round trip with the transfer scripts, started and ended from Veyron, has been verified on the one tested computer. No switch by the program has been verified on real hardware, and no other hardware combination.
