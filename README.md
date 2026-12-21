# Veyron

Veyron is an open-source Linux desktop virtualization manager. It uses QEMU/KVM through libvirt and presents a Slint GUI. With DynamicGPU it can move a GPU between the host and a VM without a restart.

The desktop experience follows familiar VirtualBox manager workflows. The UI is implemented independently and does not copy VirtualBox source, artwork, or branding.

Veyron remains usable without DynamicGPU. DynamicGPU is a separate project and repository (MIT); Veyron does not vendor, copy, or require it.

## Current implementation status

Veyron is at version 0.1.0 and runs from its source tree. There are no packages yet. It supports:

- VM creation, lifecycle, offline settings, and removal, with storage and virtual networks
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
- A disconnected mode without libvirt (`VEYRON_DISCONNECTED=1`)

Running a guest with a permanently assigned GPU has not been tested. Runtime switching works on real hardware when its scripts are started by hand; starting them from Veyron is tested only with simulated hardware.

Documentation:

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- [docs/PRODUCT_DESIGN.md](docs/PRODUCT_DESIGN.md)
- [docs/DYNAMICGPU_INTEGRATION.md](docs/DYNAMICGPU_INTEGRATION.md)
- [docs/LICENSING.md](docs/LICENSING.md)

Live disk and NIC removal, live USB changes, and live CPU/memory changes remain unavailable; those changes use the existing offline settings flows where supported. The verified live disk attach path is not evidence that the guest OS mounted or used the device. Physical NVMe passthrough is not implemented. Veyron never changes GPU drivers itself. No guest has been started with a physical GPU by Veyron, and no physical GPU has been transferred. Looking Glass remains deferred. Host bridges, routes, and firewall rules are never modified by Veyron.

The manager connects to `qemu:///session` by default. Switch to `qemu:///system` in Preferences to see system libvirt guests.

## Requirements

To build:

- Linux, and Rust 1.95 or newer with Cargo
- A C compiler and `pkg-config`
- Development files of libvirt and fontconfig

To run:

- A Wayland or X11 session
- libvirt with the QEMU driver, reachable as `qemu:///session` or `qemu:///system`
- QEMU with KVM, and `qemu-img`

Only for some features:

| Component | Needed for |
|---|---|
| OVMF (edk2) | UEFI guests, which are the default, and Secure Boot |
| `swtpm` | Virtual TPM |
| `virtiofsd` | Shared folders |
| `remote-viewer` or another SPICE or VNC viewer | Opening a console outside of Veyron |
| An XDG desktop portal, `kdialog`, or `zenity` | Browse buttons |
| DynamicGPU and `pkexec` | [Runtime switching](#runtime-switching-with-dynamicgpu) |

**Help > System compatibility** in Veyron shows which components were found. Veyron does not install anything.

## Build and run

```bash
cargo build --release
./target/release/veyron
```

For development, `cargo run` starts a debug build.

Veyron stores its preferences in `~/.config/veyron` and the disks that it creates for `qemu:///session` in `~/.local/share/veyron`.

## Tests

```bash
VEYRON_SKIP_LIBVIRT=1 cargo test --workspace
```

This needs no hypervisor, starts no VM, and does not read existing ones. Windows are tested in memory, without a display.

**Without `VEYRON_SKIP_LIBVIRT=1` the tests also create, start, and delete small disposable VMs** in `qemu:///session`, and try to create one in `qemu:///system`. Their names begin with `veyron-`. They do not change other VMs.

One more test boots a real OS. It needs an Alpine Linux "virt" ISO and outbound network access:

```bash
VEYRON_TEST_GUEST_ISO=/path/to/alpine-virt.iso \
  cargo test -p veyron-virt -- --ignored --nocapture session_guest_os
```

## Development flags

| Variable | Effect |
|---|---|
| `VEYRON_DISCONNECTED=1` | Start without libvirt |
| `VEYRON_CONFIG_DIR=<folder>` | Use another folder for preferences and templates |
| `VEYRON_UI_PREVIEW=1` | Show example machines |
| `VEYRON_UI_CONNECTION=system` | Select the connection, whatever the preferences say |
| `VEYRON_UI_SELECT=0` | Select a machine by its position |
| `VEYRON_UI_OPEN_CREATE=1`, `VEYRON_UI_OPEN_STORAGE=1`, `VEYRON_UI_OPEN_NETWORK=1` | Open a window at the start |
| `VEYRON_UI_OPEN_SETTINGS=1` | Open the settings of the selected machine |

## Repository structure

```text
Cargo.toml    Workspace, shared dependency versions, and release profile
crates/       The five crates described below
data/icons/   Application icon, not used by the program yet
docs/         Architecture, product design, DynamicGPU integration, licensing
```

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
3. **Runtime switching** — the host keeps the GPU while the VM is off, and DynamicGPU transfers it for each start. It needs a computer with two GPUs, and either DynamicGPU's transfer scripts made for this computer or a hardware test build of its `dynamicgpu` program that allows this hardware.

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

DynamicGPU's transfer scripts have moved the GPU of one computer (Intel processor, Intel integrated GPU, NVIDIA GPU) to a Windows 11 guest and back several times without a restart. Veyron runs the same scripts with `pkexec`, which asks for an administrator password in each direction. For other hardware, Veyron can run DynamicGPU's `dynamicgpu` program, which selects implementations for Intel and AMD processors and Intel, AMD, and NVIDIA GPUs; those have passed simulated tests only, so DynamicGPU runs them as a supervised trial. **No physical GPU has been transferred from within Veyron yet.** See [docs/DYNAMICGPU_INTEGRATION.md](docs/DYNAMICGPU_INTEGRATION.md) for the evidence and the open points.

Veyron looks for DynamicGPU each time it starts; no environment variable is needed. The status bar shows the result. To use the `dynamicgpu` program, first start DynamicGPU once yourself (`sudo ./dynamicgpu` in its folder): its first launch asks which GPU stays with Linux and which moves to the VM. Veyron only reads these roles and refuses to switch until they are confirmed. Click it, or open **Preferences > GPU**, to see the reason, to search again, or to choose another folder, which is then remembered. Use `qemu:///system`.

1. Open **GPUs** and select the GPU. **Runtime switching** shows whether DynamicGPU can transfer it, and why not.
2. Select a powered-off VM and choose **Assign for runtime switching…**. This saves the definition and transfers nothing. Skip this step for a VM that already contains the GPU.
3. Choose **Start with GPU…** in the main window or in **GPUs**, read the checks, and confirm. No other VM may run. Veyron starts the VM only after DynamicGPU verified the transfer and Veyron itself sees the expected drivers. The ordinary **Start** is disabled for such a VM, and Veyron also refuses it internally. All other VMs start with **Start** as usual.
4. Shut the VM down. While Veyron is open, the GPU returns to the host after you enter the password. Otherwise, choose **Return GPU to host…** later.

If a transfer fails, **GPUs** shows what is known. While the state is not verified, Veyron refuses every other use of that GPU. Choose **Return GPU to host…**. If DynamicGPU refuses that too, restart the computer; Veyron forgets the transfer when the host drivers are back. Veyron never restarts the desktop, ends programs, or ends a running transfer.

## License

Veyron is licensed under the GNU General Public License, version 3 or later (`GPL-3.0-or-later`). See [LICENSE](LICENSE) and [docs/LICENSING.md](docs/LICENSING.md).

Slint is used under GNU GPLv3. DynamicGPU remains outside this repository and under its own MIT license.
