# Veyron licensing

This document records the licensing arrangement of Veyron. It is a project policy note, not legal advice.

## Selected arrangement

| Component | License | Location |
|---|---|---|
| Veyron source and crates | `GPL-3.0-or-later` | This repository |
| Combined Veyron desktop application, when distributed with Slint under GPLv3 | GNU GPL version 3 | Distributed binaries and corresponding source |
| Slint 1.19.1 | Used under **GNU GPLv3** (`GPL-3.0-only`) | External crate; not vendored |
| DynamicGPU | MIT, independent project | Outside this source tree |

Veyron is an open-source Linux desktop application. The Slint royalty-free and commercial licenses are **not** selected.

The full GNU GPL version 3 text is in [`LICENSE`](../LICENSE). Crate manifests declare `GPL-3.0-or-later`.

## Slint requirements verified

Sources checked on 2026-12-19:

- Slint crate metadata for 1.19.1: `GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0`
- [Slint LICENSE.md](https://github.com/slint-ui/slint/blob/master/LICENSE.md)
- [Slint licensing FAQ](https://github.com/slint-ui/slint/blob/master/FAQ.md#licensing)
- [Slint legal overview](https://slint.dev/terms-and-conditions)
- Local crate license files shipped with `slint` 1.19.1

Slint may be used under any one of:

1. **GNU GPLv3** — for open-source applications, at no cost, on desktop and other platforms.
2. **Royalty-free License 2.0** — for proprietary desktop, mobile, or web applications, with attribution through the `AboutSlint` widget or the Slint badge.
3. **Commercial license** — for proprietary applications, including embedded systems.

FAQ guidance for an open-source product:

- Application source may use any GPLv3-compatible license.
- If the program is linked with Slint under GPLv3, the **combined work** must be conveyed under the GPL.
- The royalty-free license is intended for proprietary applications that do not want copyleft.

Because Veyron is open source under the GPL, the matching Slint option is **GNU GPLv3**.

### Why the royalty-free license is not used

The royalty-free license is aimed at proprietary desktop applications. It also requires visible Slint attribution and forbids exposing Slint APIs. Veyron does not need that grant: GPLv3 already covers an open-source desktop manager, and GPL distribution already requires corresponding source.

Using GPLv3 also avoids mixing a proprietary-style Slint grant with a GPL application.

### GPL-3.0-or-later and Slint’s GPL-3.0-only

Veyron’s own source is offered under **GPL version 3 or later**, as requested for this project.

Slint’s open-source grant is **GPL version 3 only**. When Veyron is distributed as a combined work that includes Slint under GPLv3:

- Recipients receive the combined application under GNU GPL version 3.
- Veyron’s “or later” permission continues to apply to Veyron’s own source.
- Relicensing the combined Slint-linked binary to a future GPL version would still depend on Slint’s terms at that time.

This is the normal compatibility case of combining `GPL-3.0-or-later` code with `GPL-3.0-only` code: the combination can be conveyed under GPLv3.

### Obligations when distributing Veyron

When binaries are distributed:

- Provide corresponding source for Veyron and for GPL-covered components, including Slint, as required by GPLv3.
- Keep copyright and license notices.
- Include the GPL text.
- Provide a GUI About box that states the copyright, absence of warranty, and that the program is free software under the GPL.

Help, About in Veyron is that box.

No `AboutSlint` widget or Slint badge is required under the GPLv3 path. Optional credit is allowed.

## DynamicGPU: a separate program in the same package

DynamicGPU is a separate project and repository under the MIT license. It is not part of Veyron’s source tree, crate graph, or license. Since Veyron 0.1.2, Veyron’s Arch package also contains DynamicGPU’s program, built from DynamicGPU’s own release tarball during the package build: an aggregate of two independent programs, not a combined work.

Rules:

- Do not copy DynamicGPU source, scripts, or assets into Veyron’s repository. The PKGBUILD downloads the source of a DynamicGPU release and pins its checksum.
- Do not add `dynamicgpu-*` crates as Veyron dependencies, and do not link DynamicGPU code into the Veyron binary.
- Run DynamicGPU only as a separate program, as described in [DYNAMICGPU_INTEGRATION.md](DYNAMICGPU_INTEGRATION.md).
- Package DynamicGPU only as its tagged release builds it, at `/usr/bin/dynamicgpu`, as DynamicGPU’s own package does; never its transfer scripts.
- Ship DynamicGPU’s copyright and permission notice with it: `/usr/share/licenses/veyron/DynamicGPU-LICENSE`, and its documentation in `/usr/share/doc/dynamicgpu/`. The package’s `license` field lists both `GPL-3.0-or-later` and `MIT`.

MIT is compatible with the GPL, and the MIT license allows redistribution with its notice. The process boundary stays because DynamicGPU needs root for each switch, has its own release cycle and verification records, and must remain usable without Veyron; its own `dynamicgpu` package remains an alternative that provides the same file.

If DynamicGPU is absent, as in a build from source without it, Veyron continues to operate as a VM manager. Dynamic GPU handoff and Run on GPU are then unavailable.

## Other expected third-party components

These licenses are compatible with a GPL application when used in the planned way:

| Component | Typical license | Planned use |
|---|---|---|
| QEMU | GPL-2.0 | External hypervisor process |
| libvirt | LGPL-2.1-or-later | System library used by `veyron-virt` |
| `virt` 0.5.0 Rust bindings | LGPL-2.1 | Dependency of `veyron-virt` for discovery and creation |
| `uuid` | Apache-2.0 OR MIT | UUID generation for new virtual machines |
| Linux KVM | GPL-2.0 | Host kernel interface |
| OVMF / EDK II | BSD-2-Clause-Patent | Guest firmware files |
| Secure Boot certificates of Microsoft | BSD-2-Clause-Patent | Public certificates in `crates/veyron-virt/assets/secure-boot`, part of the program; the notice is installed in `/usr/share/licenses/veyron` |
| SPICE / VNC clients | Various free-software licenses | External guest console viewers that Veyron can launch |
| Looking Glass | GPL | Optional guest console, later |

Veyron invokes or links these as separate system components. Their licenses do not relicense Veyron, and Veyron’s GPL does not relicense DynamicGPU, which keeps its MIT license also inside Veyron’s package.

## Manifest status

After this licensing review:

- Workspace `license` is `GPL-3.0-or-later`.
- All Veyron crates inherit that value.
- `LICENSE` contains the GNU GPL version 3 text.

## Still to confirm

1. Copyright holder name for notices and the About box, which now says "Veyron contributors".
2. Whether source files should receive SPDX headers.
3. Packaging policy for corresponding source when binary packages are produced.
