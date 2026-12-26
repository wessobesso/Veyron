# Developing Veyron

This guide is for people who build Veyron from source or change it. Users install the package instead; see [INSTALL.md](INSTALL.md).

## Requirements

- Linux, and Rust 1.95 or newer with Cargo
- A C compiler and `pkg-config`
- Development files of libvirt and fontconfig (on Arch: `libvirt`, `fontconfig`)

On Arch, with Git:

```bash
sudo pacman -S --needed base-devel git rust libvirt fontconfig
```

Cargo downloads the Rust dependencies, whose versions `Cargo.lock` fixes. Nothing else outside of this folder is needed to build Veyron and run its tests. To manage machines with the result you also need the packages in [INSTALL.md](INSTALL.md#dependencies), such as QEMU and its firmware.

## Build and run

```bash
cargo build --release
./target/release/veyron
```

`cargo run` starts a debug build. `veyron --system-check` prints the System Check without opening a window.

## Tests

```bash
VEYRON_SKIP_LIBVIRT=1 cargo test --workspace
```

This needs no hypervisor, starts no VM, and does not read existing ones. Windows are tested in memory, without a display. GPU switching is tested only against a simulated `dynamicgpu` program and simulated hardware (`crates/veyron-ipc/simulation`).

**Without `VEYRON_SKIP_LIBVIRT=1` the tests also create, start, and delete small disposable VMs** in `qemu:///session`. Their names begin with `veyron-`. They do not change other VMs. Two tests start a private libvirt daemon with its own folders; one of them runs as root of a user namespace, and is skipped where that is not possible. Always set the variable unless you mean that.

Two tests also need `VEYRON_TEST_SYSTEM_LIBVIRT=1`. They connect to `qemu:///system`: one creates and deletes a disposable VM, the other submits settings to every existing VM and expects libvirt to keep them unchanged. Do not set it on a computer whose machines matter.

`VEYRON_TEST_PACKAGE=<export folder> cargo test -p veyron-virt a_real_package -- --nocapture` prints the import plan of a real package. It uses a read-only connection.

One more test boots a real OS. It needs an Alpine Linux "virt" ISO and outbound network access:

```bash
VEYRON_TEST_GUEST_ISO=/path/to/alpine-virt.iso \
  cargo test -p veyron-virt -- --ignored --nocapture session_guest_os
```

A test that asks the installed DynamicGPU (read-only, never switching) runs only with `VEYRON_TEST_INSTALLED_DYNAMICGPU=1`. Two hardware tests start programs on the NVIDIA primary GPU through the real DynamicGPU, without switching, and run only when asked: `VEYRON_REAL_DYNAMICGPU=/usr/bin/dynamicgpu cargo test -p veyron-ipc -p veyron-gpu -- --ignored real_dynamicgpu` (or a DynamicGPU folder instead of the program).

A build from source contains no DynamicGPU. Veyron then uses a DynamicGPU in `PATH`, `/usr/bin/dynamicgpu` from an installed package, or a DynamicGPU checkout (see [INSTALL.md](INSTALL.md#dynamicgpu)). The Arch package builds DynamicGPU from its pinned release; see [RELEASING.md](RELEASING.md).

Before sending a change: `cargo fmt --all`, `cargo clippy --workspace --all-targets`, and the tests above.

## Development flags

| Variable | Effect |
|---|---|
| `VEYRON_DISCONNECTED=1` | Start without libvirt |
| `VEYRON_CONFIG_DIR=<folder>` | Use another folder for preferences and templates |
| `VEYRON_DYNAMICGPU=<path>` | Use this DynamicGPU folder or program, whatever the preferences say |
| `VEYRON_UI_PREVIEW=1` | Show example machines |
| `VEYRON_UI_CONNECTION=system` | Select the connection, whatever the preferences say |
| `VEYRON_UI_THEME=light` or `dark` | Select the theme |
| `VEYRON_UI_SELECT=0` | Select a machine by its position |
| `VEYRON_UI_OPEN_CREATE=1`, `VEYRON_UI_OPEN_STORAGE=1`, `VEYRON_UI_OPEN_NETWORK=1` | Open a window at the start |
| `VEYRON_UI_OPEN_SETTINGS=1` | Open the settings of the selected machine |

## Repository structure

```text
Cargo.toml       Workspace, shared dependency versions, and release profile
crates/          The five crates described below
data/            Desktop entry, AppStream metadata, and the application icon
packaging/arch/  PKGBUILD, install messages, and a local package build script
docs/            User guide, installation, architecture, DynamicGPU, licensing
```

| Crate | Role |
|---|---|
| `veyron` | Desktop binary, Slint UI, and adapter composition |
| `veyron-core` | Domain model, ports, and orchestration |
| `veyron-virt` | Virtualization backend adapters and host checks |
| `veyron-gpu` | Host GPU inventory and assignment adapters |
| `veyron-ipc` | Service communication, including the optional DynamicGPU client |

More: [ARCHITECTURE.md](ARCHITECTURE.md), [PRODUCT_DESIGN.md](PRODUCT_DESIGN.md), [DYNAMICGPU_INTEGRATION.md](DYNAMICGPU_INTEGRATION.md), [LICENSING.md](LICENSING.md). Releases: [RELEASING.md](RELEASING.md).

## Application identity

The application id is `io.github.wessobesso.Veyron`. It names the desktop entry, the AppStream file, and the icon in `data/`, and Veyron sets it as its Wayland app id, so the desktop can match the window to its menu entry. A test (`release_files_agree_with_the_code`) checks that the id, the version in `Cargo.toml`, the newest release in the metainfo, the PKGBUILD, and `CHANGELOG.md` agree; another (`the_package_contains_dynamicgpu`) checks how the PKGBUILD packages DynamicGPU, and that the documentation names its release.
