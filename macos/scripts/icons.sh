#!/usr/bin/env bash
# 从设计稿重新生成应用图标与菜单栏 template 图标。
#   design/icon.svg            → design/icon-1024.png → src-tauri/icons/*（含 icon.icns）
#   design/tray-template*.png  → src-tauri/icons/tray.png / tray@2x.png
#
# 渲染器有讲究，别改回去：本机 ImageMagick 的 SVG delegate 指向 `rsvg-convert`，没装时
# 它会**静默回退**到内置 MSVG 渲染器，`linearGradient` / `radialGradient` / `feDropShadow`
# 全部画成纯黑 —— 于是 1024 PNG 是个黑方块，icns 也是黑的，装出来的 App 看起来「没有图标」
# （2026-10-29 就是这么翻车的）。所以这里只用真正吃 SVG2 的渲染器，且渲染完强制做
# 「非黑校验」，黑图直接失败，绝不静默打包。
set -euo pipefail
cd "$(dirname "$0")/.."

SVG=design/icon.svg
OUT=design/icon-1024.png
PX=1024

render_svg() { # $1=svg  $2=输出 png  $3=边长 px；成功时打印用了哪个渲染器
  local svg=$1 out=$2 px=$3 chrome

  if command -v resvg >/dev/null 2>&1; then
    if resvg --width "$px" --height "$px" "$svg" "$out" >/dev/null 2>&1; then echo resvg; return; fi
  fi
  if command -v rsvg-convert >/dev/null 2>&1; then
    if rsvg-convert -w "$px" -h "$px" -o "$out" "$svg" >/dev/null 2>&1; then echo rsvg-convert; return; fi
  fi
  for chrome in \
    "${CHROME_BIN:-}" \
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" \
    "/Applications/Chromium.app/Contents/MacOS/Chromium" \
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge" \
    "$(command -v google-chrome 2>/dev/null || true)" \
    "$(command -v chromium 2>/dev/null || true)"; do
    [ -n "$chrome" ] && [ -x "$chrome" ] || continue
    # headless Chrome 直接截独立 SVG 文档：视口 = 画布 + 透明背景 = 精确 1:1，不缩放
    if "$chrome" --headless=new --disable-gpu --hide-scrollbars \
        --force-device-scale-factor=1 --default-background-color=00000000 \
        --window-size="$px,$px" --screenshot="$out" \
        "file://$(cd "$(dirname "$svg")" && pwd)/$(basename "$svg")" >/dev/null 2>&1 && [ -s "$out" ]; then
      echo chrome; return
    fi
  done
  echo "✘ 没有可用的 SVG 渲染器：请装 resvg / librsvg(rsvg-convert)，或安装 Chrome" >&2
  exit 1
}

verify_not_black() { # $1=png；渐变丢失会渲染成纯黑，这种图不能进 icns
  local png=$1 stats mean sd
  if command -v magick >/dev/null 2>&1; then
    stats=$(magick "$png" -alpha off -colorspace sRGB -format '%[fx:mean] %[fx:standard_deviation]' info:)
  elif python3 -c 'import PIL' >/dev/null 2>&1; then
    stats=$(python3 - "$png" <<'PY'
import sys
from PIL import Image, ImageStat
st = ImageStat.Stat(Image.open(sys.argv[1]).convert("RGB"))
mean = sum(st.mean) / 3 / 255
sd = sum(st.stddev) / 3 / 255
print(f"{mean:.6f} {sd:.6f}")
PY
)
  else
    echo "⚠ 跳过非黑校验（既没有 magick 也没有 Pillow）" >&2
    return 0
  fi
  read -r mean sd <<<"$stats"
  if awk -v m="$mean" -v s="$sd" 'BEGIN { exit !(m + 0 <= 0.01 || s + 0 <= 0.02) }'; then
    echo "✘ 渲染结果是黑的（mean=${mean} sd=${sd}）：SVG 渐变没被渲染，换个渲染器重来" >&2
    echo "  design/icon-1024.png 未更新" >&2
    exit 1
  fi
}

# XML 合法性先验：注释里的 `--` 会让 Chrome 渲染出「error page」，而错误页不是黑图，
# 非黑校验拦不住它，最后会拿一张错误页去生成 icns。这里先卡住。
if [ -f "$SVG" ]; then
  python3 - "$SVG" <<'PYXML'
import sys, xml.etree.ElementTree as ET
try:
    ET.parse(sys.argv[1])
except ET.ParseError as exc:
    sys.exit(f"✘ {sys.argv[1]} 不是合法 SVG/XML：{exc}")
PYXML
fi

if [ -f "$SVG" ]; then
  used=$(render_svg "$SVG" "$OUT" "$PX")
  verify_not_black "$OUT"
  echo "App 图标：${SVG} → ${OUT}（${PX}×${PX}，渲染器 ${used}）"
fi
[ -f "$OUT" ] || { echo "缺少 ${SVG} 或 ${OUT}" >&2; exit 1; }

pnpm tauri icon "$OUT"

# 这个项目只出 macOS app；`tauri icon` 顺手生成的 iOS / Android / Windows 资源不进仓库。
rm -rf src-tauri/icons/ios src-tauri/icons/android
rm -f src-tauri/icons/icon.ico src-tauri/icons/Square*Logo.png src-tauri/icons/StoreLogo.png

# 菜单栏图标：macOS template 只看 alpha 通道，纯黑即可自动适配深浅色。
if [ -f design/tray-template@2x.png ]; then
  cp design/tray-template@2x.png src-tauri/icons/tray@2x.png
  cp design/tray-template.png src-tauri/icons/tray.png
elif [ -f design/tray-template.svg ]; then
  render_svg design/tray-template.svg src-tauri/icons/tray@2x.png 36 >/dev/null
  sips -z 18 18 src-tauri/icons/tray@2x.png --out src-tauri/icons/tray.png >/dev/null
else
  echo "✘ 缺少 design/tray-template.svg / .png（菜单栏图标）" >&2
  exit 1
fi

echo "图标已更新：src-tauri/icons/"
echo "已装到 ~/Applications 的旧图标要立刻刷新："
echo "  codesign --force --deep --sign - ~/Applications/ProxyCtl.app && touch ~/Applications/ProxyCtl.app && killall Dock"
