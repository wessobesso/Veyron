# Veyron

Veyron is an open-source Linux desktop virtualization manager. It uses QEMU/KVM through libvirt and presents a Slint GUI. DynamicGPU integration is not implemented and is reserved for the final major phase.

The desktop experience follows familiar VirtualBox manager workflows. The UI is implemented independently and does not copy VirtualBox source, artwork, or branding.

Veyron remains usable without DynamicGPU. DynamicGPU is a separate proprietary project and repository; Veyron does not vendor, copy, or currently require it.

## Current implementation status

Phases 1–13 provide the application/core/libvirt architecture, VM creation and lifecycle, console discovery, offline settings, storage, virtual networks, USB configuration, TPM 2.0, Secure Boot, VM removal/saved-state discard, and virtual NVMe disks. Phase 14 adds narrowly verified live disk and network interface attachment, and Phase 15 adds VirtIO-FS shared folders, guest agent reporting, and a corrected embedded SPICE client.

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
- Operation history, notifications, a system compatibility report, and keyboard help
- Disconnected backend retained as a fallback (`VEYRON_DISCONNECTED=1`)
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- [docs/PRODUCT_DESIGN.md](docs/PRODUCT_DESIGN.md)
- [docs/LICENSING.md](docs/LICENSING.md)

Live disk and NIC removal, live USB changes, and live CPU/memory changes remain unavailable; those changes use the existing offline settings flows where supported. The verified live disk attach path is not evidence that the guest OS mounted or used the device. Physical NVMe passthrough and GPU inventory/ownership changes are not implemented. Looking Glass and DynamicGPU integration remain deferred. Host bridges, routes, and firewall rules are never modified by Veyron.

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

DynamicGPU is optional and is not required to build or run Veyron.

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

## GPU modes

1. **Emulated display** — default; no host GPU assignment.
2. **Permanent passthrough** — host PCI devices stay assigned to VFIO/the VM. This path does not use DynamicGPU.
3. **Dynamic handoff** — optional and explicit per VM. Veyron asks DynamicGPU to move GPU ownership between host and guest. If DynamicGPU is absent, this mode is unavailable; the rest of Veyron continues to work.

## License

Veyron is licensed under the GNU General Public License, version 3 or later (`GPL-3.0-or-later`). See [LICENSE](LICENSE) and [docs/LICENSING.md](docs/LICENSING.md).

Slint is used under GNU GPLv3. DynamicGPU remains outside this repository and under its own proprietary license.
