<p align="center">
  <img src="data/icons/hicolor/scalable/apps/io.github.wessobesso.Veyron.svg" alt="Veyron icon" width="112">
</p>

<h1 align="center">Veyron</h1>

<p align="center">
  A desktop virtual machine manager for Linux, built on QEMU/KVM and libvirt,<br>
  with GPU passthrough and runtime GPU switching.
</p>

<p align="center">
  <a href="LICENSE"><img alt="License: GPL-3.0-or-later" src="https://img.shields.io/badge/license-GPL--3.0--or--later-blue"></a>
  <img alt="Platform: Arch Linux" src="https://img.shields.io/badge/platform-Arch%20Linux-1793d1">
  <img alt="Version 0.1.1" src="https://img.shields.io/badge/version-0.1.1-informational">
</p>

---

Veyron is a graphical application for creating and running virtual machines on Linux. It uses **libvirt** to manage **QEMU/KVM** machines and presents them in a familiar manager window, in the style of VirtualBox but implemented independently.

Its particular focus is computers with two GPUs. Veyron can give a GPU to a virtual machine permanently, or, together with the separate **[DynamicGPU](https://github.com/wessobesso/Dynamic_GPU)** project, move a GPU between Linux and a running virtual machine without restarting the computer, and start single programs, such as games and benchmarks, on that GPU while Linux has it. Every GPU change is reviewed before it happens, and counted as done only after its result has been verified.

Veyron is a desktop application: it starts from the application menu and needs no terminal in normal use.

## Contents

- [Features](#features)
- [Screenshots](#screenshots)
- [Requirements](#requirements)
- [Installation](#installation)
- [Getting started](#getting-started)
- [GPU management](#gpu-management)
- [Project status](#project-status)
- [Documentation](#documentation)
- [License](#license)

## Features

**Virtual machines**

- Create, start, pause, shut down, and remove machines on `qemu:///session` or `qemu:///system`
- Configure powered-off machines in detail: CPU topology and pinning, memory, UEFI or BIOS firmware with Secure Boot, virtual TPM 2.0, disks and controllers, USB devices, networks, shared folders (VirtIO-FS), and SPICE guest integration
- Manage storage pools, disks, and virtual networks
- Snapshots, full and linked clones, templates, and export and import of self-contained machine packages
- SPICE and VNC consoles in Veyron's own windows, or in an external viewer
- Removing a machine keeps its disks unless you separately confirm their deletion

**GPUs**

- A GPUs window that shows every GPU with its driver, IOMMU group, the screens it drives, and the machines that use it, plus each check that allows or blocks passthrough, with the reason
- **Permanent passthrough** of a whole GPU, with all its functions, to a powered-off machine, after a review of the exact change
- **Runtime GPU switching** through DynamicGPU, using either its transfer scripts or its `dynamicgpu` program (see [GPU management](#gpu-management))
- **Run on GPU**: start one program on DynamicGPU's NVIDIA primary GPU with `dynamicgpu run`, while the desktop and everything else stay on the host GPU. Programs started that way, and whatever they start, are listed and keep the GPU from moving to a virtual machine until they exit
- DynamicGPU's hardware detection shown in Veyron: the processor vendor, which GPU stays with Linux and which can move, whether those roles are confirmed, and the implementation DynamicGPU selected for the platform, the host GPU, and the switching
- Vendor-aware safety checks for Intel, AMD, and NVIDIA GPUs, such as refusing a switch while a program has the GPU's device files open (`/dev/dri`, `/dev/nvidia*`, `/dev/kfd`), and refusing an Intel GPU definition that would let libvirt take the GPU back by itself

**Safety and recovery**

- Every switch is reviewed first, and authorized once with your password through polkit (`pkexec`). The authorization covers only the reviewed GPU and the exact, checksum-verified DynamicGPU program
- A switch counts as done only when DynamicGPU's own verification, its saved record, and Veyron's look at the drivers agree. Success is never assumed from a finished command
- A failed, interrupted, or unconfirmed switch is reported as such. The GPU is then blocked for other uses until it has been returned to Linux; a running transfer is never interrupted

**System Check**

- Opens on the first start, and whenever something required is missing
- Checks QEMU, KVM, CPU virtualization, libvirt, firmware, TPM, shared folders, viewers, group membership, `pkexec`, GPUs, the IOMMU, DynamicGPU, and whether its GPU roles are confirmed
- Names the Arch package or command that fixes each missing item. Veyron never installs packages or changes system settings itself
- Also available in a terminal as `veyron --system-check`

## Screenshots

<p align="center">
  <a href="docs/screenshots/system-check.webp"><img src="docs/screenshots/system-check.webp" alt="The Veyron main window with the System Check open on the first start" width="100%"></a>
  <br>
  <em>The main window, with the System Check that opens on the first start.</em>
</p>

<table>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/screenshots/gpu-management.png"><img src="docs/screenshots/gpu-management.png" alt="The GPUs window listing an Intel and an NVIDIA GPU with their passthrough checks" width="100%"></a>
      <br>
      <em>The GPUs window: each GPU's role, driver, and IOMMU group, and every check for passthrough.</em>
    </td>
    <td width="50%" valign="top">
      <a href="docs/screenshots/gpu-transfer-review.png"><img src="docs/screenshots/gpu-transfer-review.png" alt="The review shown before a GPU is transferred to a virtual machine" width="100%"></a>
      <br>
      <em>The review before a runtime GPU transfer, with what is supported and what is not yet verified.</em>
    </td>
  </tr>
</table>

<p align="center">
  <a href="docs/screenshots/console-windows-guest.png"><img src="docs/screenshots/console-windows-guest.png" alt="A Veyron console window showing a Windows 11 guest" width="80%"></a>
  <br>
  <em>A Windows 11 guest in Veyron's console window.</em>
</p>

Select a screenshot to see it at full size.

## Requirements

**Operating system**

Arch Linux, or an Arch-based distribution that uses Arch's packages, on x86_64 with a Wayland or X11 desktop. Veyron has been tested on Arch Linux with KDE Plasma. Other distributions are not supported in this release.

**Installed with the package**

`libvirt`, `qemu-system-x86`, `qemu-img`, `edk2-ovmf`, and the libraries of the window toolkit.

**Optional**

| Package | Needed for |
|---|---|
| `swtpm` | Virtual TPM 2.0 (Windows 11) |
| `virtiofsd` | Shared folders |
| `dnsmasq` | libvirt's default NAT network |
| `virt-viewer` | External console viewer |
| `xdg-desktop-portal`, `kdialog`, or `zenity` | File dialogs |
| `polkit` | Authorizing runtime GPU switching |
| DynamicGPU | Runtime GPU switching (installed separately) |

**For GPU passthrough**

- Two GPUs: one keeps the Linux desktop, the other goes to the virtual machine
- An active IOMMU (VT-d or AMD-Vi), and a GPU in its own IOMMU group
- The `qemu:///system` connection

**For runtime GPU switching**, additionally:

- DynamicGPU, installed separately. It is not bundled with Veyron
- GPU roles confirmed once in DynamicGPU's own menu (`sudo ./dynamicgpu` in its folder, or `sudo dynamicgpu menu` when installed as a package). Veyron reads these roles; it never sets them

## Installation

### Build and install the package (available now)

Veyron is installed as a regular Arch package. Until the first release is published, build that package from this repository:

```bash
sudo pacman -S --needed base-devel git rust desktop-file-utils appstream
git clone https://github.com/wessobesso/Veyron.git
cd Veyron
packaging/arch/build-local.sh
sudo pacman -U target/arch/veyron-0.1.1-1-x86_64.pkg.tar.zst
```

`build-local.sh` builds the package from your checkout with the project's PKGBUILD and runs its tests; no virtual machine is created or started. If your Rust comes from `rustup` rather than pacman, run `packaging/arch/build-local.sh target/arch --nodeps`.

The package installs the `veyron` program, its menu entry, icon, AppStream metadata, and documentation, and nothing else: no services, sudo rules, or setuid files. To remove it:

```bash
sudo pacman -R veyron
```

Your machines, disks, and settings are kept.

### Planned distribution channels

These are prepared but **not yet published**:

- **AUR**: a `veyron` package built from the release source, using the PKGBUILD in [`packaging/arch`](packaging/arch)
- **GitHub releases**: a prebuilt `veyron-<version>-1-x86_64.pkg.tar.zst` for `pacman -U`

See [docs/INSTALL.md](docs/INSTALL.md) for dependencies, first-time setup, DynamicGPU, upgrading, and removing your data.

## Getting started

1. **Start Veyron** from your application menu.
2. **Read the System Check.** It opens on the first start and lists anything that is missing, with the command that fixes it.
3. **Fix what is required.** Usually that means starting libvirt (`sudo systemctl enable --now libvirtd.socket`) and joining the `libvirt` group (`sudo usermod -aG libvirt $USER`, then sign in again). Veyron does not do this for you.
4. **For runtime GPU switching:** install DynamicGPU and confirm its GPU roles in DynamicGPU's own menu. Veyron shows the roles and refuses to switch until they are confirmed.
5. **Choose the connection** in Preferences: `qemu:///session` (the default) for machines that run as you, or `qemu:///system`, which GPU passthrough needs.
6. **Create a machine** with **New**, or bring one in with **File > Import virtual machine…**.
7. **Give it a GPU** where supported: open **Machine > GPUs…**, select the GPU, and follow the review.

The [user guide](docs/USER_GUIDE.md) covers each step in detail.

## GPU management

Veyron offers three ways to use a physical GPU in a virtual machine.

| | Permanent passthrough | Runtime switching: transfer scripts | Runtime switching: `dynamicgpu` program |
|---|---|---|---|
| The GPU is used by | One machine, always | Linux, until the machine starts | Linux, until the machine starts |
| Needs DynamicGPU | No | Yes | Yes |
| Hardware | Any GPU that passes the checks | Only the computer and GPU the scripts were written for | The combinations DynamicGPU's selection allows |
| Host preparation | You bind the GPU to `vfio-pci` | Done by DynamicGPU for each switch | Done by DynamicGPU for each switch |

**Permanent passthrough** saves the GPU in a powered-off machine's definition after a review. Veyron never changes host drivers, boot settings, or kernel parameters.

**Runtime switching** moves the GPU when you choose **Start with GPU…**, and returns it when the machine stops. DynamicGPU does the work as root after you authorize it:

- **Transfer scripts.** DynamicGPU's original scripts are made for one specific computer and GPU (an Intel processor with an Intel integrated GPU and an NVIDIA GPU). Veyron uses them for exactly the GPU they name.
- **The `dynamicgpu` program.** For other hardware, DynamicGPU detects the processor and GPUs, decides which GPU stays with Linux, and selects a vendor-specific implementation for Intel and AMD processors and Intel, AMD, and NVIDIA GPUs. Veyron runs it through its non-interactive JSON interface. Only DynamicGPU's hardware test build can move a GPU, and DynamicGPU allows a switch only for hardware it supports. Some machines are refused, such as computers with two NVIDIA GPUs.

A GPU always returns to Linux with the same method that moved it.

**Programs on the GPU.** While Linux has the primary GPU, **Run on GPU** in the GPUs window starts a program on it through DynamicGPU's `dynamicgpu run`, as you, without a password. DynamicGPU gives only that program NVIDIA's PRIME render offload settings for Vulkan, OpenGL, and EGL on Wayland; KDE Plasma, KWin, and every other program stay on the host GPU, and no session setting changes. Before the start, the GPUs window shows whether Linux owns the whole GPU, whether the NVIDIA driver and its device files are there, and why a start is refused, for example while a virtual machine has the GPU. Only NVIDIA primary GPUs are supported; AMD and Intel are refused until DynamicGPU has verified them.

## Project status

Version 0.1.1 adds programs on the primary GPU. Version 0.1.0 was the first release.

- The package has been built, installed with pacman, started from the KDE application menu, and removed again on Arch Linux.
- **Runtime GPU switching with the transfer scripts has been verified on real hardware.** On one laptop (Intel Arrow Lake processor and integrated GPU, NVIDIA RTX 5060 Laptop GPU), the installed package moved the NVIDIA GPU into a Windows 11 guest with **Start with GPU…**, where it appeared in Device Manager, and returned it to Linux with **Return GPU to host…**. Both directions were authorized through polkit and passed DynamicGPU's verification, without a restart, while the Linux desktop kept running on the Intel GPU.
- That verifies the transfer-script path on that computer only. **Switching with the `dynamicgpu` program has not been verified physically**: it has passed simulated tests, and on real hardware only its read-only answers and its refusals have been checked. No other combination of Intel, AMD, and NVIDIA hardware has been verified.
- **Run on GPU** has been verified on the same laptop through Veyron's own launch code with the real DynamicGPU: Vulkan and OpenGL programs ran on the NVIDIA GPU, and Veyron found a started program and its child there. A transfer refused because such a program still runs has passed simulated tests only.
- Starting a guest with a permanently assigned GPU has not been tested.
- Most settings are changed while a machine is powered off. Disks and user-mode network interfaces can be attached to some running machines.

Details: [docs/DYNAMICGPU_INTEGRATION.md](docs/DYNAMICGPU_INTEGRATION.md) and the [changelog](CHANGELOG.md).

## Documentation

| For | Document |
|---|---|
| Installing, dependencies, DynamicGPU setup, removal | [Installation guide](docs/INSTALL.md) |
| Using Veyron, GPU passthrough and switching, troubleshooting | [User guide](docs/USER_GUIDE.md) |
| Changes in each version | [Changelog](CHANGELOG.md) |
| How Veyron is built | [Architecture](docs/ARCHITECTURE.md), [Product design](docs/PRODUCT_DESIGN.md) |
| How Veyron works with DynamicGPU | [DynamicGPU integration](docs/DYNAMICGPU_INTEGRATION.md) |
| Building from source and running tests | [Development](docs/DEVELOPMENT.md) |
| Producing a release | [Releasing](docs/RELEASING.md) |
| Licenses of Veyron and its components | [Licensing](docs/LICENSING.md) |

## License

Veyron is free software, licensed under the **GNU General Public License, version 3 or later** (`GPL-3.0-or-later`). See [LICENSE](LICENSE) and [docs/LICENSING.md](docs/LICENSING.md).

Its user interface uses [Slint](https://slint.dev) under the GNU GPLv3. DynamicGPU is a separate project under the MIT license; it is not part of Veyron.

## Links

- Repository: <https://github.com/wessobesso/Veyron>
- Issues: <https://github.com/wessobesso/Veyron/issues>
- DynamicGPU: <https://github.com/wessobesso/Dynamic_GPU>
