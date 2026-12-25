#!/usr/bin/env bash
# Download static ffmpeg + ffprobe into src-tauri/binaries/ as Tauri sidecars,
# named <tool>-<target-triple>[.exe] as `bundle.externalBin` expects.
#
#   scripts/fetch_ffmpeg.sh                 # host target (from rustc)
#   scripts/fetch_ffmpeg.sh x86_64-apple-darwin
#
# Sources: macOS  https://ffmpeg.martin-riedl.de (static, per architecture)
#          Win/Linux https://github.com/yt-dlp/FFmpeg-Builds (static GPL builds)
# Runs on macOS, Linux and Git Bash on Windows (needs curl, tar, and unzip or 7z).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TRIPLE="${1:-$(rustc -vV | sed -n 's/^host: //p')}"
OUT="$ROOT/src-tauri/binaries"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
mkdir -p "$OUT"

fetch() { echo "==> $1"; curl -fsSL --retry 3 --retry-delay 2 -o "$2" "$1"; }

# unzip is missing from Git Bash on GitHub's Windows runners; 7-Zip is there.
extract_zip() {
  if command -v unzip >/dev/null 2>&1; then unzip -q -o "$1" -d "$2"
  else 7z x -y -bd -o"$2" "$1" >/dev/null; fi
}

case "$TRIPLE" in
  aarch64-apple-darwin|x86_64-apple-darwin)
    arch=$([[ "$TRIPLE" == aarch64* ]] && echo arm64 || echo amd64)
    for tool in ffmpeg ffprobe; do
      fetch "https://ffmpeg.martin-riedl.de/redirect/latest/macos/${arch}/release/${tool}.zip" "$WORK/$tool.zip"
      mkdir -p "$WORK/$tool" && extract_zip "$WORK/$tool.zip" "$WORK/$tool"
      install -m 755 "$WORK/$tool/$tool" "$OUT/$tool-$TRIPLE"
    done
    ;;
  x86_64-unknown-linux-gnu)
    fetch "https://github.com/yt-dlp/FFmpeg-Builds/releases/latest/download/ffmpeg-master-latest-linux64-gpl.tar.xz" "$WORK/ff.tar.xz"
    tar -xJf "$WORK/ff.tar.xz" -C "$WORK"
    for tool in ffmpeg ffprobe; do
      install -m 755 "$(find "$WORK" -type f -path "*/bin/$tool" | head -n1)" "$OUT/$tool-$TRIPLE"
    done
    ;;
  x86_64-pc-windows-msvc)
    fetch "https://github.com/yt-dlp/FFmpeg-Builds/releases/latest/download/ffmpeg-master-latest-win64-gpl.zip" "$WORK/ff.zip"
    extract_zip "$WORK/ff.zip" "$WORK"
    for tool in ffmpeg ffprobe; do
      cp "$(find "$WORK" -type f -path "*/bin/$tool.exe" | head -n1)" "$OUT/$tool-$TRIPLE.exe"
    done
    ;;
  *)
    echo "No static ffmpeg source configured for $TRIPLE" >&2
    exit 1
    ;;
esac

# macOS: a downloaded binary carries quarantine attributes; clear them so the
# bundler (and Gatekeeper on dev machines) accepts it.
if [[ "$(uname)" == Darwin ]]; then xattr -c "$OUT"/ff*-"$TRIPLE" 2>/dev/null || true; fi

for tool in ffmpeg ffprobe; do
  bin="$OUT/$tool-$TRIPLE"; [[ -f "$bin" ]] || bin="$bin.exe"
  "$bin" -hide_banner -version | head -n1
done
