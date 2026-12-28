#!/usr/bin/env bash
# proxyctl → Umbra 一次性迁移：先卸载所有旧的 root helper 与用户级 launchd 任务，再安装新的。
# 用法：bash migrate-to-umbra.sh   （以登录用户运行，不要加 sudo；需要管理员密码）
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
UID_NUM="$(id -u)"
DOMAIN="gui/$UID_NUM"
STAMP="$(date +%Y%m%d-%H%M%S)"
BACKUP="$ROOT/backups/umbra-migrate-$STAMP"
OLD_LABELS=(autostart monitor monitor-speed repair stats update watchdog)

if [ "$UID_NUM" -eq 0 ]; then
  echo "✘ 请以登录用户运行，不要用 sudo bash（脚本内部会按需调用 sudo）" >&2
  exit 1
fi
if [ ! -x "$ROOT/umbra" ]; then
  echo "✘ 找不到 $ROOT/umbra，先构建并复制到仓库根目录" >&2
  exit 1
fi

say() { printf '%s\n' "$*"; }

# 0. 先拿到 sudo 授权，避免卸载旧助手后中途卡住
sudo -v

# 1. 退出旧客户端（bundle id 还是旧的），防止它继续写旧设置目录
pkill -f "$HOME/Applications/Umbra.app/Contents/MacOS/" >/dev/null 2>&1 || true

# 2. 卸载旧的用户级 launchd 任务（先 bootout，再删 plist）
mkdir -p "$BACKUP/launchagents"
for name in "${OLD_LABELS[@]}"; do
  label="com.zc.proxyctl.$name"
  launchctl bootout "$DOMAIN/$label" >/dev/null 2>&1 || true
  if [ -f "$HOME/Library/LaunchAgents/$label.plist" ]; then
    cp "$HOME/Library/LaunchAgents/$label.plist" "$BACKUP/launchagents/"
    rm -f "$HOME/Library/LaunchAgents/$label.plist"
  fi
done
launchctl bootout "$DOMAIN/com.local.proxyctl" >/dev/null 2>&1 || true
rm -f "$HOME/Library/LaunchAgents/com.local.proxyctl.plist"
say "✔ 已卸载旧 launchd 任务"

# 3. 卸载旧的 root helper 并清理旧路径，再装新的
sudo launchctl bootout system/com.zc.proxyctl.helper >/dev/null 2>&1 || true
sudo rm -f /Library/LaunchDaemons/com.zc.proxyctl.helper.plist
sudo rm -rf /opt/proxyctl-helper
sudo rm -f /var/run/proxyctl-helper.sock /var/run/proxyctl-helper.lock /var/log/proxyctl-helper.log
sudo rm -rf /var/db/proxyctl
sudo "$ROOT/umbra" helper install
say "✔ 已安装新的 root helper"

# 4. 迁移客户端设置目录
OLD_CFG="$HOME/Library/Application Support/ProxyCtl"
NEW_CFG="$HOME/Library/Application Support/Umbra"
if [ -d "$OLD_CFG" ]; then
  if [ ! -d "$NEW_CFG" ]; then
    mv "$OLD_CFG" "$NEW_CFG"
  else
    [ -f "$NEW_CFG/settings.json" ] || cp "$OLD_CFG/settings.json" "$NEW_CFG/settings.json" 2>/dev/null || true
    rm -rf "$OLD_CFG"
  fi
  say "✔ 已迁移设置目录"
fi

# 5. 备份旧二进制
if [ -f "$ROOT/proxyctl" ]; then
  mkdir -p "$BACKUP"
  mv "$ROOT/proxyctl" "$BACKUP/proxyctl"
  say "✔ 旧二进制已备份到 $BACKUP/proxyctl"
fi

# 6. 安装新的用户级 launchd 任务
bash "$ROOT/launchd/install.sh" install

# 7. 用新 helper 重启内核，加载新规则（TUN 模式）
if grep -q '"type": "tun"' "$ROOT/runtime/config.json" 2>/dev/null; then
  PID_FILE="$ROOT/runtime/sing-box.pid"
  if [ -f "$PID_FILE" ] && ps -p "$(cat "$PID_FILE")" >/dev/null 2>&1; then
    CMD=restart
  else
    CMD=up
  fi
  say "… 通过新 helper 执行 $CMD --tun"
  perl -MIO::Socket::UNIX -e '
    my ($sock, $cmd) = @ARGV;
    my $s = IO::Socket::UNIX->new(Type => SOCK_STREAM, Peer => $sock) or die "连接 $sock 失败：$!\n";
    print $s "{\"v\":1,\"cmd\":\"$cmd\",\"args\":[\"--tun\"]}\n";
    local $/; my $r = <$s>;
    print $r // "";
    exit(($r // "") =~ /"ok":true/ ? 0 : 1);
  ' /var/run/umbra-helper.sock "$CMD" || say "! 内核重启失败，watchdog 会在下次巡检时尝试拉起（每 2 小时）"
fi

say
say "迁移完成："
"$ROOT/umbra" status 2>/dev/null | head -8 || true
