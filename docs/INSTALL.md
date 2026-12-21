# Installing Veyron

Veyron 0.1 supports **Arch Linux and Arch-based distributions** that use Arch's packages. It has been tested on Arch Linux; other Arch-based systems are expected to work but have not been tested, and other distributions are not supported.

## Install

All methods install the same package. Until the first release is published, build it from the source repository.

### Build the package from source (available now)

Install the build tools, then build and install the package:

```bash
sudo pacman -S --needed base-devel git rust desktop-file-utils appstream
git clone https://github.com/wessobesso/Veyron.git
cd Veyron
packaging/arch/build-local.sh
sudo pacman -U target/arch/veyron-0.1.1-1-x86_64.pkg.tar.zst
```

`build-local.sh` builds the package from your checkout with the project's PKGBUILD, and runs its tests, which start no virtual machines. The package ends up in `target/arch`, or in the folder given as the first argument. Further arguments go to `makepkg`: if your Rust comes from `rustup` rather than pacman, use `packaging/arch/build-local.sh target/arch --nodeps`.

### From the AUR (after the first release)

The `veyron` AUR package is not published yet. Once it is, install it with an AUR helper:

```bash
yay -S veyron
```

Or by hand:

```bash
git clone https://aur.archlinux.org/veyron.git
cd veyron
makepkg -si
```

`makepkg` builds Veyron from its release source, runs its tests (which start no virtual machines), and installs the package with pacman.

### From a release package (after the first release)

No release has been published yet. Once one is, download `veyron-<version>-1-x86_64.pkg.tar.zst` from the project's releases page and install it:

```bash
sudo pacman -U veyron-0.1.1-1-x86_64.pkg.tar.zst
```

pacman installs the dependencies listed below.

### What is installed

| File | Purpose |
|---|---|
| `/usr/bin/veyron` | The application |
| `/usr/share/applications/io.github.wessobesso.Veyron.desktop` | The entry in the application menu |
| `/usr/share/icons/hicolor/scalable/apps/io.github.wessobesso.Veyron.svg` | The icon |
| `/usr/share/metainfo/io.github.wessobesso.Veyron.metainfo.xml` | The description for software centers |
| `/usr/share/doc/veyron/` | This documentation |

Nothing else: no services, no polkit rules, no sudo rules, no setuid files, and no files in your home folder. Veyron creates its own folders the first time it needs them (see [Your data](#your-data)).

## Dependencies

### Installed with the package

| Package | Why |
|---|---|
| `libvirt` | Manages the virtual machines |
| `qemu-system-x86`, `qemu-img` | Runs them, and creates their disks |
| `edk2-ovmf` | UEFI firmware; new machines use UEFI by default |
| `fontconfig`, `freetype2`, `wayland`, `libxkbcommon`, `libglvnd`, `libx11`, `libxcursor`, `libxi`, `libxkbcommon-x11` | The window toolkit, on Wayland or X11 |

### Optional

pacman lists these after the installation. Install the ones for the features you want:

| Package | Needed for |
|---|---|
| `swtpm` | Virtual TPM 2.0. Windows 11 needs it |
| `virtiofsd` | Shared folders |
| `dnsmasq` | libvirt's default NAT network |
| `virt-viewer` | Opening a console in an external viewer |
| `xdg-desktop-portal` (or `kdialog`, or `zenity`) | The Browse buttons |
| `polkit` | Runtime GPU switching asks for your password through it (usually installed already) |
| `dynamicgpu` | Runtime GPU switching, and programs on the primary GPU. A separate project; see [DynamicGPU](#dynamicgpu-optional) |
| `nvidia-utils` | Programs on an NVIDIA primary GPU (**Run on GPU**) |

## After installing

Start **Veyron** from the application menu. The first start opens the **System Check**, which lists what is ready, what is missing, and the command that fixes each item. Veyron does not run these commands for you. You can open the check again at any time (**Help > System Check**) or print it in a terminal with `veyron --system-check`.

Usually only two things are needed once:

1. **Start libvirt:**
   ```bash
   sudo systemctl enable --now libvirtd.socket
   ```
   (With libvirt's modular daemons, enable `virtqemud.socket` instead.)
2. **Join the libvirt group**, so that `qemu:///system` works without a prompt each time:
   ```bash
   sudo usermod -aG libvirt $USER
   ```
   Then sign out and in again.

Veyron connects to `qemu:///session` (machines that run as you) by default. **Preferences** switches to `qemu:///system`, which GPU passthrough needs.

For GPU passthrough you also need an active IOMMU; see [USER_GUIDE.md](USER_GUIDE.md#gpu-passthrough).

## DynamicGPU (optional)

DynamicGPU moves a GPU between Linux and a running virtual machine, and starts single programs on it while Linux has it. It is a separate project with its own license and package; Veyron does not include it, and works without it.

1. Install DynamicGPU as its own documentation describes (its Arch package installs `/usr/bin/dynamicgpu`).
2. **Confirm the GPU roles in DynamicGPU's own menu**, once: run `sudo ./dynamicgpu` in its folder, or `sudo dynamicgpu menu` with the installed package. Its first launch shows which GPU stays with Linux and which one moves to the virtual machine, and saves your answer. Veyron reads these roles; it never sets them, and refuses to switch until they are confirmed.
3. Start Veyron. It finds DynamicGPU in `PATH`, in the usual folders (`~/DynamicGPU`, `~/Documents/DynamicGPU`, `~/Projects/DynamicGPU`, `~/.local/share/dynamicgpu`, `/opt/dynamicgpu`, `/usr/share/dynamicgpu`, `/usr/lib/dynamicgpu`, and next to Veyron), or in the folder you choose in **Preferences > GPU**. The System Check and the status bar show what was found.

Only DynamicGPU's hardware test build can move a GPU; its normal build checks and explains. **Run on GPU** works with either build, but needs a DynamicGPU that has `dynamicgpu run` (its `v1.0` branch since 2026-12-21); the System Check says whether yours has it. See [USER_GUIDE.md](USER_GUIDE.md#runtime-gpu-switching) and [DYNAMICGPU_INTEGRATION.md](DYNAMICGPU_INTEGRATION.md).

## Your data

| Folder | Contents |
|---|---|
| `~/.config/veyron` (`$XDG_CONFIG_HOME/veyron`) | Preferences, templates, automation, exported System Check reports |
| `~/.local/state/veyron` (`$XDG_STATE_HOME/veyron`) | The log (`veyron.log`), and records of GPU transfers in progress |
| `~/.local/share/veyron` (`$XDG_DATA_HOME/veyron`) | Disks that Veyron creates for `qemu:///session` |
| libvirt | The virtual machines themselves, and disks in libvirt's storage pools |

Upgrades and removal never touch these folders or your virtual machines.

## Upgrade

Upgrade like any other package (`yay -Syu`, or `pacman -U` with the new package). Preferences, machines, and GPU transfer records are kept. Quit Veyron before upgrading; a GPU transfer in progress continues and is recognized by the new version.

## Uninstall

```bash
sudo pacman -R veyron
```

This removes only the installed files above. Your machines, disks, and settings stay. To remove them too, delete the machines in Veyron first (choosing to delete their disks), then:

```bash
rm -r ~/.config/veyron ~/.local/state/veyron ~/.local/share/veyron
```

Do not delete `~/.local/state/veyron` while a GPU is still assigned to a machine through runtime switching: it holds the record that returns the GPU to Linux.
