#!/usr/bin/env bash
# 构建 Release .app → 安装到 ~/Applications → ad-hoc 重签 → 启动。
# 为什么重签：tauri 产出的包带的是临时签名，复制到别处后 Gatekeeper 会重新校验；
# ad-hoc 重签让本机自用稳定（不做公证，也不分发）。
set -euo pipefail
cd "$(dirname "$0")/.."

pnpm install
pnpm build
pnpm tauri build

SRC="src-tauri/target/release/bundle/macos/Umbra.app"
DEST="$HOME/Applications/Umbra.app"
[ -d "$SRC" ] || { echo "找不到构建产物：$SRC" >&2; exit 1; }

mkdir -p "$HOME/Applications"
rm -rf "$DEST"
cp -R "$SRC" "$DEST"
codesign --force --deep --sign - "$DEST" >/dev/null
xattr -dr com.apple.quarantine "$DEST" 2>/dev/null || true

echo "已安装：$DEST（Umbra）"
open "$DEST"
