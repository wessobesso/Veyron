# Releasing Veyron

How to produce and distribute a release for Arch Linux. Nothing here is automated: each publishing step is done on purpose by a maintainer.

## Versions

The version is set once, in `Cargo.toml` (`[workspace.package] version`). Three files must repeat it, and the test `release_files_agree_with_the_code` fails until they do:

- `packaging/arch/PKGBUILD`: `pkgver=` (reset `pkgrel=1` for a new version; raise `pkgrel` for a packaging-only fix)
- `data/io.github.wessobesso.Veyron.metainfo.xml`: a new `<release version="…" date="…">` as the first release
- `CHANGELOG.md`: a `## <version>` section

### The DynamicGPU release in the package

The package contains DynamicGPU, built from the release named by `_dynamicgpu_tag` in the PKGBUILD, with `_dynamicgpu_version` the version its program reports. To move to a newer DynamicGPU release:

1. Check that it still has every command and JSON field Veyron uses, and run Veyron's tests against it (`VEYRON_REAL_DYNAMICGPU=<checkout> cargo test -p veyron-ipc -p veyron-gpu -- --ignored real_dynamicgpu` on real hardware).
2. Set `_dynamicgpu_tag` and `_dynamicgpu_version`, and its checksum, the second entry of `sha256sums`: `curl -sL https://codeload.github.com/wessobesso/Dynamic_GPU/tar.gz/refs/tags/v<tag> | sha256sum`.
3. Name the new release (`DynamicGPU <tag>`) in `README.md`, `docs/INSTALL.md`, `docs/DYNAMICGPU_INTEGRATION.md`, and the `CHANGELOG.md` section; the test `the_package_contains_dynamicgpu` checks these four files against the PKGBUILD.

DynamicGPU is packaged as its own PKGBUILD builds it. Compare the two when moving to a newer release: files, dependencies, and the removal hook. Its `reports/` scripts are never packaged.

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

This packs the checkout as the release tarball will be, downloads the pinned DynamicGPU release (or packs it from `DYNAMICGPU_CHECKOUT`), builds both with the real PKGBUILD (including its `check()`, which runs the tests of both), and leaves the package in `target/arch/`. Check the contents with `tar -tf target/arch/veyron-*.pkg.tar.zst`: `usr/bin/veyron`, `usr/bin/dynamicgpu`, and `usr/share/licenses/veyron/DynamicGPU-LICENSE` must be there.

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

GitHub then serves the source at `https://codeload.github.com/wessobesso/Veyron/tar.gz/refs/tags/v<version>`, which is what the PKGBUILD downloads. Its checksum equals that of `git archive --format=tar --prefix=Veyron-<version>/ v<version> | gzip -cn`, so it can be checked before the push.

## 4. Update the PKGBUILD checksum

```bash
cd packaging/arch
updpkgsums          # replaces Veyron's sha256sums entry ('SKIP') with the tarball's checksum; DynamicGPU's stays
makepkg --printsrcinfo > ../../.SRCINFO   # kept in the root of the repository
makepkg -f          # builds from the real tag, to confirm
```

Commit the PKGBUILD with the checksum. Never publish a PKGBUILD with `SKIP` for a release tarball.

## 5. Publish to the AUR

The first time, create the package on the AUR with your AUR account and SSH key:

```bash
git clone ssh://aur@aur.archlinux.org/veyron.git aur-veyron
cp packaging/arch/PKGBUILD packaging/arch/veyron.install .SRCINFO aur-veyron/
cd aur-veyron
git add PKGBUILD veyron.install .SRCINFO
git commit -m "veyron <version>"
git push
```

## 6. Publish the binary package (optional)

Attach `veyron-<version>-1-x86_64.pkg.tar.zst` (built from the tag in step 4) to a GitHub release for `v<version>`, with the `CHANGELOG.md` section as its notes. Sign it if you have a packager key (`gpg --detach-sign`), and publish the `.sig` next to it.

## What not to ship

- No DynamicGPU built any other way than by the PKGBUILD from its pinned release: no copied binary, no changed build options, no transfer scripts.
- Never replace the package of a published release. A packaging change gets a new version (or a new `pkgrel`), and its own release.
- No development paths: the PKGBUILD maps build folders out of the binary. Check with `strings /usr/bin/veyron | grep /home/` (should print nothing).
