#!/usr/bin/env bash
# Baut ein minimales FFmpeg (ffmpeg.exe, ffprobe.exe) mit genau dem, was Clipr aufruft.
# Alles darin ist LGPL; der volle GPL-Build mit allen Codecs ist rund zehnmal so groß.
#
# Nutzung: scripts/build-ffmpeg.sh <Ausgabeordner>
#   Linux (CI):              CROSS=x86_64-w64-mingw32- scripts/build-ffmpeg.sh dist/ffmpeg
#   Windows (Git Bash):      PATH mit MinGW (gcc, mingw32-make, pkgconf), dann scripts/build-ffmpeg.sh dist/ffmpeg
#
# Was Clipr braucht (src/main.rs: start_recorder, save_clip; src/player.rs: probe, start):
#   Aufnahme  lavfi + ddagrab (D3D11, Bilder kommen als wrapped_avframe) -> hevc_nvenc, Ton f32le über stdin -> aac, segment/mpegts
#   Speichern concat-Demuxer über die .ts-Segmente, -c copy -> mp4
#   Player    hevc dekodieren (d3d11va/dxva2), scale + fps -> rawvideo rgba, Ton -> f32le
#   ffprobe   Breite, Höhe, Dauer als JSON
set -euo pipefail

FFMPEG_VERSION=n9.1
NVHEADERS_VERSION=n12.1.14.1 # NVENC-API 12.1: läuft ab NVIDIA-Treiber 531

OUT=$(realpath -m "${1:?Ausgabeordner fehlt}")
WORK=${WORK:-$PWD/target/ffmpeg-build}
PREFIX=$WORK/prefix
MAKE=${MAKE:-$(command -v make || command -v mingw32-make)}
PKG_CONFIG=${PKG_CONFIG:-$(command -v ${CROSS:-}pkg-config || command -v pkg-config || command -v pkgconf)}
mkdir -p "$WORK/tmp" "$OUT"
export TMPDIR="$WORK/tmp" # unter Git Bash zeigt TEMP auf einen Windows-Pfad, den configure nicht versteht
cd "$WORK"

fetch() { # url zielordner
    [ -d "$2" ] && return
    mkdir -p "$2.tmp"
    curl -fsSL "$1" | tar xz -C "$2.tmp" --strip-components=1
    mv "$2.tmp" "$2"
}
fetch "https://github.com/FFmpeg/nv-codec-headers/archive/refs/tags/$NVHEADERS_VERSION.tar.gz" nv-codec-headers
fetch "https://github.com/FFmpeg/FFmpeg/archive/refs/tags/$FFMPEG_VERSION.tar.gz" ffmpeg

"$MAKE" -C nv-codec-headers install PREFIX="$PREFIX" >/dev/null

cross=()
if [ -n "${CROSS:-}" ]; then
    cross=(--cross-prefix="$CROSS" --target-os=mingw32 --arch=x86_64)
fi

cd ffmpeg
# Ohne diese Datei liest FFmpeg die Version per git aus dem umgebenden Repo (also aus Clipr).
echo "${FFMPEG_VERSION#n}" > FF_VERSION
PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig" ./configure \
    --prefix="$PREFIX" "${cross[@]}" \
    --pkg-config="$PKG_CONFIG" --pkg-config-flags=--static \
    --extra-ldflags=-static \
    --disable-everything --disable-autodetect --disable-doc --disable-debug \
    --disable-network --disable-ffplay \
    --enable-static --disable-shared --enable-w32threads \
    --enable-d3d11va --enable-dxva2 --enable-ffnvcodec --enable-nvenc \
    --enable-indev=lavfi \
    --enable-filter=ddagrab,scale,fps,format,null,anull,aresample,aformat \
    --enable-encoder=hevc_nvenc,aac,rawvideo,pcm_f32le \
    --enable-decoder=hevc,aac,pcm_f32le,wrapped_avframe \
    --enable-hwaccel=hevc_d3d11va,hevc_d3d11va2,hevc_dxva2 \
    --enable-parser=hevc,aac \
    --enable-bsf=aac_adtstoasc,extract_extradata,hevc_mp4toannexb \
    --enable-demuxer=pcm_f32le,concat,mpegts,mov \
    --enable-muxer=segment,mpegts,mp4,rawvideo,pcm_f32le \
    --enable-protocol=file,pipe \
    || { tail -n 30 ffbuild/config.log; exit 1; }

"$MAKE" -j"$(nproc 2>/dev/null || echo 4)"
cp ffmpeg.exe ffprobe.exe "$OUT/"
cp COPYING.LGPLv2.1 "$OUT/FFMPEG-LICENSE.txt"
echo "FFmpeg $FFMPEG_VERSION (minimal LGPL build for Clipr). Source: https://github.com/FFmpeg/FFmpeg/tree/$FFMPEG_VERSION, configuration: scripts/build-ffmpeg.sh in the Clipr repository" \
    > "$OUT/FFMPEG-SOURCE.txt"
ls -l "$OUT"
