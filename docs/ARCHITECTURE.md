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
- Runtime switching is done by DynamicGPU, which Veyron runs as a separate program. The package installs its release as `/usr/bin/dynamicgpu`; its older transfer scripts are used only from a DynamicGPU checkout. DynamicGPU detects the hardware, selects the GPU roles and the vendor implementations, and checks compatibility; Veyron shows the result and keeps the VM lifecycle.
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

The code is in `veyron-virt`: `package.rs` writes and reads packages, `import.rs` plans and runs an import, `host_fit.rs` adapts a definition to this computer, and `transfer.rs` copies, hashes, and converts files.

**Export** needs a powered-off VM. It writes to `<name>-export.partial`, together with a journal of finished files. Each disk becomes a standalone image, so data from a backing file is included. A disk that needs no conversion is copied sparsely, or shares its blocks with the original where the file system can. Disks that the user cannot read are fetched through libvirt. Every image is checked with `qemu-img check`, and size and SHA-256 are written to `manifest.json`. The folder is renamed as the last step, so a folder without `.partial` is always complete.

A package never refers to a disk file of the original computer. A data disk that is left out is removed from the definition, left-out media leaves an empty drive, and both are listed in the manifest. Leaving out the boot disk is refused, as are block devices, network disks, and encrypted images. UEFI variables are included; TPM contents and passwords are not. Exporting only the definition copies no disks.

**Import** has two halves. `inspect_import` reads everything, changes nothing, and returns the plan, including conflicts, problems, and disks that an earlier attempt finished. `import_vm` runs the same plan again and then carries it out:

1. Create the destination, directly or as a libvirt pool folder, and a journal (`.veyron-import.json`) in it.
2. Copy or convert each disk to a `.part` file, check it, rename it, and note it in the journal. A finished disk is reused if the source and the file are unchanged.
3. Write the UEFI variables.
4. Define the machine on a fresh connection, read it back, and compare it. Dry-run its conversion to a QEMU command.
5. Delete the journal and report success. If step 4 fails, the definition is removed and the disks stay for the next attempt.

A name, UUID, or MAC address that is in use is replaced. The replacement is derived from the package and this computer, so that a resumed import gets the same one.

**Connections.** libvirt may stop its daemon when it is idle, which leaves a connection that looks open. Veyron therefore asks the daemon a small question before it uses a cached connection, and connects again if there is no answer.

### Cancelling copies

Copies, checks, and `qemu-img` processes can be stopped at any point. A clone into storage that `qemu-img` cannot write directly is copied by libvirt, which can stop only after the current disk. A cancelled clone removes its files; a cancelled export or import keeps its finished disks for the next attempt, until they are discarded. Quitting Veyron cancels running copies and waits for them.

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

Size of the console: the window reports the pixels that it has for the picture, in pixels of the display and not in logical units. `console_worker.rs` waits until the size has not changed for a moment, sends the last one, and repeats it for every new connection. For SPICE it is a message to the guest agent, which needs the `com.redhat.spice.0` channel; QEMU passes it on to a VirtIO GPU as its preferred mode. For VNC it is sent only to servers that offer it. A guest that follows is drawn pixel by pixel; any other picture is scaled into the window.

Input of the console:

- **Pointer** — Absolute positions are used whenever the server offers them. SPICE only announces this when the guest starts its tablet driver, so the client asks again at that time. Otherwise the pointer is locked and raw movement is sent, never a difference between positions. The guest gets input from the mouse only while it is captured.
- **Shape of the pointer** — Most emulated graphics cards leave the pointer in the picture. Others, such as virtio and QXL, send it separately, over the cursor channel of SPICE or as the cursor encoding of VNC. The window then draws it where the mouse is. Without absolute positions it is drawn where SPICE reports it; VNC does not report a position, so such a guest has no visible pointer.
- **Capture shortcut** — The modifiers that begin the shortcut are withheld until another key, a click, or their release shows that something else was meant. Combinations with AltGr therefore still work.
- **Title bar** — KWin draws it and does not tell the window about clicks on it. With automatic release Veyron releases the capture when the pointer leaves through the top edge, and when the window is resized or moved while the pointer is outside.
- **Capture mode** — `ConsoleCapture`, one for each machine, in `console-capture.json` beside the preferences; only machines that differ from the default are in it. A locked capture confines the pointer to the picture of the guest with the Wayland protocol pointer-constraints, and nothing outside of the screen of the guest ends it except the loss of the keyboard. There is no global hook. The compositor applies the confinement only to the active window. winit can only confine to the whole surface, which includes the bars of the window, so `WaylandConfinement` in `console_host.rs` uses the protocol itself, with a region that follows the picture. A region has an effect only once the pointer is inside. A pointer that is elsewhere, for example over the bars when the shortcut captures, is put there with the position hint of a short lock, and the window does not see its events until then. KWin also drops a movement that would end outside of the region instead of shortening it; the same way brings a fast pointer to the edge. On X11 the pointer is confined to the window and put back into the picture (not tested). If the desktop has no such protocol, the line above the screen says so.
- **Full screen** — The screen of the guest fills the window and the bars lie over it, so showing them does not resize the guest. They appear when the free pointer touches the top edge.
- **Delay** — The worker sleeps until the server or the window has something for it, so input is sent at once. One update of the picture is shown before the next one is read.
- **Keys** — `console_host.rs` reads physical keys from winit and sends scancodes, so the guest applies its own layout. VNC uses the key extension of QEMU if the server has it.
- **Desktop shortcuts** — While the keyboard is captured, Veyron asks the compositor for them with the Wayland protocol keyboard-shortcuts-inhibit. Only the compositor can decide this. Without its agreement the Super key is not sent to the guest. X11 sessions have no such grab in Veyron. KWin handles Ctrl+Alt+F1 to F12 before it looks at this request.
- **Function keys** — F1 to F12 are ordinary keys here. A laptop may send others for the same keys (Fn layer), such as brightness, for which PC keyboards have no scancode. `symbol_key_name` knows them, and the window explains them while it is captured.

libvirt prints each error before the caller sees it. Veyron therefore does not ask for a current snapshot or a guest agent that the known state already rules out. `report.rs` keeps "not found" quiet for lookups that expect it. All other errors are still printed.

The external viewer remains available for consoles that the client cannot open, such as TLS-only ones. The window does not use clipboard sharing yet. Resizing was tested with Windows 11 and a VirtIO GPU, and not with Wayland guests.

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

**Checks.** Each check reports *Supported*, *Not verified*, *Requires configuration*, or *Unsupported*. These prevent an assignment: no active IOMMU, an IOMMU group with foreign devices (PCI bridges are allowed), a GPU that shows the host display, missing VFIO support, a GPU that another VM has, and a VM that is not powered off or already has host devices, the same GPU included. Conflicts are searched on both libvirt connections; the one that is not in use is opened read-only. Reset support is never better than *Not verified*, because only a real guest can prove it.

**Functions.** The display function and the functions that belong to it, such as audio and USB controllers, are assigned together. On Q35 they share one slot of a PCIe root port with `multifunction='on'`. A free port is reused before one is added.

**Saving.** The review shows the exact XML and keeps a fingerprint of the definition. Applying it repeats every check, refuses a definition that changed since the review, saves, and reads the result back. If the stored definition differs from the review, the previous one is restored.

**Host driver.** Veyron writes `managed='no'`, so libvirt never detaches a host driver. An assignment can be saved while the host still uses the GPU, but the VM does not start until an administrator has bound every function to `vfio-pci`. Host devices that Veyron did not assign are shown, never changed.

**Saved and working are different.** A saved assignment is a verified definition. It does not show that the guest driver accepts the GPU, that the GPU has a usable firmware image, or that it survives a guest restart. No physical GPU has been passed to a guest with Veyron so far.

Clones and VMs made from templates do not inherit the GPU. An import assigns an equal GPU of this computer again if every check passes (`veyron-core::gpu::restore`); see [DYNAMICGPU_INTEGRATION.md](DYNAMICGPU_INTEGRATION.md#exported-and-imported-machines).

### Runtime switching

The host has the GPU while the VM is off, and the guest has it while the VM runs. The definition is the same as for permanent passthrough, with `managed='no'`, and carries the note `dynamic-handoff`. A VM that already contains exactly this GPU works too, also with the note `permanent-passthrough`, and its definition is not changed: `passthrough::starts_with_transfer` decides from the devices, the present drivers, and what DynamicGPU can move. DynamicGPU owns the transition; Veyron keeps the start, the stop, and the proof of the result. Failures, recovery, and what has been verified are in [DYNAMICGPU_INTEGRATION.md](DYNAMICGPU_INTEGRATION.md).

A permanently assigned GPU that is bound to `vfio-pci` starts without DynamicGPU. Runtime switching always needs the reviewed **Start with GPU**, and is never enabled globally for every VM.

## Files of system machines

QEMU of `qemu:///system` runs as an account of its own (`libvirt-qemu` on Arch Linux). libvirt's DAC driver gives it the disks and ISOs of a machine while the machine runs, but never the folders above them, so a file in a home folder with the usual mode `0700` cannot be opened. `veyron-virt::file_access` closes that gap and changes no path:

- **Account.** Its number and groups come from libvirt: the label of the machine, or the base label in the capabilities. Names are never guessed.
- **Check.** Every folder on the way, through symbolic links too, and each file are judged by the kernel's rules for modes and access lists. Files are the disks, backing files, ISOs, firmware, kernels, ROMs, and files in extra QEMU options.
- **Grant.** What stops the account gets one POSIX access list entry for it: `--x` on a folder (pass, not list), `r--` on an ISO or a file of a QEMU option. A mask that has to widen gives other entries nothing, because they are first reduced to what they really allowed. Modes for others, owners, and libvirt's settings are never changed.
- **Who.** Objects of the user are changed by Veyron itself. Folders of root under `/run/media`, `/media`, `/mnt`, and `/srv` need an administrator: `pkexec` runs a fixed launcher, which opens each object once, compares device, inode, owner, and access list with the reviewed ones, writes only the access list, and undoes its part if anything fails. Everything else is refused with a reason: objects of other users, file systems without access lists, and private FUSE mounts.
- **When.** Before a definition with a new ISO or disk is saved, and before every start. **Start with GPU** shows it in the review and does it before the transfer; if it fails, the GPU does not move.
- **Withdrawal.** Each grant is recorded in `$XDG_STATE_HOME/veyron/file-access/grants.json` before it is made. When an ISO or disk is replaced or detached, or a machine is removed, Veyron reads the definitions of all system machines and withdraws what none of them needs. If a definition cannot be read, or an object is not the user's at that moment, the entry stays recorded for the next time.

`qemu:///session` runs QEMU as the user, so none of this applies.

## Firmware and Secure Boot

**Discovery** (`veyron-virt/src/firmware.rs`). Firmware is found through the descriptions that distributions install for QEMU and libvirt (`firmware.json` of QEMU, in `~/.config/qemu/firmware`, `/etc/qemu/firmware`, and `/usr/share/qemu/firmware`, with the same rules for order and overriding). Used are x86-64 builds in raw format with a separate variable template, whose files exist. Well-known file names are the fallback. For an existing machine only builds with a template of the same size as its variables qualify.

**Secure Boot is more than `secure='yes'`.** That attribute only protects the variables from the guest, together with SMM. Signatures are checked once a platform key is in the variables. Arch's `edk2-ovmf` has a build with Secure Boot, but one variable template without keys, and libvirt reports `enrolledKeys` as `no`. A machine with `secure='yes'` and this template is in setup mode. Veyron therefore shows the state from the variables (`varstore.rs`), and adds the keys itself: Microsoft's PK, KEK, and db certificates, unchanged from its `secureboot_objects` repository, in `assets/secure-boot`.

**Existing variables are never written.** The file belongs to the account that QEMU runs as, with mode 0600, so in `qemu:///system` only libvirt can read it. Veyron reads and creates variable files through libvirt's storage API, which needs no password and no change of the folder:

1. Read the present variables. libvirt only reads files that a storage pool lists, and a pool lists what was there when it was last read. The variables of a machine appear at its first start without the pool noticing, so Veyron refreshes the pool of the folder and looks again. A second pool for the same folder is not possible (*Storage source conflict*); a temporary one is used only for a folder without a pool.
2. Add the keys to the copy in memory, and check that every other variable is still there.
3. Create a new file with an unused name beside the old one, for the account that libvirt names for QEMU (the DAC label), with mode 0600. Read it back and compare.
4. Save the definition with the new path, and check what libvirt stored. If it differs, the previous definition is restored.
5. If anything fails, the new file is deleted again. Until step 4 the machine is unchanged.

A new machine with Secure Boot gets its file the same way, from the template of the firmware with keys added. That template is kept in `$XDG_DATA_HOME/veyron/firmware` for libvirt to create the file again if it gets lost. Switching Secure Boot without enrolling only changes the loader. The path of the variables stays, and the check before saving refuses a definition where it does not.

A definition whose firmware changes loses libvirt's own description of it (`firmware='efi'` and its features), which would contradict the new files. Variables that are not a plain file are refused.

## Connectivity of guests

`veyron-virt::network_health` checks the NAT and isolated networks of `qemu:///system` whenever they are listed. It only reads files that every user can read: the process of dnsmasq, the sockets on port 67, IP forwarding, the leases, and the configuration of UFW.

- With its nftables backend, the default, libvirt keeps its rules in a table of its own. Accepting a packet there does not overrule a drop in another table, so a firewall that drops by default stops DHCP, DNS, and forwarding. With the iptables backend libvirt puts its rules first, and with firewalld it uses a zone.
- The rules of UFW are read from `user.rules`, in their order, and compared with what guests need. A rule that forbids it is reported and never overruled. Files that cannot be read are not judged.
- The repair adds up to three rules, limited to the bridge and the subnet from the definition of the network. The launcher runs through `pkexec`, takes only the bridge, subnet, gateway, and the kinds of rules, and takes its rules back if one of them fails. It changes no policy, and never switches UFW on or off.

## Windows installation media

`veyron_core::windows_media` decides whether Windows Setup can see the disk of a new machine. Windows has drivers for SATA and NVMe, but not for a VirtIO block device (`viostor`) or VirtIO SCSI (`vioscsi`).

- A small ISO 9660 reader looks only at the header and the directories. Microsoft's discs are recognized by their publisher or label. A driver disc must contain the `inf`, `sys`, and `cat` file of the needed driver for the version of Windows, and be as long as its header says.
- **VirtIO with a driver disc** is the faster choice, but the driver has to be loaded once in Setup. **SATA** needs nothing, but QEMU imitates a real controller. *Automatic* takes VirtIO if a usable disc is attached, and SATA otherwise, and the window says which and why.
- `VmCreateRequest::validate` refuses a Windows installation to a disk without a driver, unless `accept_missing_drivers` is set. So no caller can create one unnoticed.
- The driver disc is a second SATA drive with the alias `ua-veyron-drivers`, always behind the installation media, because the firmware starts only from the first drive. `startupPolicy='optional'` lets the machine start if the file is gone.
- Both discs get access for QEMU's account in one step, as described in *Files of system machines*.
- Nothing is downloaded. The window can open the download page in the browser.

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
| Distribution | Arch package `veyron` | Part of the `veyron` package (`/usr/bin/dynamicgpu`), built from a pinned release; also its own `dynamicgpu` package, as an alternative |

Integration rules:

- Veyron must function fully without DynamicGPU.
- Veyron looks for DynamicGPU at startup by reading files only.
- DynamicGPU is run only to show its state (GPUs window, System Check), for VMs with runtime switching, and to start a program with **Run on GPU**.
- `veyron-ipc` is the only crate that speaks DynamicGPU’s interface.
- Unknown scripts, unknown JSON values, and incomplete results are refused.
- DynamicGPU's terminal interface is not used.
- DynamicGPU is not linked into the Veyron binary.

DynamicGPU today: a program that detects the hardware, selects the GPU roles and a platform, host GPU, and switching implementation, and moves NVIDIA GPUs. Its AMD and Intel switching modules are experimental, and Veyron does not use them. According to DynamicGPU's own records, version 0.1.0 has completed 16 round trips between Linux and the VM side on one laptop (Intel Arrow Lake with its integrated GPU, NVIDIA RTX 5060 Laptop GPU), 14 of them for a Windows 11 machine, which ran in 13.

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
- virtio storage and networking when the guest OS supports them; for Windows without a driver disc, SATA and an e1000 adapter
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
6. DynamicGPU stays a separate program, shipped in Veyron's package but built from its own repository. Veyron runs its scripts or its program and does not repeat their steps. The program runs through its non-interactive interface (`--json --authorize`); Veyron's review is the confirmation, and the JSON answer, not text, decides the result.
7. Default machine: Q35 + UEFI.
8. Consoles: SPICE, VNC, and optional Looking Glass.

## Distribution

Veyron is distributed as an Arch Linux package (`packaging/arch/PKGBUILD`), published on the AUR and optionally as a release `.pkg.tar.zst`. The package installs one binary, a desktop entry, AppStream metadata, and an icon under the application id `io.github.wessobesso.Veyron`, which the binary also sets as its Wayland app id. It installs no service, polkit rule, sudo rule, or setuid file: the GUI always runs as the logged-in user, and only two steps are privileged, both through `pkexec` with a fixed launcher: a GPU transfer, with a checksum-verified private copy of DynamicGPU, and access of QEMU to the folder of a removable drive that belongs to root (see [Files of system machines](#files-of-system-machines)). Configuration, state, and data stay in the XDG folders of the user, so upgrades and removal never touch them. A System Check (`veyron-virt::probe` and `veyron::diagnostics`) reports missing dependencies on the first start and names the Arch package or command that fixes each; it changes nothing. See [INSTALL.md](INSTALL.md) and [RELEASING.md](RELEASING.md).

## Unresolved decisions

1. Default libvirt URI on first launch: `qemu:///session` is the safer desktop default; `qemu:///system` is more convenient for passthrough.
2. Copyright holder name for GPL notices and the About box.
3. Whether Looking Glass is launched by Veyron or only documented as an external viewer.
4. Whether a privileged helper will be needed for VFIO checks on the target distributions.

## Remaining work

1. **Live changes** — limited to verified VirtIO disk and user-mode NIC attachment. Live removal, USB, CPU, and memory changes are not available.
2. **Console and guest integration** — connect clipboard sharing to the console window, and test it and resizing with Wayland guests. `veyron-virt` contains guest agent commands that change a guest; they stay unused until they have a reviewed workflow.
3. **General usability** — address concrete gaps in VM workflows and operation feedback; retain unavailable states for unverified functionality.
4. **GPU management** — a guest start with a permanently assigned physical GPU still has to be tested on suitable hardware.
5. **DynamicGPU integration** — Veyron switches with DynamicGPU's program (0.1.0 or newer). Round trips with a Windows 11 guest were verified on one computer; other hardware, and recovery from a failed switch, still have to be tried on real hardware.
