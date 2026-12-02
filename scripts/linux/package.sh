#!/usr/bin/env bash
# Runs inside the target-architecture builder.
set -euo pipefail
expected_arch=${1:?Missing target Debian architecture}
[[ $(dpkg --print-architecture) == "$expected_arch" ]]
npm ci

# Under QEMU on ARM64, the default guest address layout can crash x86-64
# rustc before it prints the host triple that Tauri reads from `rustc -vV`.
if [[ $expected_arch == amd64 ]] && ! (ulimit -c 0; rustc -vV || exit 1) >/dev/null 2>&1; then
    echo "AMD64 rustc failed to start; retrying with an explicit QEMU guest base." >&2
    export QEMU_GUEST_BASE=0x800000000000
    rustc -vV
fi
npm run tauri -- build --bundles deb -- --locked
debs=(src-tauri/target/release/bundle/deb/*.deb)
[[ ${#debs[@]} == 1 && -f ${debs[0]} ]]
deb=${debs[0]}

[[ $(dpkg-deb -f "$deb" Architecture) == "$expected_arch" ]]
case "$expected_arch" in
  amd64) arch=x86_64; machine='Advanced Micro Devices X86-64' ;;
  arm64) arch=aarch64; machine=AArch64 ;;
  *) echo "Unexpected Debian package architecture" >&2; exit 1 ;;
esac

work=/home/builder/package
install -d -o builder -g builder "$work" /packages
dpkg-deb -x "$deb" "$work/payload"
readelf -h "$work/payload/usr/bin/pax" | grep -F "$machine"
cp scripts/linux/PKGBUILD "$work/"
version=$(dpkg-deb -f "$deb" Version)
cd "$work"
# Debian's makepkg configuration can default to a different CARCH.
cp /etc/makepkg.conf ./makepkg.conf
printf '\nCARCH=%s\nPKGEXT=.pkg.tar.zst\n' "$arch" >> makepkg.conf
# Initialize pacman's local database as root before makepkg queries it as builder.
pacman -Dk >/dev/null
runuser -u builder -- env PAX_VERSION="${version//-/_}" PKGDEST=/packages \
    makepkg --config "$work/makepkg.conf" --nodeps
pkg=(/packages/*.pkg.tar.zst)
[[ ${#pkg[@]} == 1 ]]
pacman -Qp "${pkg[0]}" >/dev/null
mv "${pkg[0]}" "/packages/pax-$version-$arch.pkg.tar.zst"
cp "/work/$deb" /packages/
echo "Packaged Pax $version for $arch"
