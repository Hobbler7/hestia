#!/usr/bin/env bash
# Builds the small, static FFmpeg that Hestia links on Windows for hardware
# decoding (H.264, HEVC and AV1 through FFmpeg's D3D11VA hwaccels), with
# MSVC, so users need no FFmpeg of their own and no codec from the
# Microsoft Store: FFmpeg parses the bitstream and drives the GPU's video
# decoder through Direct3D 11, which it loads itself at run time.
#
# Usage: scripts/build-ffmpeg-windows.sh <prefix>
# Run it from bash (Git Bash or MSYS2) with GNU make on PATH and MSVC set up
# (cl.exe and link.exe first on PATH, INCLUDE and LIB set, as a Developer
# Command Prompt or vcvars64.bat leaves them). nasm on PATH adds FFmpeg's
# x86 assembly for bitstream parsing. The prefix gets include/ and
# lib/avcodec.lib and lib/avutil.lib. An existing build of the same version
# is kept.
set -euo pipefail

# The version and checksum of scripts/build-ffmpeg.sh (Linux).
FFMPEG_VERSION=9.1
FFMPEG_SHA256=1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433

prefix="$(realpath -m "${1:?usage: $0 <prefix>}")"
stamp="$prefix/.hestia-ffmpeg-windows-$FFMPEG_VERSION"
if [[ -f "$stamp" ]]; then
    exit 0
fi

# MSYS2's and Git Bash's coreutils link.exe would shadow MSVC's linker:
# put the compiler's directory first. (Without arguments MSVC's linker
# prints its banner and fails.)
cl="$(command -v cl.exe || true)"
if [[ -z "$cl" ]]; then
    echo "cl.exe not found: run from a shell where MSVC is set up (Developer PowerShell, vcvars64.bat)" >&2
    exit 1
fi
export PATH="$(dirname "$cl"):$PATH"
banner="$(link.exe 2>&1 || true)"
if [[ "$banner" != *Microsoft* ]]; then
    echo "MSVC's link.exe must come first on PATH (run from a Developer Command Prompt's environment)" >&2
    exit 1
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

archive="${HESTIA_FFMPEG_ARCHIVE:-}"
if [[ -z "$archive" ]]; then
    archive="$work/ffmpeg.tar.xz"
    curl -sSfL -o "$archive" "https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz"
fi
echo "$FFMPEG_SHA256  $archive" | sha256sum -c --quiet -
tar -xf "$archive" -C "$work"

asm=()
if ! command -v nasm >/dev/null; then
    echo "nasm not found: building FFmpeg without x86 assembly" >&2
    asm=(--disable-x86asm)
fi

cd "$work/ffmpeg-$FFMPEG_VERSION"
# -MD: the dynamic C runtime, as Rust links it. The *_d3d11va2 hwaccels are
# the ones FFmpeg's hardware device API (AV_PIX_FMT_D3D11) uses.
./configure "${asm[@]}" \
    --toolchain=msvc --arch=x86_64 --target-os=win64 \
    --prefix="$prefix" \
    --pkg-config=false \
    --extra-cflags=-MD \
    --disable-everything --disable-autodetect \
    --disable-programs --disable-doc --disable-network \
    --disable-avdevice --disable-avformat --disable-avfilter \
    --disable-swscale --disable-swresample \
    --disable-shared --enable-static \
    --enable-w32threads \
    --enable-d3d11va \
    --enable-decoder=h264,hevc,av1 \
    --enable-parser=h264,hevc,av1 \
    --enable-hwaccel=h264_d3d11va,h264_d3d11va2,hevc_d3d11va,hevc_d3d11va2,av1_d3d11va,av1_d3d11va2 \
    >/dev/null
make -s -j"$(nproc)"
make -s install
# MSVC's linker looks for NAME.lib; FFmpeg names its static libraries
# libNAME.a (or already NAME.lib, depending on the version).
for lib in avcodec avutil; do
    if [[ ! -f "$prefix/lib/$lib.lib" ]]; then
        cp "$prefix/lib/lib$lib.a" "$prefix/lib/$lib.lib"
    fi
done
# The system libraries FFmpeg needs, for build.rs to link.
grep -h '^Libs.private' "$prefix"/lib/pkgconfig/libav{codec,util}.pc >"$prefix/lib/hestia-libs-private.txt" || true
touch "$stamp"
