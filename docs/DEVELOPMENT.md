# Developing Veyron

This guide is for people who build Veyron from source or change it. Users install the package instead; see [INSTALL.md](INSTALL.md).

## Requirements

- Linux, and Rust 1.95 or newer with Cargo
- A C compiler and `pkg-config`
- Development files of libvirt and fontconfig (on Arch: `libvirt`, `fontconfig`)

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

**Without `VEYRON_SKIP_LIBVIRT=1` the tests also create, start, and delete small disposable VMs** in `qemu:///session`, and try to create one in `qemu:///system`. Their names begin with `veyron-`. They do not change other VMs. Always set the variable unless you mean that.

One more test boots a real OS. It needs an Alpine Linux "virt" ISO and outbound network access:

```bash
VEYRON_TEST_GUEST_ISO=/path/to/alpine-virt.iso \
  cargo test -p veyron-virt -- --ignored --nocapture session_guest_os
```

A test that asks the installed DynamicGPU (read-only, never switching) runs only with `VEYRON_TEST_INSTALLED_DYNAMICGPU=1`.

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

The application id is `io.github.wessobesso.Veyron`. It names the desktop entry, the AppStream file, and the icon in `data/`, and Veyron sets it as its Wayland app id, so the desktop can match the window to its menu entry. A test (`release_files_agree_with_the_code`) checks that the id, the version in `Cargo.toml`, the newest release in the metainfo, the PKGBUILD, and `CHANGELOG.md` agree.
