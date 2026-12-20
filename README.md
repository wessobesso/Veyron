# Veyron

Veyron is an open-source Linux desktop virtualization manager. It uses QEMU/KVM through libvirt and presents a Slint GUI. With DynamicGPU it can move a GPU between the host and a VM without a restart.

The desktop experience follows familiar VirtualBox manager workflows. The UI is implemented independently and does not copy VirtualBox source, artwork, or branding.

Veyron remains usable without DynamicGPU. DynamicGPU is a separate proprietary project and repository; Veyron does not vendor, copy, or require it.

## Current implementation status

Phases 1–13 provide the application/core/libvirt architecture, VM creation and lifecycle, console discovery, offline settings, storage, virtual networks, USB configuration, TPM 2.0, Secure Boot, VM removal/saved-state discard, and virtual NVMe disks. Phase 14 adds narrowly verified live disk and network interface attachment, and Phase 15 adds VirtIO-FS shared folders, guest agent reporting, and a corrected embedded SPICE client. Phase 16 adds the GPU inventory and permanent GPU assignment; saving an assignment is tested with libvirt, running a guest with a physical GPU is not. Phase 17 runs the transfer scripts of DynamicGPU. These work on real hardware when started by hand; starting them from Veyron is tested only with simulated hardware.

- Discover host USB devices and attach or detach them on powered-off guests
- USB 2.0 and USB 3.0 controllers, with conflicting assignments refused
- Virtual TPM 2.0 through the libvirt emulator backend, preserving existing TPM state
- UEFI Secure Boot with discovered OVMF firmware and preserved NVRAM
- CPU topology and model, pinning, NUMA, ballooning, controllers, input, serial, watchdog, RNG, and timers
- VM removal unregisters by default and preserves storage; storage cleanup is separately confirmed and safety-checked
- Live VirtIO disk attachment is available only for supported running i440fx guests and updates/verifies live and persistent definitions
- Live attachment of a VirtIO interface with QEMU user-mode networking is available for running Q35 guests with a free PCIe hotplug port; it is verified in live XML, saved XML, and QEMU itself
- VirtIO-FS folders and SPICE guest integration channels are configurable while the VM is powered off; read-write and read-only mounts were verified inside a Linux guest
- Details of a running VM include guest OS, hostname, addresses, and filesystems when `qemu-guest-agent` runs in the guest
- Self-contained export packages with optional disk selection and conversion; import of packages, domain XML, and qcow2, raw, or VMDK images
- Full and linked clones, with cancellation that removes partial copies
- Templates with a configurable default disk size and unique names
- GPU window with compatibility checks, and permanent assignment of a whole GPU to a powered-off machine after a review of the exact change
- Operation history, notifications, a system compatibility report, and keyboard help
- Disconnected backend retained as a fallback (`VEYRON_DISCONNECTED=1`)
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- [docs/PRODUCT_DESIGN.md](docs/PRODUCT_DESIGN.md)
- [docs/LICENSING.md](docs/LICENSING.md)

Live disk and NIC removal, live USB changes, and live CPU/memory changes remain unavailable; those changes use the existing offline settings flows where supported. The verified live disk attach path is not evidence that the guest OS mounted or used the device. Physical NVMe passthrough is not implemented. Veyron never changes GPU drivers itself. No guest has been started with a physical GPU by Veyron, and no physical GPU has been transferred. Looking Glass remains deferred. Host bridges, routes, and firewall rules are never modified by Veyron.

The manager connects to `qemu:///session` by default. Switch to `qemu:///system` in Preferences to see system libvirt guests.

Optional environment flags:

```bash
VEYRON_UI_PREVIEW=1 cargo run -p veyron
VEYRON_DISCONNECTED=1 cargo run -p veyron
VEYRON_UI_CONNECTION=system cargo run -p veyron
VEYRON_UI_OPEN_CREATE=1 cargo run -p veyron
VEYRON_UI_SELECT=0 VEYRON_UI_OPEN_SETTINGS=1 cargo run -p veyron
VEYRON_UI_OPEN_STORAGE=1 cargo run -p veyron
VEYRON_UI_OPEN_NETWORK=1 cargo run -p veyron
```

## Requirements

- Linux
- Rust 1.95 or newer
- A graphical session for the desktop UI
- libvirt development files and the system `libvirt` library (`virt` links against them)
- `qemu:///session` and/or `qemu:///system` for VM discovery

Later phases will also need:

- QEMU/KVM
- OVMF for UEFI guests

DynamicGPU is optional and is not required to build or run Veyron. See [Runtime switching](#runtime-switching-with-dynamicgpu).

## Build and run

```bash
cargo build
cargo run -p veyron
```

Tests:

```bash
cargo test --workspace
```

The guest-level test boots a real OS in a disposable `qemu:///session` VM. It needs an Alpine Linux "virt" ISO and outbound network access:

```bash
VEYRON_TEST_GUEST_ISO=/path/to/alpine-virt.iso \
  cargo test -p veyron-virt -- --ignored --nocapture session_guest_os
```

## Workspace

| Crate | Role |
|---|---|
| `veyron` | Desktop binary, Slint UI, and adapter composition |
| `veyron-core` | Domain model, ports, and orchestration |
| `veyron-virt` | Virtualization backend adapters |
| `veyron-gpu` | Host GPU inventory and assignment adapters |
| `veyron-ipc` | Service communication, including the optional DynamicGPU client port |

## Console

The console of a VM opens in its own window after a successful start. **Preferences > Display** turns that off. **Open Console** in the toolbar, the **Machine** menu, the details, or the right-click menu of the list opens it at any time while the VM runs. Veyron shows SPICE and VNC consoles itself, and can hand them to an external viewer. Click the screen to capture keyboard and mouse, and press Right Alt+Enter to release them, or to capture them again; the shortcut can be changed in the same place. A click anywhere else releases them too, also in another window or on the title bar. While the mouse is captured, only the pointer of the VM is shown over its screen. On Wayland the desktop then passes its own shortcuts, such as the Super key, to the VM. The line above the screen shows whether it agreed. Closing a console, or Veyron, does not stop a VM, unless you set up automatic shutdown.

## GPU modes

1. **Emulated display** — default; no host GPU assignment.
2. **Permanent passthrough** — a host GPU belongs to one VM and is bound to `vfio-pci`. This path does not use DynamicGPU.
3. **Runtime switching** — the host keeps the GPU while the VM is off, and DynamicGPU transfers it for each start. It needs a DynamicGPU whose scripts are made for this computer.

### Assign a GPU permanently

1. Open **GPUs** in the main window and select a GPU. Each check is marked *Supported*, *Not verified*, *Requires configuration*, or *Unsupported*, with the reason. The GPU that shows your desktop cannot be assigned.
2. Select a powered-off virtual machine and choose **Review assignment**. The review shows the XML that will be added and the steps that an administrator has to do on the host.
3. Confirm and save. Veyron reads the definition back and restores the previous one if libvirt stored something else.

Requirements:

- An active IOMMU (VT-d or AMD-Vi), and an IOMMU group that contains only the GPU and its own functions.
- All functions of the GPU, such as its audio device, are assigned together.
- `vfio-pci` must own every function before the machine can start. Veyron never changes a host driver, the boot configuration, or kernel parameters.
- Use `qemu:///system`. A user session normally may not use VFIO devices.

**Saved is not the same as working.** A saved assignment means that libvirt stored the definition. Whether the guest driver accepts the GPU, and whether the GPU can be reset between starts, depends on the hardware and is not tested by Veyron.

### Runtime switching with DynamicGPU

DynamicGPU has moved the GPU of its target laptop to Windows 11 and back several times without a restart. Veyron runs the same scripts with `pkexec`, which asks for an administrator password in each direction. **No physical GPU has been transferred from within Veyron yet.** See [docs/DYNAMICGPU_INTEGRATION.md](docs/DYNAMICGPU_INTEGRATION.md) for the evidence and the open points.

Veyron looks for DynamicGPU each time it starts; no environment variable is needed, and nothing of DynamicGPU has to run. The status bar shows the result. Click it, or open **Preferences > GPU**, to see the reason, to search again, or to choose another folder, which is then remembered. Use `qemu:///system`.

1. Open **GPUs** and select the GPU. **Runtime switching** shows whether DynamicGPU can transfer it, and why not.
2. Select a powered-off VM and choose **Assign for runtime switching…**. This saves the definition and transfers nothing. Skip this step for a VM that already contains the GPU, such as `dynamicgpu-win11`.
3. Choose **Start with GPU…** in the main window or in **GPUs**, read the checks, and confirm. No other VM may run. Veyron starts the VM only after DynamicGPU verified the transfer and Veyron itself sees the expected drivers. The ordinary **Start** is disabled for such a VM, and Veyron also refuses it internally. All other VMs start with **Start** as usual.
4. Shut the VM down. While Veyron is open, the GPU returns to the host after you enter the password. Otherwise, choose **Return GPU to host…** later.

If a transfer fails, **GPUs** shows what is known. While the state is not verified, Veyron refuses every other use of that GPU. Choose **Return GPU to host…**. If DynamicGPU refuses that too, restart the computer; Veyron forgets the transfer when the host drivers are back. Veyron never restarts the desktop, ends programs, or ends a running transfer.

## License

Veyron is licensed under the GNU General Public License, version 3 or later (`GPL-3.0-or-later`). See [LICENSE](LICENSE) and [docs/LICENSING.md](docs/LICENSING.md).

Slint is used under GNU GPLv3. DynamicGPU remains outside this repository and under its own proprietary license.
