#!/usr/bin/env bash
# Builds the Windows installers from what package.sh staged (docs/DESIGN.md §14.3):
#   dist/daemun-<version>-<arch>-windows.msi          the MSI (cargo-wix, crates/daemun/wix/main.wxs)
#   dist/daemun-<version>-<arch>-windows-setup.exe    setup screens in Korean/English, carrying the MSI
# and adds their SHA-256 to dist/daemun-<version>-<arch>-windows.sha256.
#
#   packaging/scripts/installer.sh [--target <triple>] [--out <dir>]
#
# Run it after package.sh with the same --target and --out: the MSI carries the exes of the zip
# (signed there when DAEMUN_SIGN_CMD is set), and the MSI and setup.exe are signed the same way.
#
# Needs, on Windows: cargo-wix (cargo install cargo-wix --version 0.3.9 --locked) and WiX
# Toolset v3 (the 3.14.1 binaries zip; WIX names the folder whose bin\ holds candle.exe).

set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
target="x86_64-pc-windows-msvc"
out="$root/dist"
while [ $# -gt 0 ]; do
  case "$1" in
    --target) target="$2"; shift 2 ;;
    --out) out="$2"; shift 2 ;;
    -h|--help) sed -n '2,15p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

meta="$(cargo metadata --no-deps --format-version 1 --manifest-path "$root/Cargo.toml")"
version="$(node -e "let s='';process.stdin.on('data',d=>s+=d).on('end',()=>console.log(JSON.parse(s).packages.find(p=>p.name==='daemun').version))" <<<"$meta")"
arch="${target%%-*}"
name="daemun-$version-$arch-windows"
stage="$out/$name"
if [ ! -f "$stage/daemun.exe" ]; then
  echo "$stage/daemun.exe is missing: run packaging/scripts/package.sh --target $target first" >&2
  exit 1
fi

sign() {
  if [ -n "${DAEMUN_SIGN_CMD:-}" ]; then
    echo "== signing $(basename "$1")"
    bash -c "$DAEMUN_SIGN_CMD \"\$1\"" sign "$1"
  fi
}

# The MSI takes its files from cargo's output folder: put the zip's (maybe signed) exes there.
bin_dir="$root/target/$target/release"
cp "$stage/daemun.exe" "$stage/daemun-agent.exe" "$bin_dir/"

echo "== msi"
msi="$out/$name.msi"
(cd "$root" && cargo wix -p daemun --no-build --nocapture --target "$target" -o "$msi")
sign "$msi"

echo "== setup.exe"
(cd "$root" && DAEMUN_MSI="$msi" cargo build --release --locked -p daemun-setup --target "$target")
setup="$out/$name-setup.exe"
cp "$bin_dir/daemun-setup.exe" "$setup"
sign "$setup"
if [ -z "${DAEMUN_SIGN_CMD:-}" ]; then
  echo "warning: DAEMUN_SIGN_CMD is not set; the installers are NOT signed" >&2
fi

sha256() {
  if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}
(cd "$out" && sha256 "$name.msi" "$name-setup.exe") >> "$out/$name.sha256"

echo
echo "built $msi"
echo "built $setup"
