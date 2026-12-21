#!/usr/bin/env bash
# Build the Arch package from the current checkout, including uncommitted
# changes, with the PKGBUILD of this folder. Nothing is installed.
#
#   packaging/arch/build-local.sh [output folder] [makepkg options...]
#
# The output folder defaults to target/arch. Further options go to makepkg,
# for example --nodeps when Rust comes from rustup instead of pacman.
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

# The files of the checkout that git knows or would add, as the release
# tarball has them: build output, editor files, and local state are left out.
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
(cd "$root" && git ls-files --cached --others --exclude-standard -z) |
  while IFS= read -r -d '' file; do
    [ -f "$root/$file" ] && printf '%s\0' "$file"
  done >"$work/files"
mkdir -p "$work/Veyron-$version"
tar -C "$root" --null -T "$work/files" -cf - | tar -C "$work/Veyron-$version" -xf -
tar -C "$work" -czf "$out/veyron-$version.tar.gz" "Veyron-$version"

cp "$root/packaging/arch/PKGBUILD" "$root/packaging/arch/veyron.install" "$out/"
cd "$out"
# The local tarball has the release name, so makepkg uses it instead of
# downloading. Its checksum goes into the copy of the PKGBUILD only.
sed -i "s/^sha256sums=.*/sha256sums=('$(sha256sum "veyron-$version.tar.gz" | cut -d' ' -f1)')/" PKGBUILD
makepkg --force --cleanbuild "$@"
ls -l "$out"/*.pkg.tar.zst
