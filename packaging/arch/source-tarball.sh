#!/usr/bin/env bash
# Pack the source release: packaging/arch/source-tarball.sh <output folder>
#
# The same files always give the same tarball, whatever the date, the commit or
# the owner, so the PKGBUILD can pin its checksum before it is published. The
# PKGBUILD and .SRCINFO are left out: a file cannot contain the checksum of a
# tarball that contains the file. Attach exactly this tarball to the GitHub
# release; GitHub's own tarballs have another checksum.
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
out=$(mkdir -p "$1" && cd "$1" && pwd)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
tarball=$out/veyron-$version.tar.gz

cd "$root"
# What git knows or would add, so no build output and no local files.
git ls-files --cached --others --exclude-standard -z |
  while IFS= read -r -d '' file; do
    case $file in packaging/arch/PKGBUILD | .SRCINFO) continue ;; esac
    if [ -f "$file" ]; then printf '%s\0' "$file"; fi
  done | LC_ALL=C sort -zu |
  tar --null --no-recursion -T - --format=ustar --mtime='2026-01-01 00:00:00Z' \
    --owner=0 --group=0 --numeric-owner --mode='u=rwX,go=rX' \
    --transform="s,^,Veyron-$version/,S" -cf - | gzip -9n >"$tarball"
(cd "$out" && sha256sum "${tarball##*/}")
