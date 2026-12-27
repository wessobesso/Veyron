#!/usr/bin/env bash
# Build the Arch package from the current checkout, including uncommitted
# changes, with the PKGBUILD of this folder. Nothing is installed.
#
#   packaging/arch/build-local.sh [output folder] [makepkg options...]
#
# The output folder defaults to target/arch. Further options go to makepkg,
# for example --nodeps when Rust comes from rustup instead of pacman.
#
# DynamicGPU's source comes from its release. To build without a download, for
# example before that release is published, set DYNAMICGPU_CHECKOUT to a DynamicGPU
# checkout. Either way it must match the checksum in the PKGBUILD, or makepkg stops.
#
# The package lands in the output folder; install it with
#   sudo pacman -U <output folder>/veyron-<version>-1-x86_64.pkg.tar.zst
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
out=$(mkdir -p "${1:-$root/target/arch}" && cd "${1:-$root/target/arch}" && pwd)
shift || true
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
pkgver=$(sed -n 's/^pkgver=//p' "$root/packaging/arch/PKGBUILD")
if [ "$version" != "$pkgver" ]; then
  echo "Cargo.toml says $version but the PKGBUILD says $pkgver; make them agree." >&2
  exit 1
fi

sum=$("$root/packaging/arch/source-tarball.sh" "$out" | cut -d' ' -f1)
cp "$root/packaging/arch/PKGBUILD" "$root/packaging/arch/veyron.install" "$out/"
cd "$out"
# makepkg uses a tarball that is already there instead of downloading it. After a
# change to this checkout, Veyron's checksum is updated in the copy only.
if ! grep -q "^sha256sums=('$sum'" PKGBUILD; then
  echo "==> This checkout differs from the source that the PKGBUILD pins: a local build."
  sed -i "s/^sha256sums=('[^']*'/sha256sums=('$sum'/" PKGBUILD
  grep -q "^sha256sums=('$sum'" PKGBUILD || { echo "Could not set the checksum in the PKGBUILD copy." >&2; exit 1; }
fi
if [ -n "${DYNAMICGPU_CHECKOUT:-}" ]; then
  "$DYNAMICGPU_CHECKOUT/packaging/source-tarball.sh" "$out"
fi
makepkg --force --cleanbuild "$@"
ls -l "$out"/*.pkg.tar.zst
