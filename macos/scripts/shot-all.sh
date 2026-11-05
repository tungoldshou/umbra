#!/usr/bin/env bash
# 批量截图全部页面（深/浅双主题），产出 /tmp/shots/<page>-<theme>.png。
# 用法：bash scripts/shot-all.sh [theme]   # theme 省略则双主题
set -euo pipefail
cd "$(dirname "$0")/.."
THEME="${1:-all}"
PAGES=(overview nodes connections traffic rules logs settings)
for page in "${PAGES[@]}"; do
  if [[ "$THEME" == "all" || "$THEME" == "dark" ]]; then bash scripts/shot.sh "$page" dark; fi
  if [[ "$THEME" == "all" || "$THEME" == "light" ]]; then bash scripts/shot.sh "$page" light; fi
done
if [[ "$THEME" == "all" || "$THEME" == "dark" ]]; then bash scripts/shot.sh panel dark; fi
if [[ "$THEME" == "all" || "$THEME" == "light" ]]; then bash scripts/shot.sh panel light; fi
echo "done -> /tmp/shots"
