#!/usr/bin/env bash
# Write the checksums of the two source releases into the PKGBUILD, and update
# .SRCINFO. The last step before a release: any later change to a packed file
# needs it again. Publishes nothing.
#
#   packaging/arch/pin-sources.sh <DynamicGPU checkout>
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

own=$("$here/source-tarball.sh" "$work" | cut -d' ' -f1)
"$1/packaging/source-tarball.sh" "$work" >/dev/null
tag=$(sed -n 's/^_dynamicgpu_tag=//p' "$here/PKGBUILD")
# Fails if the checkout is another version than the PKGBUILD names.
other=$(sha256sum "$work/dynamicgpu-$tag.tar.gz" | cut -d' ' -f1)
sed -i "s/^sha256sums=('[^']*'/sha256sums=('$own'/; /^sha256sums=(/{n;s/'[^']*'/'$other'/}" "$here/PKGBUILD"
(cd "$here" && makepkg --printsrcinfo) >"$work/srcinfo"
cp "$work/srcinfo" "$root/.SRCINFO"
sed -n '/^sha256sums=/,/)/p' "$here/PKGBUILD"
