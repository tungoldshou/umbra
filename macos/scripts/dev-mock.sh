#!/usr/bin/env bash
# 纯浏览器开发模式：不启动 Tauri、不需要内核，全部数据来自 mock。
# 打开 http://localhost:1420 即可；设计稿/截图/前端调试用这个。
set -euo pipefail
cd "$(dirname "$0")/.."
exec pnpm dev:mock
