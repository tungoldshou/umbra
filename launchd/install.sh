#!/usr/bin/env bash
# 安装 / 重装 / 卸载 umbra 的 launchd 常驻维护任务（不含 autostart / helper）。
# com.zc.umbra.autostart 由 `umbra agent install` 管理；com.zc.umbra.helper 是 root
# LaunchDaemon，由 `sudo umbra helper install` 管理。
#
# 用法：
#   bash launchd/install.sh            # 渲染并加载常驻维护任务（不含 autostart / helper，可重复执行）
#   bash launchd/install.sh status     # 查看加载状态与路径是否匹配当前仓库
#   bash launchd/install.sh uninstall  # 卸载本脚本管理的任务并删除生成的 plist
#
# 说明：launchd/ 下的 *.plist 是模板，__ROOT__ 是唯一的占位符；本脚本按仓库实际位置渲染到
# ~/Library/LaunchAgents 再加载。仓库搬家后重跑一次即可，不要手改 ~/Library 里的副本。
# 所有任务都直接调用原生二进制 __ROOT__/umbra 及其内置子命令，不依赖 Python。
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LAUNCH_DIR="$HOME/Library/LaunchAgents"
DOMAIN="gui/$(id -u)"
CMD="${1:-install}"

# 注意：com.zc.umbra.autostart 不在这里装 —— 它对应 `umbra agent install`，
# 属于"开机自动拉起内核"的可选项，由用户显式决定；本脚本只装常驻的维护任务。
#
# com.zc.umbra.helper 也必须跳过：它是 root LaunchDaemon（/Library/LaunchDaemons，
# 0660 root:staff 的 socket），只能由 `sudo umbra helper install` 装到系统域。
# 装进 ~/Library/LaunchAgents 会因为不是 root 而反复启动失败。
templates=()
for f in "$ROOT"/launchd/com.zc.umbra.*.plist; do
  case "$(basename "$f")" in
    com.zc.umbra.autostart.plist) continue ;;
    com.zc.umbra.helper.plist) continue ;;
  esac
  templates+=("$f")
done

legacy_labels=(
  com.zc.proxyctl.autostart
  com.zc.proxyctl.monitor
  com.zc.proxyctl.monitor-speed
  com.zc.proxyctl.repair
  com.zc.proxyctl.stats
  com.zc.proxyctl.update
  com.zc.proxyctl.watchdog
  com.local.proxyctl
)

render() { sed -e "s|__ROOT__|$ROOT|g" "$1"; }

case "$CMD" in
  install)
    [ -x "$ROOT/umbra" ] || { echo "✘ 找不到 $ROOT/umbra，仓库不完整"; exit 1; }
    mkdir -p "$LAUNCH_DIR"
    for label in "${legacy_labels[@]}"; do
      if [ -f "$LAUNCH_DIR/$label.plist" ] || launchctl print "$DOMAIN/$label" >/dev/null 2>&1; then
        launchctl bootout "$DOMAIN/$label" 2>/dev/null || true
        rm -f "$LAUNCH_DIR/$label.plist"
        echo "✔ 已清理旧任务 $label"
      fi
    done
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
    launchctl list | grep -i "umbra" || echo "  (launchd 列表为空)"
    if [ -f /Library/LaunchDaemons/com.zc.proxyctl.helper.plist ]; then
      echo
      echo "! 检测到旧版特权助手 com.zc.proxyctl.helper，请清理后重装新助手："
      echo "    sudo launchctl bootout system/com.zc.proxyctl.helper 2>/dev/null || true"
      echo "    sudo rm -f /Library/LaunchDaemons/com.zc.proxyctl.helper.plist"
      echo "    sudo rm -rf /opt/proxyctl-helper /var/db/proxyctl"
      echo "    sudo rm -f /var/run/proxyctl-helper.sock /var/run/proxyctl-helper.lock /var/log/proxyctl-helper.log"
      echo "    sudo $ROOT/umbra helper install"
    fi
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
    launchctl list | grep -i "umbra" || echo "  (launchd 中没有 umbra 任务)"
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
