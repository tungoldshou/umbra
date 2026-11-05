#!/usr/bin/env bash
# 用无头 Chrome（CDP，真实时间）给 mock 页面截图，产出 /tmp/shots/<page>-<theme>.png（2x）。
# 用法：bash scripts/shot.sh <page> [dark|light] [宽] [高] [输出路径]
#   page: overview|nodes|connections|traffic|rules|logs|settings|panel
# 例：bash scripts/shot.sh overview light
#
# 注意：不要退回 `--screenshot --virtual-time-budget` 的老写法——虚拟时间下
# 主题 effect 与 ResizeObserver 的量测来不及提交，浅色会拍成深色、图表停在初始高度。
set -euo pipefail
cd "$(dirname "$0")/.."

PAGE="${1:-overview}"
THEME="${2:-dark}"
W="${3:-}"
H="${4:-}"

# 面板窗口只有 380×560
if [[ -z "$W" ]]; then
  if [[ "$PAGE" == "panel" ]]; then W=380; H=560; else W=1160; H=760; fi
fi

PORT="${PORT:-1420}"
OUT="${5:-/tmp/shots/${PAGE}-${THEME}.png}"
mkdir -p "$(dirname "$OUT")"

NODE_BIN="${NODE_BIN:-/Users/zc/.local-arm64/node/bin/node}"
if [[ ! -x "$NODE_BIN" ]]; then NODE_BIN="$(command -v node)"; fi

"$NODE_BIN" scripts/shot-cdp.mjs "http://localhost:${PORT}/?theme=${THEME}#/${PAGE}" "$OUT" "$W" "$H"
