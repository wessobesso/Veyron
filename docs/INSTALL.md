# Installing Veyron

Veyron 0.1 supports **Arch Linux and Arch-based distributions** that use Arch's packages. It has been tested on Arch Linux and CachyOS; other Arch-based systems are expected to work but have not been tested, and other distributions are not supported.

## Install

A 0.1.3 package contains Veyron and **DynamicGPU 0.2.0**, which Veyron needs for GPU roles, **Run on GPU**, and runtime GPU switching (see [DynamicGPU](#dynamicgpu)).

### From the GitHub release

Packages are on the [releases page](https://github.com/wessobesso/Veyron/releases). If it does not have the version you want, [build it from source](#build-the-package-from-source). Packages of 0.1.2 contain DynamicGPU 0.1.0, which does not let programs use the GPU by themselves.

Download `veyron-<version>-x86_64.pkg.tar.zst` and pass the file to pacman, which also installs the dependencies:

```bash
sudo pacman -U ./veyron-0.1.3-1-x86_64.pkg.tar.zst
```

### Build the package from source

Install the build tools, then build and install the package:

```bash
sudo pacman -S --needed base-devel git rust desktop-file-utils appstream
git clone https://github.com/wessobesso/Veyron.git
cd Veyron
packaging/arch/build-local.sh
sudo pacman -U target/arch/veyron-0.1.3-1-x86_64.pkg.tar.zst
```

`build-local.sh` builds the package from your checkout with the project's PKGBUILD. It downloads the DynamicGPU release that the PKGBUILD names and stops if its checksum differs, then builds both and runs the tests of both, which start no virtual machines and change no device. The package ends up in `target/arch`, or in the folder given as the first argument. Further arguments go to `makepkg`: if your Rust comes from `rustup` rather than pacman, use `packaging/arch/build-local.sh target/arch --nodeps`. To build without downloading DynamicGPU, set `DYNAMICGPU_CHECKOUT` to a DynamicGPU checkout with exactly the files of that release; the checksum must match all the same.

### From the AUR

The `veyron` AUR package is prepared but **not published yet**. Once it is, install it with an AUR helper (`yay -S veyron`), or by hand with `git clone https://aur.archlinux.org/veyron.git && cd veyron && makepkg -si`. It builds the same package from the release sources.

### What is installed

| File | Purpose |
|---|---|
| `/usr/bin/veyron` | The application |
| `/usr/bin/dynamicgpu`, `/usr/share/applications/dynamicgpu.desktop` | DynamicGPU's program, and its entry in the application menu |
| `/usr/share/libalpm/hooks/dynamicgpu-remove.hook` | Stops pacman from removing the package while a GPU is not with Linux |
| `/usr/share/applications/io.github.wessobesso.Veyron.desktop` | The entry in the application menu |
| `/usr/share/icons/hicolor/scalable/apps/io.github.wessobesso.Veyron.svg` | The icon |
| `/usr/share/metainfo/io.github.wessobesso.Veyron.metainfo.xml` | The description for software centers |
| `/usr/share/doc/veyron/` | This documentation |
| `/usr/share/doc/dynamicgpu/` | DynamicGPU's documentation |
| `/usr/share/licenses/veyron/DynamicGPU-LICENSE` | DynamicGPU's MIT license |

Nothing else: no services, no polkit rules, no sudo rules, no setuid files, and no files in your home folder. Veyron creates its own folders the first time it needs them (see [Your data](#your-data)), and DynamicGPU keeps its GPU roles and records in `/var/lib/dynamicgpu` once you confirm them.

## Dependencies

### Installed with the package

| Package | Why |
|---|---|
| `libvirt` | Manages the virtual machines |
| `qemu-system-x86`, `qemu-img` | Runs them, and creates their disks |
| `edk2-ovmf` | UEFI firmware, also with Secure Boot; new machines use UEFI by default |
| `fontconfig`, `freetype2`, `wayland`, `libxkbcommon`, `libglvnd`, `libx11`, `libxcursor`, `libxi`, `libxkbcommon-x11` | The window toolkit, on Wayland or X11 |
| `kmod`, `systemd` | DynamicGPU loads drivers, finds the desktop session, and reads kernel messages |
| `tar` | Importing packed exports |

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
| `nvidia-utils` | An NVIDIA primary GPU, and programs on it (**Run on GPU**) |
| `hwdata` | GPU model names in DynamicGPU |
| `sudo`, `kwin`, `plasma-workspace`, `qt6-tools`, `wayland-utils`, `pipewire`, `wireplumber` | DynamicGPU's checks of the desktop, the sound, and the session during a switch. DynamicGPU's setup lists what is missing and offers to install it |
| `konsole` | Opening DynamicGPU from the application menu |
| `zstd`, `xz` | Importing exports packed as `.tar.zst` or `.tar.xz` |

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

## DynamicGPU

DynamicGPU is an independent project ([repository](https://github.com/wessobesso/Dynamic_GPU), MIT license). Veyron's package contains **DynamicGPU 0.2.0**, built from that release and installed as `/usr/bin/dynamicgpu` exactly as DynamicGPU's own package installs it. Veyron runs it as a separate program and finds it there without configuration.

It detects the GPUs, keeps the GPU roles, checks the computer, moves an NVIDIA GPU between Linux and a virtual machine, and starts single programs on it. It recognizes AMD and Intel GPUs, but moving them is experimental in DynamicGPU, and Veyron does not offer it.

**Set it up once:** open **DynamicGPU** from the application menu, or run `dynamicgpu` in a terminal. The guided setup checks what is missing, shows which GPU stays with Linux and which one moves, and saves your answer in `/var/lib/dynamicgpu`. It also offers settings that keep the desktop on the host GPU and stop libvirt from starting a machine whose GPU has not moved (see `/usr/share/doc/dynamicgpu/docs/INSTALL.md`). Veyron reads the roles and never sets them. Until they are confirmed, it refuses to switch or to start programs on the GPU. The System Check shows whether the libvirt check is active.

After that, runtime switching and **Run on GPU** work in the GPUs window, as far as DynamicGPU allows them on your hardware.

### Programs on the NVIDIA GPU, by themselves

Optional, and off until you switch it on. After an upgrade from an older package:

```bash
sudo dynamicgpu setup install
```

It lists the files it writes and asks for `yes`. A first setup includes them in the same question. From then on, programs you open use the NVIDIA GPU while Linux has it; see [USER_GUIDE.md](USER_GUIDE.md#programs-on-the-gpu) for what that means for switching, and `/usr/share/doc/dynamicgpu/docs/OFFLOAD.md` for exceptions and how to switch it off again.

| Event | What happens to these settings |
|---|---|
| Installing or upgrading the package | Nothing is added or changed |
| `sudo dynamicgpu setup remove`, or removing the package | The files DynamicGPU wrote are deleted, together with its other settings |
| A file you edited, or added yourself | Kept |

### Moving a GPU

Choose the GPU and the machine in the GPUs window; see [USER_GUIDE.md](USER_GUIDE.md#runtime-gpu-switching). DynamicGPU calls a computer *unverified* until its maintainers have tested that hardware. Switching works there too, but save your work first: if a driver hangs, only a restart helps. According to DynamicGPU's own records, version 0.1.0 has completed 16 round trips between Linux and the VM side on one laptop (Intel Arrow Lake with its integrated GPU, NVIDIA RTX 5060 Laptop GPU), 14 of them for a Windows 11 machine, which ran in 13.

Veyron looks for DynamicGPU in `PATH`, at `/usr/bin/dynamicgpu`, in a `DynamicGPU` folder next to Veyron, in `~/DynamicGPU`, `~/Documents/DynamicGPU`, and `~/Projects/DynamicGPU`, and in `/opt/dynamicgpu`, `/usr/local/share/dynamicgpu`, `/usr/share/dynamicgpu`, and `/usr/lib/dynamicgpu`. The first program found is used, unless a later one can switch and it cannot. A folder chosen in **Preferences > GPU** is used alone. DynamicGPU builds from before the 0.1.0 release only answer questions in Veyron; they cannot switch.

### A separately installed DynamicGPU

DynamicGPU can still be built and installed on its own, from its repository, as the `dynamicgpu` package. That package and Veyron's both install `/usr/bin/dynamicgpu`, so pacman treats them as alternatives: installing Veyron asks to remove a `dynamicgpu` package (answer `y`; the default is no, and `--noconfirm` therefore stops), and keeps `/var/lib/dynamicgpu` with your roles. The removed package takes back the settings it wrote (the libvirt check and the desktop's GPU settings), so open DynamicGPU once afterwards to add them again. To use a newer DynamicGPU than the packaged one with Veyron, build it in a checkout and choose that folder in **Preferences > GPU**.

See [USER_GUIDE.md](USER_GUIDE.md#runtime-gpu-switching) and [DYNAMICGPU_INTEGRATION.md](DYNAMICGPU_INTEGRATION.md).

## Your data

| Folder | Contents |
|---|---|
| `~/.config/veyron` (`$XDG_CONFIG_HOME/veyron`) | Preferences, templates, automation, exported System Check reports |
| `~/.local/state/veyron` (`$XDG_STATE_HOME/veyron`) | The log (`veyron.log`), and records of GPU transfers in progress |
| `~/.local/share/veyron` (`$XDG_DATA_HOME/veyron`) | Disks that Veyron creates for `qemu:///session` |
| libvirt | The virtual machines themselves, and disks in libvirt's storage pools |

Upgrades and removal never touch these folders or your virtual machines.

## Upgrade

Upgrade like any other package (`pacman -U` with the new package, or `yay -Syu` once the AUR package exists). Preferences, machines, GPU transfer records, and DynamicGPU's roles are kept. An upgrade also keeps the settings DynamicGPU wrote. Quit Veyron before upgrading; a GPU transfer in progress continues and is recognized by the new version.

## Uninstall

```bash
sudo pacman -R veyron
```

This removes only the installed files above, `/usr/bin/dynamicgpu` included. Your machines, disks, settings, and `/var/lib/dynamicgpu` stay. The settings that DynamicGPU's setup wrote are removed, except files that were edited since. If the GPU is still with a virtual machine, pacman stops before it removes anything: return the GPU to Linux first. A DynamicGPU checkout in your home folder is never touched. To remove them too, delete the machines in Veyron first (choosing to delete their disks), then:

```bash
rm -r ~/.config/veyron ~/.local/state/veyron ~/.local/share/veyron
```

Do not delete `~/.local/state/veyron` while a GPU is still assigned to a machine through runtime switching: it holds the record that returns the GPU to Linux.
