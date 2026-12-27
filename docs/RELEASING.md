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
2. Set `_dynamicgpu_tag` and `_dynamicgpu_version`. `pin-sources.sh` sets the checksum (see [step 2](#2-pin-the-sources)).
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

## 2. Pin the sources

```bash
packaging/arch/pin-sources.sh <DynamicGPU checkout>
```

The PKGBUILD builds from two source tarballs that are attached to the GitHub releases of Veyron and DynamicGPU. GitHub's own tarballs of a tag contain the commit, so their checksum cannot be known before the commit exists. These depend only on the files in them, which the `source-tarball.sh` of each project packs in a fixed order, with fixed dates and owners. The script writes both checksums into the PKGBUILD, so there is never a `SKIP` or a placeholder, and updates `.SRCINFO`. Both files are left out of Veyron's tarball, because they contain its checksum.

Run it again after any later change to either project; a changed file means another checksum.

## 3. Build and test the package locally

```bash
DYNAMICGPU_CHECKOUT=<DynamicGPU checkout> packaging/arch/build-local.sh   # add --nodeps if Rust comes from rustup
namcap target/arch/veyron-*.pkg.tar.zst  # optional: pacman -S namcap
```

A package that others will use must not be built for this computer's processor only: `/etc/makepkg.conf` and `/etc/makepkg.conf.d/rust.conf` must not contain `-march=native` or `target-cpu=native`. Another configuration can be used with `--config <file>`.

This packs the checkout as the release tarball will be, takes the DynamicGPU source from `DYNAMICGPU_CHECKOUT` (or downloads the release), builds both with the real PKGBUILD (including its `check()`, which runs the tests of both), and leaves the package in `target/arch/`. Check the contents with `tar -tf target/arch/veyron-*.pkg.tar.zst`: `usr/bin/veyron`, `usr/bin/dynamicgpu`, and `usr/share/licenses/veyron/DynamicGPU-LICENSE` must be there.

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

## 4. Publish the sources

DynamicGPU first, then Veyron. In each project, commit, tag and push, then create the GitHub release with its source tarball attached:

```bash
git commit -am "Release <version>"     # after git add for new files
git tag -a v<version> -m "<project> <version>"
git push origin <branch> v<version>
# DynamicGPU: packaging/source-tarball.sh; Veyron: packaging/arch/source-tarball.sh
<source-tarball.sh> target/release-source
gh release create v<version> target/release-source/<project>-<version>.tar.gz
```

The checksum that `source-tarball.sh` prints must be the one in the PKGBUILD. Then build once more from the published files, without `DYNAMICGPU_CHECKOUT`, in an empty folder with only the PKGBUILD and `veyron.install`: `makepkg -f`.

Never replace an attached tarball: the published PKGBUILD would stop working.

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
