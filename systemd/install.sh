#!/usr/bin/env bash
# 安装 / 重装 / 卸载 proxyctl 的 systemd --user 定时任务（Linux）。
#
# 用法：
#   bash systemd/install.sh            # 渲染并启用全部任务（可重复执行）
#   bash systemd/install.sh status     # 查看启用状态与路径是否匹配当前安装目录
#   bash systemd/install.sh uninstall  # 全部停用并删除生成的 unit 文件
#
# 说明：systemd/ 下的 *.service / *.timer 是模板，__ROOT__ 与 __PYTHON__ 是占位符；
# 本脚本按实际安装目录渲染到 ~/.config/systemd/user 再启用。目录搬家后重跑一次即可，
# 不要手改 ~/.config/systemd/user 里的副本。
#
# 全部用 --user 模式：不需要 root，也不需要给系统装东西。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
CMD="${1:-install}"

# 模板清单：模板目录里有什么就装什么，新增 unit 不用改脚本。
templates() {
  for f in "$ROOT"/systemd/*.service "$ROOT"/systemd/*.timer; do
    [ -f "$f" ] || continue
    printf '%s\n' "$f"
  done
}

# 探测 python3：模板里用 __PYTHON__ 占位，避免硬编码 /opt/homebrew 或 /usr/bin。
# 顺序：$PYTHON → PATH 里的 python3 → 常见安装位置。和 launchd/install.sh 保持一致。
detect_python() {
  if [ -n "${PYTHON:-}" ] && [ -x "$PYTHON" ]; then
    echo "$PYTHON"
    return 0
  fi
  if command -v python3 >/dev/null 2>&1; then
    command -v python3
    return 0
  fi
  for p in /usr/local/bin/python3 /usr/bin/python3 /opt/homebrew/bin/python3; do
    if [ -x "$p" ]; then
      echo "$p"
      return 0
    fi
  done
  return 1
}

# systemd 不存在 / 用户实例没起来时要明确报错，别让用户对着一堆 "command not found" 猜。
require_systemd() {
  if ! command -v systemctl >/dev/null 2>&1; then
    echo "✘ 本机没有 systemctl：这不是 systemd 系统（macOS 请用 launchd/install.sh）"
    exit 1
  fi
  if ! systemctl --user show-environment >/dev/null 2>&1; then
    echo "✘ systemd --user 实例连不上（当前会话不是登录会话？）"
    echo "  在服务器/SSH 场景下先开 linger，让用户实例常驻："
    echo "    sudo loginctl enable-linger $USER"
    echo "  然后重新登录（或 systemctl --user start default.target）再跑本脚本。"
    exit 1
  fi
}

PYTHON_BIN="$(detect_python || true)"
[ -n "$PYTHON_BIN" ] || { echo "✘ 找不到 python3（设 PYTHON=/path/to/python3 再试）"; exit 1; }

render() { sed -e "s|__ROOT__|$ROOT|g" -e "s|__PYTHON__|$PYTHON_BIN|g" "$1"; }

# 带 .timer 的服务由 timer 触发，不要单独 enable 服务本体。
has_timer() {
  [ -f "$ROOT/systemd/$(basename "${1%.service}").timer" ]
}

case "$CMD" in
  install)
    require_systemd
    [ -x "$ROOT/proxyctl" ] || { echo "✘ 找不到 $ROOT/proxyctl，安装目录不完整"; exit 1; }
    mkdir -p "$UNIT_DIR"
    rendered=""
    for src in $(templates); do
      name="$(basename "$src")"
      render "$src" > "$UNIT_DIR/$name"
      echo "✔ $name → $UNIT_DIR/$name"
      rendered="$rendered $name"
    done
    systemctl --user daemon-reload
    # 先 enable 再 start：enable --now 在 unit 已 active 时不会重跑，
    # 所以 upgrade 场景下额外 restart 一次 timer，保证新配置生效。
    for name in $rendered; do
      case "$name" in
        *.timer)
          systemctl --user enable "$name" >/dev/null
          systemctl --user restart "$name" >/dev/null
          ;;
        *.service)
          if has_timer "$name"; then
            continue          # 由 timer 驱动
          fi
          systemctl --user enable "$name" >/dev/null
          systemctl --user restart "$name" >/dev/null 2>&1 || true
          ;;
      esac
    done
    echo
    systemctl --user list-timers --all --no-pager 2>/dev/null | grep -i "proxyctl" || echo "  (没有活动的 proxyctl timer)"
    ;;
  uninstall)
    if command -v systemctl >/dev/null 2>&1 && systemctl --user show-environment >/dev/null 2>&1; then
      for src in $(templates); do
        name="$(basename "$src")"
        case "$name" in
          *.timer) systemctl --user disable --now "$name" 2>/dev/null || true ;;
        esac
      done
      for src in $(templates); do
        name="$(basename "$src")"
        case "$name" in
          *.service)
            has_timer "$name" || systemctl --user disable --now "$name" 2>/dev/null || true
            ;;
        esac
      done
      systemctl --user daemon-reload 2>/dev/null || true
    fi
    for src in $(templates); do
      name="$(basename "$src")"
      rm -f "$UNIT_DIR/$name"
      echo "✔ 已卸载 $name"
    done
    ;;
  status)
    echo "安装目录：$ROOT"
    echo "python3：  $PYTHON_BIN"
    echo "unit 目录：$UNIT_DIR"
    if command -v systemctl >/dev/null 2>&1; then
      systemctl --user list-timers --all --no-pager 2>/dev/null | grep -i "proxyctl" \
        || echo "  (systemd 中没有活动的 proxyctl timer)"
    else
      echo "  (本机没有 systemctl)"
    fi
    for src in $(templates); do
      name="$(basename "$src")"
      dst="$UNIT_DIR/$name"
      if [ ! -f "$dst" ]; then
        echo "  $name: 未安装"
      elif grep -q "__ROOT__\|__PYTHON__" "$dst"; then
        echo "  $name: 已安装，但占位符没替换干净（重跑 install）"
      elif grep -q "$ROOT" "$dst"; then
        echo "  $name: 已安装，路径匹配当前目录"
      else
        echo "  $name: 已安装，但路径不匹配当前目录（重跑 install）"
      fi
    done
    ;;
  *)
    echo "用法：bash systemd/install.sh [install|uninstall|status]"
    exit 1
    ;;
esac
