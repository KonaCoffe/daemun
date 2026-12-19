#!/usr/bin/env bash
# Builds a release zip for Windows (docs/DESIGN.md §14):
#   dist/daemun-<version>-<arch>-windows.zip   every workspace binary (.exe), LICENSE, THIRDPARTY.md
#   dist/daemun-<version>-<arch>-windows.sha256  the zip and each exe (for `daemun service update --sha256`)
#
#   packaging/scripts/package.sh [--target <triple>] [--tag vX.Y.Z] [--out <dir>]
#
#   --target  Rust target, default x86_64-pc-windows-msvc (the release target). On macOS or
#             Linux, x86_64-pc-windows-gnu cross-builds with mingw-w64 for testing.
#   --tag     The release tag. It must be v<workspace version>, and a release version has no
#             pre-release part (§14.1). Without --tag this is a test build and any version goes.
#   --out     Output folder, default dist/.
#
# Signing: set DAEMUN_SIGN_CMD to a command that signs one file in place; it runs once per exe
# with the path as its last argument, before hashing and zipping, e.g.
#   DAEMUN_SIGN_CMD='signtool sign /fd SHA256 /tr http://timestamp.digicert.com /td SHA256 /f cert.pfx /p "$PFX_PASSWORD"'
# Unset, the exes ship unsigned and the script says so.
#
# Needs: cargo, node/npm, cargo-about; zip, 7z or PowerShell for the archive.

set -euo pipefail
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
target="x86_64-pc-windows-msvc"
tag=""
out="$root/dist"
while [ $# -gt 0 ]; do
  case "$1" in
    --target) target="$2"; shift 2 ;;
    --tag) tag="$2"; shift 2 ;;
    --out) out="$2"; shift 2 ;;
    -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
case "$target" in
  *-windows-*) ;;
  *) echo "only Windows targets are packaged, not $target" >&2; exit 2 ;;
esac

# The workspace version and the names of all binaries, from cargo itself, so a new crate with a
# [[bin]] (daemun-agent, say) is packaged without editing this script.
meta="$(cargo metadata --no-deps --format-version 1 --manifest-path "$root/Cargo.toml")"
read_meta() { node -e "let s='';process.stdin.on('data',d=>s+=d).on('end',()=>{const m=JSON.parse(s);$1})" <<<"$meta"; }
version="$(read_meta 'console.log(m.packages.find(p=>p.name==="daemun").version)')"
# daemun-setup is not one of them: it carries the MSI and is built by installer.sh.
bins="$(read_meta 'const w=new Set(m.workspace_members);for(const p of m.packages)if(w.has(p.id)&&p.name!=="daemun-setup")for(const t of p.targets)if(t.kind.includes("bin"))console.log(t.name)')"

# Version rule (§14.1).
if [ -n "$tag" ]; then
  if [ "$tag" != "v$version" ]; then
    echo "tag $tag does not match the workspace version $version (Cargo.toml [workspace.package])" >&2
    exit 1
  fi
  case "$version" in
    *-*) echo "a release version has no pre-release part: $version" >&2; exit 1 ;;
  esac
  if [ -n "$(git -C "$root" status --porcelain)" ]; then
    echo "the working tree has changes; a release is built from a clean checkout" >&2
    exit 1
  fi
else
  echo "test build of $version (no --tag)"
fi

arch="${target%%-*}"
name="daemun-$version-$arch-windows"
stage="$out/$name"
rm -rf "$stage" "$out/$name.zip"
mkdir -p "$stage"

echo "== web console"
(cd "$root/web" && npm ci --no-audit --no-fund && npm run build)

echo "== cargo build --release --target $target"
(cd "$root" && cargo build --release --locked --workspace --exclude daemun-setup --bins --target "$target")

for bin in $bins; do
  cp "$root/target/$target/release/$bin.exe" "$stage/"
done

if [ -n "${DAEMUN_SIGN_CMD:-}" ]; then
  for bin in $bins; do
    echo "== signing $bin.exe"
    bash -c "$DAEMUN_SIGN_CMD \"\$1\"" sign "$stage/$bin.exe"
  done
else
  echo "warning: DAEMUN_SIGN_CMD is not set; the executables are NOT signed" >&2
fi

echo "== third-party notices"
"$root/packaging/scripts/thirdparty.sh" "$stage/THIRDPARTY.md"
cp "$root/LICENSE" "$stage/LICENSE"

echo "== archive"
zip_path="$out/$name.zip"
if command -v zip >/dev/null; then
  (cd "$out" && zip -qr -X "$name.zip" "$name")
elif command -v 7z >/dev/null; then
  (cd "$out" && 7z a -tzip -bso0 "$name.zip" "$name")
else
  (cd "$out" && powershell -NoProfile -Command "Compress-Archive -Path '$name' -DestinationPath '$name.zip'")
fi

sha256() {
  if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}
(
  cd "$out"
  sha256 "$name.zip"
  for bin in $bins; do sha256 "$name/$bin.exe"; done
) > "$out/$name.sha256"

echo
echo "built $zip_path"
cat "$out/$name.sha256"
