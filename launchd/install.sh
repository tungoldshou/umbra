#!/usr/bin/env bash
# 安装 / 重装 / 卸载 proxyctl 的 launchd 守护任务。
#
# 用法：
#   bash launchd/install.sh            # 渲染并加载全部任务（可重复执行）
#   bash launchd/install.sh status     # 查看加载状态与路径是否匹配当前仓库
#   bash launchd/install.sh uninstall  # 全部卸载并删除生成的 plist
#
# 说明：launchd/ 下的 *.plist 是模板，__ROOT__ 与 __PYTHON__ 是占位符；本脚本按仓库实际位置渲染到
# ~/Library/LaunchAgents 再加载。仓库搬家后重跑一次即可，不要手改 ~/Library 里的副本。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LAUNCH_DIR="$HOME/Library/LaunchAgents"
DOMAIN="gui/$(id -u)"
CMD="${1:-install}"

# 注意：com.zc.proxyctl.autostart 不在这里装 —— 它对应 `proxyctl agent install`，
# 属于"开机自动拉起内核"的可选项，由用户显式决定；本脚本只装常驻的维护任务。
#
# com.zc.proxyctl.helper 也必须跳过：它是 root LaunchDaemon（/Library/LaunchDaemons，
# 0660 root:staff 的 socket），只能由 `sudo proxyctl helper install` 装到系统域。
# 装进 ~/Library/LaunchAgents 会因为不是 root 而反复启动失败。
templates=()
for f in "$ROOT"/launchd/com.zc.proxyctl.*.plist; do
  case "$(basename "$f")" in
    com.zc.proxyctl.autostart.plist) continue ;;
    com.zc.proxyctl.helper.plist) continue ;;
  esac
  templates+=("$f")
done

# 探测 python3：模板里用 __PYTHON__ 占位，避免硬编码 /opt/homebrew（Intel Mac 与
# 没装 homebrew 的机器会挂）。顺序：$PYTHON → PATH 里的 python3 → 常见安装位置。
detect_python() {
  if [ -n "${PYTHON:-}" ] && [ -x "$PYTHON" ]; then
    echo "$PYTHON"
    return 0
  fi
  if command -v python3 >/dev/null 2>&1; then
    command -v python3
    return 0
  fi
  for p in /opt/homebrew/bin/python3 /usr/local/bin/python3 /usr/bin/python3; do
    if [ -x "$p" ]; then
      echo "$p"
      return 0
    fi
  done
  return 1
}

PYTHON_BIN="$(detect_python || true)"
[ -n "$PYTHON_BIN" ] || { echo "✘ 找不到 python3（设 PYTHON=/path/to/python3 再试）"; exit 1; }

render() { sed -e "s|__ROOT__|$ROOT|g" -e "s|__PYTHON__|$PYTHON_BIN|g" "$1"; }

case "$CMD" in
  install)
    [ -x "$ROOT/proxyctl" ] || { echo "✘ 找不到 $ROOT/proxyctl，仓库不完整"; exit 1; }
    mkdir -p "$LAUNCH_DIR"
    for src in "${templates[@]}"; do
      name="$(basename "$src")"
      label="${name%.plist}"
      dst="$LAUNCH_DIR/$name"
      render "$src" > "$dst"
      plutil -lint "$dst" >/dev/null
      launchctl bootout "$DOMAIN/$label" 2>/dev/null || true   # 未加载时 bootout 会报错，忽略
      launchctl bootstrap "$DOMAIN" "$dst"
      echo "✔ $label → $dst"
    done
    echo
    launchctl list | grep -i "proxyctl" || echo "  (launchd 列表为空)"
    ;;
  uninstall)
    for src in "${templates[@]}"; do
      name="$(basename "$src")"
      label="${name%.plist}"
      launchctl bootout "$DOMAIN/$label" 2>/dev/null || true
      rm -f "$LAUNCH_DIR/$name"
      echo "✔ 已卸载 $label"
    done
    ;;
  status)
    echo "仓库根目录：$ROOT"
    launchctl list | grep -i "proxyctl" || echo "  (launchd 中没有 proxyctl 任务)"
    for src in "${templates[@]}"; do
      name="$(basename "$src")"
      dst="$LAUNCH_DIR/$name"
      if [ ! -f "$dst" ]; then
        echo "  $name: 未安装"
      elif grep -q "$ROOT" "$dst" && ! grep -q "__ROOT__" "$dst"; then
        echo "  $name: 已安装，路径匹配当前仓库"
      else
        echo "  $name: 已安装，但路径不匹配当前仓库（重跑 install）"
      fi
    done
    ;;
  *)
    echo "用法：bash launchd/install.sh [install|uninstall|status]"
    exit 1
    ;;
esac
