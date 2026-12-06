#!/bin/sh
# install-c-ipfs.sh — fetch, verify and install a c-ipfs release from
# https://github.com/RandyMcMillan/c-ipfs/releases
#
# The c-ipfs C implementation is the pool's candidate kubo-FFI
# replacement (the #49 swap arc). This installer puts a released
# c-ipfs on any pool machine — the dev boxes (darwin/arm64), the M1,
# and Linux droplets (linux/amd64) — without a source build.
#
# Artifacts per release (see the c-ipfs release workflow):
#   c-ipfs_<v>_darwin_arm64.tar.gz   bin/ only since v0.2.5 (libp2p
#   c-ipfs_<v>_linux_amd64.tar.gz    linked statically); older releases
#                                    also carry lib/c-ipfs/libp2p.dylib
#   c-ipfs_<v>_darwin_arm64.pkg      signed + notarized + stapled,
#                                    installs to /usr/local
#   c-ipfs_<v>_darwin_arm64.dmg      same payload, drag-install image
# Every artifact carries a .sha256 sidecar; the tarball path verifies
# it before anything touches the prefix.
#
# Usage:
#   scripts/install-c-ipfs.sh                     # latest release, tarball
#   scripts/install-c-ipfs.sh --version v0.1.57   # pinned release
#   scripts/install-c-ipfs.sh --prefix ~/.local   # user-writable prefix
#   scripts/install-c-ipfs.sh --pkg               # macOS signed .pkg (sudo)
#   scripts/install-c-ipfs.sh --check             # download + verify only
#
# The tarball install copies bin/ (plus lib/c-ipfs/ when the release
# ships it — pre-v0.2.5 dylib layout, where --prefix must stay intact:
# no moving bin/ elsewhere without lib/).
set -eu

REPO="RandyMcMillan/c-ipfs"
VERSION=""
PREFIX=""
MODE=tarball
CHECK_ONLY=0

usage() { sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-0}"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --version) VERSION=${2:?--version needs a value}; shift 2 ;;
    --prefix)  PREFIX=${2:?--prefix needs a value}; shift 2 ;;
    --pkg)     MODE=pkg; shift ;;
    --tarball) MODE=tarball; shift ;;
    --check)   CHECK_ONLY=1; shift ;;
    -h|--help) usage ;;
    *) echo "unknown arg: $1 (try --help)" >&2; exit 2 ;;
  esac
done

# gates must see stock curl behavior — a ~/.curlrc UA disguise gets
# 403d by API CDNs (observed on the M1)
curl() { command curl --disable -fSL --retry 3 --connect-timeout 15 "$@"; }

os=$(uname -s | tr 'A-Z' 'a-z')
arch=$(uname -m)
case "$os/$arch" in
  darwin/arm64)  plat=darwin_arm64 ;;
  linux/x86_64)  plat=linux_amd64 ;;
  *) echo "no published c-ipfs build for $os/$arch" >&2; exit 1 ;;
esac
[ "$MODE" = pkg ] && [ "$plat" != darwin_arm64 ] && {
  echo "--pkg is darwin-only" >&2; exit 1; }

if [ -z "$VERSION" ]; then
  VERSION=$(curl -s https://api.github.com/repos/$REPO/releases/latest \
    | sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -1)
  [ -n "$VERSION" ] || { echo "could not resolve the latest release tag" >&2; exit 1; }
fi
ver=${VERSION#v}

if [ -z "$PREFIX" ]; then
  if [ "$os" = darwin ] && [ -w /opt/homebrew/bin ]; then
    PREFIX=/opt/homebrew
  else
    PREFIX=/usr/local
  fi
fi

case "$MODE" in
  pkg)     asset="c-ipfs_${ver}_darwin_arm64.pkg" ;;
  tarball) asset="c-ipfs_${ver}_${plat}.tar.gz" ;;
esac
base="https://github.com/$REPO/releases/download/$VERSION"

work=$(mktemp -d /tmp/cipfs-install.XXXXXX)
trap 'rm -rf "$work"' EXIT

echo "== fetch $asset ($VERSION) =="
curl -s -o "$work/$asset" "$base/$asset"
curl -s -o "$work/$asset.sha256" "$base/$asset.sha256"

echo "== verify sha256 =="
want=$(awk '{print $1}' "$work/$asset.sha256")
if command -v shasum >/dev/null 2>&1; then
  got=$(shasum -a 256 "$work/$asset" | awk '{print $1}')
else
  got=$(sha256sum "$work/$asset" | awk '{print $1}')
fi
[ "$want" = "$got" ] || {
  echo "CHECKSUM MISMATCH: want $want got $got" >&2; exit 1; }
echo "  $got  OK"
[ "$CHECK_ONLY" = 1 ] && { echo "--check: verified, nothing installed"; exit 0; }

sudorun() {
  if [ -w "$PREFIX" ] || [ -w "$(dirname "$PREFIX")" ]; then "$@";
  elif command -v sudo >/dev/null 2>&1; then sudo "$@";
  else echo "need write access to $PREFIX (or sudo)" >&2; exit 1; fi
}

case "$MODE" in
  pkg)
    echo "== installer -pkg (signed, notarized, stapled; /usr/local) =="
    sudo installer -pkg "$work/$asset" -target /
    installed=/usr/local/bin/c-ipfs
    ;;
  tarball)
    echo "== install to $PREFIX =="
    tar -xzf "$work/$asset" -C "$work"
    src="$work/c-ipfs_${ver}_${plat}"
    sudorun mkdir -p "$PREFIX/bin"
    for b in c-ipfs c-ipfswatch; do
      sudorun install -m 0755 "$src/bin/$b" "$PREFIX/bin/$b"
    done
    # v0.2.5+ links libp2p statically — no lib/ ships; older releases
    # carry the @loader_path-rpath'd lib/c-ipfs/libp2p.dylib
    if [ -d "$src/lib/c-ipfs" ]; then
      sudorun mkdir -p "$PREFIX/lib/c-ipfs"
      for l in "$src"/lib/c-ipfs/*; do
        sudorun install -m 0644 "$l" "$PREFIX/lib/c-ipfs/$(basename "$l")"
      done
    fi
    installed="$PREFIX/bin/c-ipfs"
    ;;
esac

echo "== sanity =="
"$installed" version 2>/dev/null | head -2 || "$installed" --version
echo "installed: $installed"
command -v c-ipfs >/dev/null 2>&1 || \
  echo "note: $PREFIX/bin is not on PATH"
