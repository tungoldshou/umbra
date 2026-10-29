#!/usr/bin/env bash
# 从设计稿重新生成应用图标与菜单栏 template 图标。
# 依赖 ImageMagick（magick）与 @tauri-apps/cli 的 `tauri icon`。
set -euo pipefail
cd "$(dirname "$0")/.."

if [ -f design/icon.svg ]; then
  magick -background none design/icon.svg -resize 1024x1024 design/icon-1024.png
fi
[ -f design/icon-1024.png ] || { echo "缺少 design/icon.svg 或 design/icon-1024.png" >&2; exit 1; }
pnpm tauri icon design/icon-1024.png

# 菜单栏图标：macOS template 只看 alpha 通道，纯黑即可自动适配深浅色。
# designer 的模板图标（纯 #000 alpha，macOS 会按 template 模式自动反色）
if [ -f design/tray-template@2x.png ]; then
  cp design/tray-template@2x.png src-tauri/icons/tray@2x.png
  cp design/tray-template.png src-tauri/icons/tray.png
elif [ -f design/tray-template.svg ]; then
  magick -background none design/tray-template.svg -resize 36x36 src-tauri/icons/tray@2x.png
  magick src-tauri/icons/tray@2x.png -resize 18x18 src-tauri/icons/tray.png
else
  magick -size 36x36 xc:none -stroke '#000000' -strokewidth 3.2 -fill none \
    -draw 'circle 18,18 18,7' -fill '#000000' -stroke none -draw 'circle 18,18 18,12' \
    src-tauri/icons/tray@2x.png
  magick src-tauri/icons/tray@2x.png -resize 18x18 src-tauri/icons/tray.png
fi
echo "图标已更新：src-tauri/icons/"
