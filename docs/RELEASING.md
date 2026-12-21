# Releasing Veyron

How to produce and distribute a release for Arch Linux. Nothing here is automated: each publishing step is done on purpose by a maintainer.

## Versions

The version is set once, in `Cargo.toml` (`[workspace.package] version`). Three files must repeat it, and the test `release_files_agree_with_the_code` fails until they do:

- `packaging/arch/PKGBUILD`: `pkgver=` (reset `pkgrel=1` for a new version; raise `pkgrel` for a packaging-only fix)
- `data/io.github.wessobesso.Veyron.metainfo.xml`: a new `<release version="…" date="…">` as the first release
- `CHANGELOG.md`: a `## <version>` section

## 1. Prepare

```bash
# Edit the four files above, then:
cargo fmt --all --check
cargo clippy --workspace --all-targets
VEYRON_SKIP_LIBVIRT=1 cargo test --workspace
desktop-file-validate data/io.github.wessobesso.Veyron.desktop
appstreamcli validate --no-net data/io.github.wessobesso.Veyron.metainfo.xml
```

## 2. Build and test the package locally

```bash
packaging/arch/build-local.sh            # add --nodeps if Rust comes from rustup
namcap target/arch/veyron-*.pkg.tar.zst  # optional: pacman -S namcap
```

This packs the checkout as the release tarball will be, builds it with the real PKGBUILD (including its `check()`), and leaves the package in `target/arch/`.

Install it on a test system (a spare machine, a VM, or a clean chroot), start Veyron from the application menu, look at the System Check, quit, then remove it again:

```bash
sudo pacman -U target/arch/veyron-<version>-1-x86_64.pkg.tar.zst
# … test …
sudo pacman -R veyron
```

A clean chroot build checks that the dependencies are complete:

```bash
sudo pacman -S devtools
cd target/arch && extra-x86_64-build
```

## 3. Tag and publish the source

```bash
git commit -am "Release <version>"
git tag -a v<version> -m "Veyron <version>"
git push origin main v<version>
```

GitHub then serves the source at `https://github.com/wessobesso/Veyron/archive/refs/tags/v<version>.tar.gz`, which is what the PKGBUILD downloads.

## 4. Update the PKGBUILD checksum

```bash
cd packaging/arch
updpkgsums          # replaces sha256sums=('SKIP') with the tarball's checksum
makepkg --printsrcinfo > .SRCINFO
makepkg -f          # builds from the real tag, to confirm
```

Commit the PKGBUILD with the checksum. Never publish a PKGBUILD with `SKIP` for a release tarball.

## 5. Publish to the AUR

The first time, create the package on the AUR with your AUR account and SSH key:

```bash
git clone ssh://aur@aur.archlinux.org/veyron.git aur-veyron
cp packaging/arch/PKGBUILD packaging/arch/veyron.install packaging/arch/.SRCINFO aur-veyron/
cd aur-veyron
git add PKGBUILD veyron.install .SRCINFO
git commit -m "veyron <version>"
git push
```

## 6. Publish the binary package (optional)

Attach `veyron-<version>-1-x86_64.pkg.tar.zst` (built from the tag in step 4) to a GitHub release for `v<version>`, with the `CHANGELOG.md` section as its notes. Sign it if you have a packager key (`gpg --detach-sign`), and publish the `.sig` next to it.

## What not to ship

- No DynamicGPU executable. Users install DynamicGPU separately, from its own project.
- No development paths: the PKGBUILD maps build folders out of the binary. Check with `strings /usr/bin/veyron | grep /home/` (should print nothing).
