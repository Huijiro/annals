#!/usr/bin/env bash
# Run after a GitHub release exists: ./update.sh [VERSION]
# Sets pkgver (when given), fills in the checksums from the release's .sha256 files and rewrites
# .SRCINFO. Review the result, then push it to the AUR repository for annals-bin by hand.
set -euo pipefail

cd "$(dirname "$0")"

if [[ $# -gt 1 ]]; then
  echo "usage: $0 [VERSION]" >&2
  exit 2
fi
if [[ $# -eq 1 ]]; then
  version="${1#v}"
  current="$(sed -n 's/^pkgver=//p' PKGBUILD)"
  sed -i "s/^pkgver=.*/pkgver=$version/" PKGBUILD
  # A new version starts at release 1; re-running for the same version keeps the number.
  if [[ "$version" != "$current" ]]; then
    sed -i 's/^pkgrel=.*/pkgrel=1/' PKGBUILD
  fi
fi
version="$(sed -n 's/^pkgver=//p' PKGBUILD)"
url="$(sed -n "s/^url='\(.*\)'/\1/p" PKGBUILD)"

for arch in x86_64 aarch64; do
  asset="$url/releases/download/v$version/annals-$arch-unknown-linux-musl.tar.xz"
  # The file holds "<hash> *<name>".
  sum="$(curl -fsSL "$asset.sha256" | cut -d' ' -f1)"
  if [[ ! "$sum" =~ ^[0-9a-f]{64}$ ]]; then
    echo "no SHA-256 found at $asset.sha256" >&2
    exit 1
  fi
  sed -i "s/^sha256sums_$arch=.*/sha256sums_$arch=('$sum')/" PKGBUILD
done

makepkg --printsrcinfo > .SRCINFO
echo "annals-bin $version: checksums and .SRCINFO updated"
