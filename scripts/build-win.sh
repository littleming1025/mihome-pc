#!/bin/sh
# 交叉编译 Windows x86_64 release 并打包 zip
set -e
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$HOME/mingwshim/bin:$PATH"
cargo build --release --target x86_64-pc-windows-gnu
mkdir -p dist
cp -f target/x86_64-pc-windows-gnu/release/mijia-mac.exe dist/米家.exe
cp -f dist/ffmpeg/ffmpeg-win.exe dist/ffmpeg.exe
cd dist
rm -f 米家-windows-x86_64.zip
zip -q -r 米家-windows-x86_64.zip 米家.exe ffmpeg.exe
echo ">> 完成：$(pwd)/米家-windows-x86_64.zip"