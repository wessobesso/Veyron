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
  <img alt="Version 0.1.3" src="https://img.shields.io/badge/version-0.1.3-informational">
</p>

---

Veyron is a graphical application for creating and running virtual machines on Linux. It uses **libvirt** to manage **QEMU/KVM** machines and presents them in a familiar manager window, in the style of VirtualBox but implemented independently.

Its particular focus is computers with two GPUs. Veyron can give a GPU to a virtual machine permanently, or, together with **[DynamicGPU](https://github.com/wessobesso/Dynamic_GPU)**, which comes with the Veyron package, move a GPU between Linux and a running virtual machine without restarting the computer, and let programs such as games and benchmarks use that GPU while Linux has it. Every GPU change is reviewed before it happens, and counted as done only after its result has been verified.

Veyron is a desktop application: it starts from the application menu and needs no terminal in normal use.

## Contents

- [Features](#features)
- [Screenshots](#screenshots)
- [Requirements](#requirements)
- [Installation](#installation)
- [Building from source](#building-from-source)
- [Getting started](#getting-started)
- [GPU management](#gpu-management)
- [Export and import](#export-and-import)
- [Project status](#project-status)
- [Documentation](#documentation)
- [License](#license)

## Features

**Virtual machines**

- Create, start, pause, shut down, and remove machines on `qemu:///session` or `qemu:///system`
- Configure powered-off machines in detail: CPU topology and pinning, memory, UEFI or BIOS firmware with Secure Boot, virtual TPM 2.0, disks and controllers, USB devices, networks, shared folders (VirtIO-FS), and SPICE guest integration
- Manage storage pools, disks, and virtual networks, and find out why a guest gets no network
- Snapshots, full and linked clones, and templates
- **Export and import of complete machines**: disks, firmware variables, and configuration in one checked folder. An interrupted copy continues where it stopped, and nothing counts as done before it was verified (see [Export and import](#export-and-import))
- **Guest sleep and hibernation** can be turned off per machine, and are off for new ones. A sleeping guest is shown as **Asleep**, and **Resume** wakes it
- Removing a machine keeps its disks unless you separately confirm their deletion

**Windows guests**

- A **Windows 11** preset that chooses what its Setup requires: UEFI, Secure Boot with Microsoft's keys, TPM 2.0, and enough processors, memory, and disk space
- Finds the VirtIO driver disc (`virtio-win.iso`), checks that it has the right driver, and attaches it. Without the disc, new machines use a SATA disk and an emulated Intel network adapter, which need no extra driver
- Secure Boot state read from the machine's own UEFI variables, and Microsoft's keys added to existing machines without changing the original file

**Console**

- SPICE and VNC consoles in Veyron's own windows, or in an external viewer
- **Automatic resolution**: the guest's desktop follows the size of the window, in the real pixels of your display, if the guest supports it. Windows needs [a few drivers](docs/USER_GUIDE.md#screen-size-of-windows) for this
- **Locked capture** (the default) keeps keyboard and mouse in the machine, with the mouse confined to its picture, until you press **Right Alt+Enter**. **Automatic release** also lets go when the mouse leaves through the top edge or you click outside the picture. Each machine keeps its own choice
- **Fullscreen** shows only the picture. With the mouse released, the controls appear at the top edge of the screen

**GPUs**

- A GPUs window that shows every GPU with its driver, IOMMU group, the screens it drives, and the machines that use it, plus each check that allows or blocks passthrough, with the reason
- **Permanent passthrough** of a whole GPU, with all its functions, to a powered-off machine, after a review of the exact change
- **Runtime GPU switching** of an NVIDIA GPU through the included DynamicGPU (see [GPU management](#gpu-management))
- **Programs use the GPU by themselves**, if you switch it on: what you open from the menu, the task bar or a new terminal window uses the NVIDIA GPU while Linux has it, and the host GPU while a machine has it. The desktop always stays on the host GPU (see [Programs on the GPU](docs/USER_GUIDE.md#programs-on-the-gpu))
- **Run on GPU**: start one program on DynamicGPU's NVIDIA primary GPU with `dynamicgpu run`, without changing how others start. Programs started that way, and whatever they start, are listed and keep the GPU from moving to a virtual machine until they exit
- DynamicGPU's hardware detection shown in Veyron: the processor vendor, which GPU stays with Linux and which can move, whether those roles are confirmed, and the implementation DynamicGPU selected for the platform, the host GPU, and the switching
- Vendor-aware safety checks for Intel, AMD, and NVIDIA GPUs, such as refusing a switch while a program has the GPU's device files open (`/dev/dri`, `/dev/nvidia*`, `/dev/kfd`), and refusing an Intel GPU definition that would let libvirt take the GPU back by itself

**Safety and recovery**

- Every switch is reviewed first, and authorized once with your password through polkit (`pkexec`). The authorization covers only the reviewed GPU and the exact, checksum-verified DynamicGPU program
- A switch counts as done only when DynamicGPU's own verification, its saved record, and Veyron's look at the drivers agree. Success is never assumed from a finished command
- A failed, interrupted, or unconfirmed switch is reported as such. The GPU is then blocked for other uses until it has been returned to Linux; a running transfer is never interrupted

**System Check**

- Opens on the first start, and whenever something required is missing
- Checks QEMU, KVM, CPU virtualization, libvirt, firmware, TPM, shared folders, viewers, group membership, `pkexec`, GPUs, the IOMMU, DynamicGPU, whether its GPU roles are confirmed, and whether programs can be started on the primary GPU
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
      <em>The GPUs window: each GPU's role, driver, and IOMMU group, and every check for passthrough. Taken with 0.1.0; 0.1.2 adds a <strong>Run on this GPU</strong> row.</em>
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
  <em>A Windows 11 guest with a passed-through NVIDIA GPU in Veyron's console window. Taken with 0.1.0; 0.1.2 adds <strong>Fullscreen</strong> and the <strong>Mouse and keyboard</strong> list.</em>
</p>

Select a screenshot to see it at full size.

## Requirements

**Operating system**

Arch Linux, or an Arch-based distribution that uses Arch's packages, on x86_64 with a Wayland or X11 desktop. Veyron has been tested on Arch Linux and CachyOS with KDE Plasma on Wayland. Other distributions are not supported in this release.

**Installed with the package**

`libvirt`, `qemu-system-x86`, `qemu-img`, `edk2-ovmf`, the libraries of the window toolkit, and **DynamicGPU 0.2.0**, built from its release and installed as `/usr/bin/dynamicgpu`. DynamicGPU is an independent MIT-licensed project that detects the GPUs, keeps the GPU roles, checks the computer, moves an NVIDIA GPU between Linux and a virtual machine, and starts programs on it.

**Optional**

| Package | Needed for |
|---|---|
| `swtpm` | Virtual TPM 2.0 (Windows 11) |
| `virtiofsd` | Shared folders |
| `dnsmasq` | libvirt's default NAT network |
| `virt-viewer` | External console viewer |
| `xdg-desktop-portal`, `kdialog`, or `zenity` | File dialogs |
| `polkit` | Authorizing runtime GPU switching, and access to ISO files on removable drives |
| `nvidia-utils` | An NVIDIA primary GPU, and **Run on GPU** |
| `sudo`, `kwin`, `plasma-workspace`, `qt6-tools`, `wayland-utils`, `pipewire`, `wireplumber` | DynamicGPU's desktop, sound, and session checks during a switch. Its guided setup offers to install whatever is missing |
| `konsole` | Opening DynamicGPU from the application menu |
| `zstd`, `xz` | Importing exports packed as `.tar.zst` or `.tar.xz` |
| `hwdata` | GPU model names in DynamicGPU |

**For GPU passthrough**

- Two GPUs: one keeps the Linux desktop, the other goes to the virtual machine
- An active IOMMU (VT-d or AMD-Vi), and a GPU in its own IOMMU group
- The `qemu:///system` connection

**For runtime GPU switching and Run on GPU**, additionally:

- An NVIDIA GPU that moves. DynamicGPU recognizes AMD and Intel GPUs, but moving them is not supported
- DynamicGPU set up once: open **DynamicGPU** in the application menu, or run `dynamicgpu`. Veyron reads the GPU roles that you confirm there; it never sets them

## Installation

### From the GitHub release

Packages are on the [releases page](https://github.com/wessobesso/Veyron/releases). If it does not have the version you want, [build it from source](#build-the-package-yourself). Packages of 0.1.2 contain DynamicGPU 0.1.0, which does not let programs use the GPU by themselves.

Download `veyron-<version>-x86_64.pkg.tar.zst` and pass the file to pacman, which also installs the dependencies:

```bash
sudo pacman -U ./veyron-0.1.3-1-x86_64.pkg.tar.zst
```

Packages from 0.1.2 on contain DynamicGPU. Such a package replaces a separately installed `dynamicgpu` package, because both install `/usr/bin/dynamicgpu`. pacman asks before it removes the separate one; answer `y`. DynamicGPU's GPU roles and records in `/var/lib/dynamicgpu` are kept.

### Build the package yourself

```bash
sudo pacman -S --needed base-devel git rust desktop-file-utils appstream
git clone https://github.com/wessobesso/Veyron.git
cd Veyron
packaging/arch/build-local.sh
sudo pacman -U target/arch/veyron-0.1.3-1-x86_64.pkg.tar.zst
```

`build-local.sh` builds the package from your checkout with the project's PKGBUILD, downloads the pinned DynamicGPU release and checks its checksum, and runs the tests of both; no virtual machine is created or started. If your Rust comes from `rustup` rather than pacman, run `packaging/arch/build-local.sh target/arch --nodeps`.

### AUR

A `veyron` AUR package is prepared ([`packaging/arch`](packaging/arch)) but **not published yet**.

### What the package installs

`/usr/bin/veyron`, `/usr/bin/dynamicgpu`, a menu entry for each, Veyron's icon and AppStream metadata, the documentation of both in `/usr/share/doc/veyron` and `/usr/share/doc/dynamicgpu`, DynamicGPU's license in `/usr/share/licenses/veyron/DynamicGPU-LICENSE`, and a pacman hook that stops the removal of the package while a GPU is not with Linux. No services, sudo rules, or setuid files. To remove it:

```bash
sudo pacman -R veyron
```

Your machines, disks, settings, and DynamicGPU's GPU roles are kept.

See [docs/INSTALL.md](docs/INSTALL.md) for dependencies, first-time setup, DynamicGPU, upgrading, and removing your data.

## Building from source

To run Veyron from a checkout without installing it, you need Rust 1.95 or newer:

```bash
sudo pacman -S --needed base-devel git rust libvirt fontconfig
git clone https://github.com/wessobesso/Veyron.git
cd Veyron
cargo build --release
./target/release/veyron
```

Running machines also needs the packages under [Requirements](#requirements). DynamicGPU is not part of this build; install it from [its repository](https://github.com/wessobesso/Dynamic_GPU) for the GPU features that use it.

Run the tests without touching any virtual machine:

```bash
VEYRON_SKIP_LIBVIRT=1 cargo test --workspace
```

Without that variable, the tests create and delete small machines of their own. See [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md).

## Getting started

1. **Start Veyron** from your application menu.
2. **Read the System Check.** It opens on the first start and lists anything that is missing, with the command that fixes it.
3. **Fix what is required.** Usually that means starting libvirt (`sudo systemctl enable --now libvirtd.socket`) and joining the `libvirt` group (`sudo usermod -aG libvirt $USER`, then sign in again). Veyron does not do this for you.
4. **On a computer with two GPUs:** open **DynamicGPU** from the application menu once. Its guided setup confirms which GPU stays with Linux. Veyron shows the roles, and refuses to switch or start programs on the GPU until they are confirmed.
5. **Choose the connection** in Preferences: `qemu:///session` (the default) for machines that run as you, or `qemu:///system`, which GPU passthrough needs.
6. **Create a machine** with **New**, or bring one in with **File > Import virtual machine…**.
7. **Give it a GPU** where supported: open **Machine > GPUs…**, select the GPU, and follow the review.

The [user guide](docs/USER_GUIDE.md) covers each step in detail.

## GPU management

Veyron offers two ways to use a physical GPU in a virtual machine.

| | Permanent passthrough | Runtime switching |
|---|---|---|
| The GPU is used by | One machine, always | Linux, until the machine starts, and again afterwards |
| Needs DynamicGPU | No | Yes, included |
| Hardware | Any GPU that passes the checks | An NVIDIA GPU beside another GPU that keeps the desktop, if DynamicGPU allows it |
| Host preparation | You bind the GPU to `vfio-pci` | Done by DynamicGPU for each switch |

**Permanent passthrough** saves the GPU in a powered-off machine's definition after a review. Veyron never changes host drivers, boot settings, or kernel parameters.

**Runtime switching** moves the GPU when you choose **Start with GPU…**, and returns it when the machine stops. DynamicGPU does the work as root after you authorize it. The machine starts only after DynamicGPU has verified the move and Veyron has checked the drivers itself. DynamicGPU's own setup can also add a check to libvirt, so that a machine whose GPU has not moved cannot start from any program.

DynamicGPU decides what is allowed. A computer it has not verified yet can switch, and the review then advises saving your work first. AMD and Intel GPUs are refused. DynamicGPU's older transfer scripts, made for one laptop, are used only if a DynamicGPU folder has them and no program can switch. A GPU always returns to Linux with the same method that moved it.

**Programs on the GPU.** While Linux has the primary GPU, **Run on GPU** in the GPUs window starts one program on it with `dynamicgpu run`, as you, without a password. The desktop stays on the host GPU, and so do other programs, unless you let them [use the GPU by themselves](docs/USER_GUIDE.md#programs-on-the-gpu) with `sudo dynamicgpu setup install`. Such programs have to be closed before the GPU can move to a machine. The window shows why a start is refused, for example while a virtual machine has the GPU. Only NVIDIA primary GPUs are supported.

## Export and import

**Machine > Export** writes a folder with the disks, the UEFI variables, and the configuration of a powered-off machine, and checks every disk before it calls the export complete. Until then the folder is named `….partial`. **File > Import virtual machine…** reads such a folder, a packed one (`.tar.gz`, `.tar.zst`, `.tar.xz`), a libvirt definition, or a disk image. It checks everything first and shows one plan, with everything that has to be adapted to this computer; one click then does all of it. After an interruption, both continue with what is left.

Not portable, and always said in the plan: the contents of a TPM, passwords, and a passed-through GPU. If the new computer has the same GPU model, and it can be used safely, Veyron assigns it again; otherwise it says what to do. See the [user guide](docs/USER_GUIDE.md#export-and-import).

## Project status

Version 0.1.3 includes DynamicGPU 0.2.0, with which programs can use an NVIDIA GPU by themselves while Linux has it. Version 0.1.2 rebuilt export and import, extended the console and the support for Windows guests, and brought DynamicGPU into the package. Older versions are also on the [releases page](https://github.com/wessobesso/Veyron/releases).

- **Veyron is young and has been used on one computer**: a laptop with an Intel Arrow Lake processor, its integrated GPU, and an NVIDIA RTX 5060 Laptop GPU. What was checked for each version, and what was not, is in the [changelog](CHANGELOG.md).
- **Runtime GPU switching** works on that laptop: Veyron 0.1.2 has started 13 moves of the NVIDIA GPU for a Windows 11 guest, and 12 returns, with the `dynamicgpu` program. All completed, and the guest ran after 12 of the moves. No other hardware has been tried. Recovery from failed switches has passed simulated tests only.
- **Automatic use of the GPU by programs** (new in 0.1.3, off by default) was tested on the same laptop with OpenGL, EGL and Vulkan programs and Firefox, but only with temporary copies of the settings: not yet with the installed ones, nor together with a real switch. No GPU has been moved with DynamicGPU 0.2.0 yet.
- **Mouse confinement** was tested with simulated input on KDE Plasma's Wayland compositor (KWin). X11 and other desktops have not been tried.
- **Windows 11** runs as a guest, also with the GPU. A complete run of Windows Setup through the new preset, and a Windows guest with a GPU left alone for hours with guest sleep turned off, have not been tested.
- **Export and import** have been tested with real libvirt and disposable machines on `qemu:///session`, including interruption at each stage. Restoring a GPU assignment has passed simulated tests only.
- **Run on GPU** was verified on the same laptop with an earlier DynamicGPU: Vulkan and OpenGL programs ran on the NVIDIA GPU. A transfer refused because such a program still runs has passed simulated tests only.
- Starting a guest with a permanently assigned GPU has not been tested.
- Most settings are changed while a machine is powered off. Disks and user-mode network interfaces can be attached to some running machines.

Details: [docs/DYNAMICGPU_INTEGRATION.md](docs/DYNAMICGPU_INTEGRATION.md) and the [changelog](CHANGELOG.md).

## Documentation

| For | Document |
|---|---|
| Installing, dependencies, DynamicGPU setup, removal | [Installation guide](docs/INSTALL.md) |
| Using Veyron: machines, console, Windows 11, GPU passthrough and switching | [User guide](docs/USER_GUIDE.md) |
| Solving problems | [Troubleshooting](docs/USER_GUIDE.md#troubleshooting) |
| Changes in each version | [Changelog](CHANGELOG.md) |
| How Veyron is built | [Architecture](docs/ARCHITECTURE.md), [Product design](docs/PRODUCT_DESIGN.md) |
| How Veyron works with DynamicGPU | [DynamicGPU integration](docs/DYNAMICGPU_INTEGRATION.md) |
| Building from source and running tests | [Development](docs/DEVELOPMENT.md) |
| Producing a release | [Releasing](docs/RELEASING.md) |
| Licenses of Veyron and its components | [Licensing](docs/LICENSING.md) |

## License

Veyron is free software, licensed under the **GNU General Public License, version 3 or later** (`GPL-3.0-or-later`). See [LICENSE](LICENSE) and [docs/LICENSING.md](docs/LICENSING.md).

Its user interface uses [Slint](https://slint.dev) under the GNU GPLv3, so the built application as a whole is distributed under the GPLv3. The package also contains DynamicGPU, an independent project under the MIT license, built from its own repository; its license is installed as `/usr/share/licenses/veyron/DynamicGPU-LICENSE`.

## Links

- Repository: <https://github.com/wessobesso/Veyron>
- Issues: <https://github.com/wessobesso/Veyron/issues>
- DynamicGPU: <https://github.com/wessobesso/Dynamic_GPU>
