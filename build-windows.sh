#!/bin/sh
# Cross-compiles dist/phoka.exe and its installer from Linux. The APK must be built first (see README).
# Needs: mingw-w64-gcc, rustup target add x86_64-pc-windows-gnu, nasm for fast video decoding, and nsis (AUR) for the installer.
set -e
cd "$(dirname "$0")/desktop"
command -v nasm >/dev/null || { echo "nasm is missing: sudo pacman -S nasm" >&2; exit 1; }
export CARGO_TARGET_DIR=target/win
target=x86_64-pc-windows-gnu
cargo build --release --target $target -p phoka-vcam --lib --example check
# Link the C++ runtime in, so the exe needs no extra DLLs.
libs=$(dirname "$(x86_64-w64-mingw32-gcc -print-file-name=libstdc++.a)")
CXXSTDLIB=static=stdc++ CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-L native=$libs" \
    cargo build --release --target $target -p phoka
mkdir -p ../dist
cp target/win/$target/release/phoka.exe ../dist/
cp target/win/$target/release/examples/check.exe ../dist/phoka-check.exe
cd ..
makensis -V2 -DVERSION="$(sed -n '/^version/{s/.*"\(.*\)"/\1/p;q}' desktop/phoka/Cargo.toml)" installer.nsi
