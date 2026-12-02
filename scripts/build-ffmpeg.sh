#!/usr/bin/env bash
# Baut ein minimales FFmpeg (ffmpeg.exe, ffprobe.exe) mit genau dem, was Clipr aufruft.
# Alles darin ist LGPL; der volle GPL-Build mit allen Codecs ist rund zehnmal so groß.
#
# Nutzung: scripts/build-ffmpeg.sh <Ausgabeordner>
#   Linux (CI):              CROSS=x86_64-w64-mingw32- scripts/build-ffmpeg.sh dist/ffmpeg
#   Windows (Git Bash):      PATH mit MinGW (gcc, mingw32-make, pkgconf), dann scripts/build-ffmpeg.sh dist/ffmpeg
#
# Was Clipr braucht (src/main.rs: start_recorder, save_clip; src/player.rs: probe, start):
#   Aufnahme  lavfi + ddagrab (D3D11, Bilder kommen als wrapped_avframe), optional scale_d3d11,
#             -> hevc_nvenc (NVIDIA) / hevc_amf (AMD) / hwmap + hevc_qsv (Intel), Ton f32le über stdin -> aac, segment/mpegts
#   Speichern concat-Demuxer über die .ts-Segmente, -c copy -> mp4
#   Player    hevc dekodieren (d3d11va/dxva2), scale + fps -> rawvideo rgba, Ton -> f32le
#   ffprobe   Breite, Höhe, Dauer als JSON
set -euo pipefail

FFMPEG_VERSION=n9.1
NVHEADERS_VERSION=n12.1.14.1 # NVENC-API 12.1: läuft ab NVIDIA-Treiber 531
AMF_VERSION=v1.5.3            # nur Header; die AMF-Laufzeit bringt der AMD-Treiber mit
LIBVPL_VERSION=v2.17.0        # Intel Quick Sync (oneVPL-Dispatcher), statisch gelinkt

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
fetch "https://github.com/GPUOpen-LibrariesAndSDKs/AMF/archive/refs/tags/$AMF_VERSION.tar.gz" amf
fetch "https://github.com/intel/libvpl/archive/refs/tags/$LIBVPL_VERSION.tar.gz" libvpl

"$MAKE" -C nv-codec-headers install PREFIX="$PREFIX" >/dev/null
mkdir -p "$PREFIX/include/AMF"
cp -r amf/amf/public/include/* "$PREFIX/include/AMF/"

if [ ! -f "$PREFIX/lib/pkgconfig/vpl.pc" ]; then
    cmake_cross=()
    if [ -n "${CROSS:-}" ]; then
        cmake_cross=(-DCMAKE_SYSTEM_NAME=Windows -DCMAKE_C_COMPILER="${CROSS}gcc" -DCMAKE_CXX_COMPILER="${CROSS}g++" -DCMAKE_RC_COMPILER="${CROSS}windres")
    fi
    cmake -S libvpl -B libvpl/build -G Ninja "${cmake_cross[@]}" \
        -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$PREFIX" -DCMAKE_INSTALL_LIBDIR=lib \
        -DBUILD_SHARED_LIBS=OFF -DBUILD_TESTS=OFF -DBUILD_EXAMPLES=OFF -DINSTALL_EXAMPLES=OFF -DBUILD_TOOLS=OFF >/dev/null
    cmake --build libvpl/build >/dev/null
    cmake --install libvpl/build >/dev/null
fi

cross=()
if [ -n "${CROSS:-}" ]; then
    cross=(--cross-prefix="$CROSS" --target-os=mingw32 --arch=x86_64)
fi

cd ffmpeg
# Ohne diese Datei liest FFmpeg die Version per git aus dem umgebenden Repo (also aus Clipr).
echo "${FFMPEG_VERSION#n}" > FF_VERSION
# scale_d3d11 legt seine NV12-Ausgabe als Textur-Array an; NVIDIA-Treiber lehnen das ab (E_INVALIDARG)
# und die Aufnahme startet nicht. Mit Pool 0 bekommt jedes Bild eine eigene Textur.
sed -i 's/frames_ctx->initial_pool_size = 10;/frames_ctx->initial_pool_size = 0;/' libavfilter/vf_scale_d3d11.c
PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig" ./configure \
    --prefix="$PREFIX" "${cross[@]}" \
    --pkg-config="$PKG_CONFIG" --pkg-config-flags=--static \
    --extra-ldflags=-static --extra-libs=-lstdc++ \
    --disable-everything --disable-autodetect --disable-doc --disable-debug \
    --disable-network --disable-ffplay \
    --enable-static --disable-shared --enable-w32threads \
    --extra-cflags="-I$PREFIX/include" \
    --enable-d3d11va --enable-dxva2 --enable-ffnvcodec --enable-nvenc --enable-amf --enable-libvpl \
    --enable-indev=lavfi \
    --enable-filter=ddagrab,scale_d3d11,hwmap,scale,fps,format,null,anull,aresample,aformat \
    --enable-encoder=hevc_nvenc,hevc_amf,hevc_qsv,aac,rawvideo,pcm_f32le \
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
echo "FFmpeg $FFMPEG_VERSION (minimal LGPL build for Clipr). Source: https://github.com/FFmpeg/FFmpeg/tree/$FFMPEG_VERSION, configuration and a one-line patch to vf_scale_d3d11.c: scripts/build-ffmpeg.sh in the Clipr repository" \
    > "$OUT/FFMPEG-SOURCE.txt"
ls -l "$OUT"
