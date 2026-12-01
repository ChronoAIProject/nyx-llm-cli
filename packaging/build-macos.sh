#!/usr/bin/env bash
# Run from the repository with only the checkout mounted:
# docker run --rm -v "$PWD:/work" -w /work rust:1.94.1-bookworm bash packaging/build-macos.sh
set -euo pipefail
cd "$(dirname "$0")/.."

rust_version=1.94.1
target=aarch64-apple-darwin
zig_version=0.13.0
architecture=$(uname -m)
case "$architecture" in
    aarch64) checksum=041ac42323837eb5624068acd8b00cd5777dac4cf91179e8dad7a7e90dd0c556 ;;
    x86_64) checksum=d45312e61ebcc48032b77bc4cf7fd6915c11fa16e4aad116b66c9468211230ea ;;
    *) echo "Unsupported Linux build architecture: $architecture" >&2; exit 1 ;;
esac

stage=$(mktemp -d)
output=
trap 'rm -rf "$stage"; if [[ -n "$output" ]]; then rm -f "$output"; fi' EXIT
archive="zig-linux-${architecture}-${zig_version}"
curl --fail --silent --show-error --proto '=https' --max-time 180 \
    "https://ziglang.org/download/$zig_version/$archive.tar.xz" -o "$stage/zig.tar.xz"
(cd "$stage" && printf '%s  zig.tar.xz\n' "$checksum" | sha256sum -c - && tar xf zig.tar.xz)
export NYX_ZIG="$stage/$archive/zig"
export SDKROOT="$stage/$archive/lib/libc/darwin"
export MACOSX_DEPLOYMENT_TARGET=11.0
rustup target add "$target" --toolchain "$rust_version"
rustup component add llvm-tools-preview --toolchain "$rust_version"
host=$(rustc +"$rust_version" -vV | sed -n 's/^host: //p')
llvm_bin="$(rustc +"$rust_version" --print sysroot)/lib/rustlib/$host/bin"

# cc-rs emits Clang's spelling of this target. Zig accepts its own spelling.
# Rust std requests libiconv even when no iconv symbols are used. Linking still
# requires every referenced symbol to resolve against Zig's Darwin system stubs.
cat > "$stage/mac-cc" <<'CC'
#!/usr/bin/env bash
set -eu
args=()
for arg in "$@"; do
    case "$arg" in
        --target=arm64-apple-macosx|-liconv) ;;
        *) args+=("$arg") ;;
    esac
done
exec "$NYX_ZIG" cc -target aarch64-macos.11.0.0 "${args[@]}"
CC
chmod +x "$stage/mac-cc"
export CC_aarch64_apple_darwin="$stage/mac-cc"
export AR_aarch64_apple_darwin="$llvm_bin/llvm-ar"
export CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER="$stage/mac-cc"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$stage/target}"
cargo +"$rust_version" build --locked --release --target "$target" --bin nyx-llm

binary="$CARGO_TARGET_DIR/$target/release/nyx-llm"
"$llvm_bin/llvm-readobj" --file-headers "$binary" > "$stage/header"
grep -Fxq 'Format: Mach-O arm64' "$stage/header"
grep -Fq 'FileType: Executable' "$stage/header"
grep -Fq 'MH_NOUNDEFS' "$stage/header"
"$llvm_bin/llvm-objdump" --macho --private-headers "$binary" > "$stage/loads"
grep -Eq '^ +platform macos$' "$stage/loads"
grep -Eq '^ +minos 11\.0$' "$stage/loads"
grep -Eq '^ +cmd LC_CODE_SIGNATURE$' "$stage/loads"
libraries=$("$llvm_bin/llvm-objdump" --macho --dylibs-used "$binary" | awk 'NR > 1 { print $1 }')
[[ "$libraries" == /usr/lib/libSystem.B.dylib ]]

mkdir -p dist
output=$(mktemp dist/.macos-arm64.XXXXXX)
install -m 0755 "$binary" "$output"
mv -f "$output" dist/nyx-llm-macos-arm64
output=
sha256sum dist/nyx-llm-macos-arm64

output=$(mktemp dist/.macos-zip.XXXXXX)
python3 - "$output" <<'PY'
from pathlib import Path
import stat
import sys
from zipfile import ZIP_DEFLATED, ZipFile, ZipInfo

files = {
    "nyx-llm": Path("dist/nyx-llm-macos-arm64"),
    "Nyx LLM.command": Path("packaging/Nyx LLM.command"),
}
with ZipFile(sys.argv[1], "w") as bundle:
    for name, path in files.items():
        entry = ZipInfo(name)
        entry.create_system = 3  # POSIX file permissions
        mode = path.stat().st_mode
        if not stat.S_ISREG(mode) or not mode & stat.S_IXUSR:
            raise ValueError(f"{path} is not executable")
        entry.external_attr = (stat.S_IFREG | 0o755) << 16
        bundle.writestr(entry, path.read_bytes(), compress_type=ZIP_DEFLATED)
with ZipFile(sys.argv[1]) as bundle:
    if bundle.testzip() is not None or bundle.namelist() != list(files):
        raise ValueError("macOS ZIP verification failed")
    for entry in bundle.infolist():
        if stat.S_IMODE(entry.external_attr >> 16) != 0o755:
            raise ValueError(f"missing executable mode for {entry.filename}")
PY
chmod 0644 "$output"
mv -f "$output" dist/Nyx-LLM-macOS-arm64.zip
output=
sha256sum dist/Nyx-LLM-macOS-arm64.zip
