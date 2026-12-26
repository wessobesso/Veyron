# Veyron product design

Veyron is a fully featured, open-source Linux desktop virtualization manager. The desktop experience follows the familiar VirtualBox layout, navigation, VM workflows, and configuration depth. The UI is implemented independently. Veyron does not copy VirtualBox source code, artwork, branding, or proprietary components.

DynamicGPU remains a separate project (MIT). Veyron's package contains its program, so the integration works after installation; Veyron still works as a VM manager without it.

## Product goals

- Create, configure, start, pause, stop, and remove virtual machines from one desktop window.
- Provide configuration depth comparable to a mature desktop hypervisor.
- Remain usable without DynamicGPU.
- Offer permanent GPU passthrough as a Veyron feature.
- Offer dynamic GPU handoff only when a VM is explicitly configured for it and DynamicGPU can transfer the GPU.
- Keep the UI lightweight and responsive.

## Primary window

The main window is a classic manager layout:

```text
┌──────────────────────────────────────────────────────────────────────────┐
│ Menu: File    Machine    View    Help                                    │
│ Toolbar: New   Settings   Start   Pause   Stop   Discard                 │
├────────────────────┬─────────────────────────────────────────────────────┤
│ Registered VMs     │ Selected VM                                         │
│                    │                                                     │
│  Windows 11        │  Name, state, preview/placeholder                   │
│  Fedora            │  Details categories                                 │
│  Debian            │                                                     │
│                    │                                                     │
└────────────────────┴─────────────────────────────────────────────────────┘
│ Status: connection URI · selected VM state · optional DynamicGPU state   │
└──────────────────────────────────────────────────────────────────────────┘
```

### Left sidebar

The sidebar lists registered virtual machines for the active libvirt connection.

Each entry shows:

- VM name
- power state
- a simple state indicator

Selecting an entry updates the details panel. The list stays usable with many VMs: it scrolls, supports keyboard selection, and does not poll aggressively.

A connection selector in preferences or the status area switches between `qemu:///session` and `qemu:///system`.

### Main details panel

The right-hand panel shows the selected VM:

- name and description
- current state
- summary of OS type, firmware, CPU, memory, storage, network, display, and GPU mode
- category list or tabs for the same areas used in Settings

If no VM is selected, the panel shows an empty-state prompt to create or import a machine.

### Actions

Toolbar and Machine menu actions follow familiar desktop hypervisor workflows:

| Action | Behavior |
|---|---|
| New | Opens the creation and installation wizard |
| Settings | Opens configuration for the selected VM; disabled while a conflicting operation is in progress |
| Start | Powers on a shut-off or saved VM |
| Pause / Resume | Freezes or continues a running VM |
| Stop | ACPI shutdown request, with force-off as a confirmed fallback |
| Discard saved state | Drops a saved runtime state |
| Clone | Creates a full or linked copy of a powered-off VM, can be cancelled; linked copies need qcow2 disks |
| Export / Import | Writes or reads a self-contained package; a definition or a disk image can be imported too. One review, one confirmation, then every step. An interrupted one continues |
| Remove | Unregisters a VM, with a separate choice to delete storage |
| Open Console | Opens the console window of a running or paused VM, or returns to the one that is open |

Actions that are invalid for the current state stay visible and disabled, matching the expected desktop manager pattern.

## First start and System Check

The first start opens the System Check beside the main window; later starts open it only while a required component is missing. It lists, in this order, what needs attention, what is optional and missing, notes, and what is fine. Each missing item names the Arch package or the command that fixes it. It never installs, joins groups, starts services, or confirms GPU roles. It covers the operating system, QEMU, KVM and access to it, CPU virtualization, the libvirt library, sockets, connection, group, firmware, TPM, shared folders, viewers, `pkexec`, the GPUs and which one drives the desktop, the IOMMU, DynamicGPU, and whether its GPU roles are confirmed. It is also printed by `veyron --system-check`.

A start that fails before a window can appear is shown as a desktop notification and written to `~/.local/state/veyron/veyron.log`, because a program started from the menu has no terminal.

## VM creation and installation wizard

The wizard is guided and short by default, with an expert path for full control.

1. **Name and operating system** — name, OS family/type, optional description.
2. **Memory** — RAM size with a host-aware recommendation.
3. **Virtual disk** — create a new disk, use an existing disk, or skip disk creation.
4. **Installation media** — optional ISO for first boot.
5. **Summary** — firmware, chipset, CPU, network, and display defaults.

Defaults for a new VM:

- Q35 chipset
- UEFI firmware
- virtio disk, network, and emulated display where the guest OS supports them
- SPICE display channel
- NAT networking
- USB 3 controller
- emulated GPU, with no host GPU assignment

The wizard writes a complete VM definition. Advanced settings remain available afterwards in Settings.

## VM configuration categories

Settings uses a category list on the left and a form on the right. Categories are designed to reach VirtualBox-comparable depth without copying VirtualBox screens.

| Category | Contents |
|---|---|
| General | Name, OS type, description, snapshot folder later, advanced identity |
| System | Motherboard/chipset, firmware, boot order, CPU count and topology, acceleration, memory, pointing device |
| Display | Emulated adapter, VRAM, 3D acceleration, console channel (SPICE, VNC, none), optional Looking Glass later, GPU assignment mode |
| Storage | Controllers, disks, optical drives, ISO attach/detach |
| Audio | Sound card and host backend; only SPICE displays carry sound by default |
| Network | Adapter count, attachment mode, model, MAC, cable connected |
| Serial ports | Optional later |
| USB | Controller generation and device filters later |
| Shared folders | Offline VirtIO-FS host directory mappings, read-only/read-write access, guest mount tags; guest-side mounting remains the user's responsibility |
| User interface | Mini-toolbar and console window options later |
| Passthrough | Permanent GPU assignment, in the separate GPUs window |
| Runtime switching | In the GPUs window, if DynamicGPU can transfer the GPU |

GPU assignment has its own window, because it depends on the GPU, the virtual machine, and all other machines at once:

1. The list shows each GPU with its address, driver, IOMMU group, display use, assignment, and status.
2. The details explain every check, the PCI functions, and the machines that have the GPU.
3. The user selects a machine and opens the review, which shows the exact change and the missing host preparation.
4. After confirmation the definition is saved and read back. The result says "saved", never "working".

The creation wizard does not ask for PCI addresses. It can open the GPUs window for the new machine.

## Global preferences

Application preferences are separate from VM settings:

| Category | Contents |
|---|---|
| General | Default libvirt connection |
| Display | Color theme, compact toolbar, larger inventory text, opening the console after a start, the key that captures the keyboard |
| Network | Awareness of host networks; no hidden network daemon in Veyron itself |
| GPU | Pointer to the GPUs window; DynamicGPU availability |
| Language | Later |
| About | Version, license notice, third-party credits |

Preferences never start a VM and never run DynamicGPU; they show whether it was found and where Veyron looks for it.

## Console experience

Veyron plans three console families:

- **SPICE** — default for emulated guests.
- **VNC** — alternative remote/local console.
- **Looking Glass** — optional later path for GPU-passthrough guests.

A passed-through GPU may also drive a physical display. The details panel and Start action make the active console path obvious before power-on.

Console windows stay separate from the manager window so the manager remains responsive. Each VM has at most one.

- The console opens after a successful start, unless that is turned off in Preferences, Display. **Open Console** is in the toolbar, the Machine menu, the details, and the menu of the list, and works either way.
- The window waits up to 30 seconds for the console, shows its state, and can disconnect and connect again. A failure there is never reported as a failed start.
- A click on the screen or Right Alt+Enter captures keyboard and mouse, and Right Alt+Enter releases them. The guest never sees this shortcut. Another window, a lost connection, or closing releases them too, and then no key or button stays pressed in the guest. By default the mouse stays in the picture of the guest until then and cannot reach the bars of the window (locked capture). With automatic release, a list in the window, a click on anything but the screen also releases them; only leaving the window with the mouse changes nothing, except through the top edge, where the title bar is. A console that opened by itself never captures without being asked.
- A line above the screen always says who has keyboard and mouse. It names the desktop shortcuts if the desktop keeps them.
- There is one pointer. While the mouse is captured, that of the host is hidden over the screen of the guest, and returns at once on release or outside of the screen. It stays visible if the guest has a pointer that Veyron cannot show. A guest without an absolute pointing device gets the movement of a locked, hidden pointer instead.
- A full screen shows only the guest. The bars return at the top edge once the mouse is free, and always without a connection.
- Closing the window ends only the connection.

## GPU and DynamicGPU in the UI

The UI treats DynamicGPU as an optional capability:

- If DynamicGPU is absent, the manager still lists VMs, creates VMs, and can configure permanent passthrough.
- The GPUs window shows whether runtime switching is available, why not, who owns the GPU according to DynamicGPU, and whether a transfer is open. It also shows what DynamicGPU detected and selected: the processor, the host and primary GPU, whether their roles are confirmed, the platform, host GPU, and switching implementations, and DynamicGPU's status with its reasons. Role confirmation and setup stay in DynamicGPU's own menu, which asks for the roles on its first launch; Veyron reads the confirmed roles, never changes them, and tells the user to start DynamicGPU when they are missing.
- The row with **Assign for runtime switching**, **Start with GPU**, and **Return GPU to host** appears if DynamicGPU can transfer, the selected VM needs a transfer, or a GPU is still away.
- The main window offers **Start with GPU…** for a VM that needs a transfer and disables its ordinary **Start**. It opens the review; nothing moves before the confirmation.
- The main **Start** refuses such a VM and names the GPUs window. A transfer always needs its own confirmation.
- The user sees each step while it runs. A result is called successful only after Veyron checked the drivers. Nothing claims that the guest can use the GPU.
- Permanent passthrough never routes through DynamicGPU controls.

If the state of a GPU is not verified, the window keeps saying so until the GPU has been returned. See [DYNAMICGPU_INTEGRATION.md](DYNAMICGPU_INTEGRATION.md).

## Responsiveness and resource use

- One desktop process for the manager.
- No always-on Veyron daemon in the initial product.
- Inventory refresh on window focus, explicit refresh, and after user actions. Idle polling stays minimal.
- Long libvirt calls run off the UI thread once operations exist.
- The window remains usable while a VM is starting or stopping.
- Details for unselected VMs are not kept live beyond list state.

## Independent implementation

Veyron may follow widely known desktop hypervisor interaction patterns: sidebar, details pane, settings categories, and a creation wizard. It uses original layout code, original wording, original icons, and Slint widgets. VirtualBox names, logos, and visual assets are out of scope.

## Current UI status

The settings cover USB, TPM, Secure Boot, advanced hardware, safe VM removal, virtual NVMe, limited live disk and network interface attachment, and offline VirtIO-FS shared-folder settings. Shared-folder paths and tags appear in the settings review before saving; the host must have `virtiofsd`, and the guest must support and mount VirtIO-FS. Settings changes other than the verified live disk and NIC attachment paths are offline. Live NIC attachment is offered in the Network window for running guests, after confirmation. Live disk and NIC removal, live USB changes, and live CPU/memory changes remain unavailable. The GPUs window offers permanent assignment and runtime switching.
