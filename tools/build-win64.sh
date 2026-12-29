#!/usr/bin/env bash
# Build the optional verifier first. The recorder trusts only those exact bytes.
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc-posix
export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc-posix
target=x86_64-pc-windows-gnu
out="$CARGO_TARGET_DIR/$target/release"
cargo +1.88.0 build --locked --release --target "$target" --manifest-path verifier/Cargo.toml
FLASHBACK_VERIFIER_SHA256=$(sha256sum "$out/flashback-verify.exe" | cut -d' ' -f1)
FLASHBACK_VERIFIER_BYTES=$(stat -c %s "$out/flashback-verify.exe")
export FLASHBACK_VERIFIER_BYTES FLASHBACK_VERIFIER_SHA256
cargo +1.88.0 build --locked --release --target "$target"
mkdir -p dist
cp "$out/flashback.exe" dist/Flashback.exe
cp "$out/flashback-verify.exe" dist/FlashbackVerify.exe
python3 tools/package-win64.py
