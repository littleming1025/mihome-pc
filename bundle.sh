#!/bin/zsh
# 打包成 macOS .app 并安装到 /Applications
set -e
ROOT="$(cd "$(dirname "$0")" && pwd)"
APP="$ROOT/build/米家.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$ROOT/target/release/mijia-mac" "$APP/Contents/MacOS/MijiaApp"
cp "$ROOT/Info.plist" "$APP/Contents/Info.plist"
# 应用图标（浅蓝底米家 M）
cp "$ROOT/mijia.icns" "$APP/Contents/Resources/mijia.icns" 2>/dev/null || cp "$ROOT/dist/mijia.icns" "$APP/Contents/Resources/mijia.icns"
# 摄像头实时画面需要 ffmpeg（H.265 解码）
cp "$ROOT/dist/ffmpeg/ffmpeg-mac" "$APP/Contents/Resources/ffmpeg"
chmod +x "$APP/Contents/Resources/ffmpeg"
chmod +x "$APP/Contents/MacOS/MijiaApp"
codesign --force --sign - "$APP" 2>/dev/null || codesign --force --deep -s - "$APP"
rm -rf "/Applications/米家.app"
cp -R "$APP" "/Applications/米家.app"
codesign --force --deep -s - "/Applications/米家.app"
xattr -cr "/Applications/米家.app" 2>/dev/null || true
echo "INSTALLED: /Applications/米家.app"