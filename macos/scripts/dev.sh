#!/usr/bin/env bash
# 开发模式：Vite HMR + Tauri 原生窗口（需要本机已有 umbra 与 sing-box）。
set -euo pipefail
cd "$(dirname "$0")/.."
exec pnpm tauri dev
