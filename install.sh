#!/usr/bin/env bash
# umbra 安装器。
#
# 用法：
#   bash install.sh                       # 装到 ~/.umbra
#   bash install.sh --prefix /opt/foo     # 自定义安装目录
#   sudo bash install.sh --system         # 装到 /opt/umbra（命令进 /usr/local/bin）
#   bash install.sh --rollback            # 回滚到上一份版本快照
#   bash install.sh --uninstall           # 卸载（删目录前会二次确认）
#   bash install.sh --dry-run             # 只打印要做什么，不动手
#
# 选项：
#   --prefix DIR   安装目录（默认 ~/.umbra；--system 时为 /opt/umbra）
#   --system       系统级安装（/opt/umbra + /usr/local/bin，需要 root）
#   --no-deps      依赖缺失只警告不退出（装完可能跑不起来）
#   --force        跳过交互确认（卸载时也跳过；仍会做安全路径校验）
#   --rollback     用 umbra snapshot restore 回到上一份快照
#   --uninstall    卸载
#   --dry-run      所有动作只打印不执行
#   --no-services  不安装定时任务（launchd/systemd），适合测试、容器或自己管服务
#
# 兼容 macOS 自带的 bash 3.2：不用关联数组 / mapfile / ${var,,}。
set -euo pipefail

if [ -z "${BASH_VERSION:-}" ]; then
  echo "✘ 请用 bash 运行：bash install.sh [选项]" >&2
  exit 1
fi

PKG_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PKG_NAME="umbra"
SELF="$(basename "${BASH_SOURCE[0]}")"

# ---- 选项 ----
PREFIX_OPT=""
SYSTEM=0
NO_DEPS=0
FORCE=0
DO_ROLLBACK=0
DO_UNINSTALL=0
DRY_RUN=0
NO_SERVICES=0

# 用法说明 = 文件开头的连续注释块（不写死行号，改注释不会错位）
usage() { awk 'NR>1 && /^#/ {sub(/^# ?/, ""); print; next} NR>1 {exit}' "$PKG_ROOT/$SELF"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --prefix)
      [ $# -ge 2 ] || { echo "✘ --prefix 需要一个目录参数" >&2; exit 1; }
      PREFIX_OPT="$2"; shift 2 ;;
    --prefix=*)
      PREFIX_OPT="${1#--prefix=}"; shift ;;
    --system)     SYSTEM=1; shift ;;
    --no-deps)    NO_DEPS=1; shift ;;
    --force|-f)   FORCE=1; shift ;;
    --rollback)   DO_ROLLBACK=1; shift ;;
    --uninstall)  DO_UNINSTALL=1; shift ;;
    --dry-run|-n) DRY_RUN=1; shift ;;
    --no-services) NO_SERVICES=1; shift ;;
    --help|-h)    usage; exit 0 ;;
    --version|-V)
      if [ -f "$PKG_ROOT/VERSION" ]; then cat "$PKG_ROOT/VERSION"
      elif [ -x "$PKG_ROOT/umbra" ]; then
        "$PKG_ROOT/umbra" --version 2>/dev/null | awk 'NF {v=$NF} END {if (v) print v}' || true
      fi
      exit 0 ;;
    *) echo "✘ 未知参数：$1（--help 看用法）" >&2; exit 1 ;;
  esac
done

if [ "$DO_ROLLBACK" = 1 ] && [ "$DO_UNINSTALL" = 1 ]; then
  echo "✘ --rollback 和 --uninstall 不能同时用" >&2
  exit 1
fi

# 运维动作（回滚/卸载）不需要安装包本身：不查 curl/tar、不校验包完整性。
# 否则一台 curl 坏掉、或者本地文件被改过的机器，连卸载都做不了。
MAINT=0
if [ "$DO_ROLLBACK" = 1 ] || [ "$DO_UNINSTALL" = 1 ]; then MAINT=1; fi

# ---- 输出 ----
C_DIM=""; C_R=""; C_OK=""; C_WARN=""; C_ERR=""
if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
  C_DIM=$'\033[2m'; C_R=$'\033[0m'; C_OK=$'\033[32m'; C_WARN=$'\033[33m'; C_ERR=$'\033[31m'
fi
step() { printf '\n%s=== %s ===%s\n' "$C_DIM" "$1" "$C_R"; }
ok()   { printf '  %s✔%s %s\n' "$C_OK" "$C_R" "$1"; }
warn() { printf '  %s!%s %s\n' "$C_WARN" "$C_R" "$1"; }
err()  { printf '  %s✘%s %s\n' "$C_ERR" "$C_R" "$1" >&2; }
info() { printf '  %s%s%s\n' "$C_DIM" "$1" "$C_R"; }
die()  { err "$1"; shift || true; for l in "$@"; do printf '    %s\n' "$l" >&2; done; exit 1; }

# 执行动作：dry-run 时只打印。描述在前，命令在后。
act() {
  desc="$1"; shift
  if [ "$DRY_RUN" = 1 ]; then
    printf '  %s[dry-run]%s %s\n' "$C_DIM" "$C_R" "$desc"
    return 0
  fi
  "$@"
}

confirm() {
  if [ "$FORCE" = 1 ]; then return 0; fi
  if [ "$DRY_RUN" = 1 ]; then return 0; fi
  printf '  %s [y/N] ' "$1"
  ans=""
  read -r ans || ans=""
  case "$ans" in
    y|Y|yes|YES|Yes) return 0 ;;
    *) return 1 ;;
  esac
}

# =========================================================================== 系统检测
step "系统检测"
OS_RAW="$(uname -s)"
case "$OS_RAW" in
  Darwin) OS="darwin"; OS_LABEL="macOS" ;;
  Linux)  OS="linux";  OS_LABEL="Linux" ;;
  *) die "不支持的系统：$OS_RAW" "umbra 只支持 macOS（完整）和 Linux（部分支持）" ;;
esac

ARCH_RAW="$(uname -m)"
case "$ARCH_RAW" in
  arm64|aarch64) ARCH="arm64" ;;
  x86_64|amd64|x64) ARCH="x86_64" ;;
  *) ARCH="$ARCH_RAW" ;;
esac

INIT_SYS="none"
if [ "$OS" = "darwin" ] && command -v launchctl >/dev/null 2>&1; then
  INIT_SYS="launchd"
elif command -v systemctl >/dev/null 2>&1; then
  INIT_SYS="systemd"
fi

# 安装目录
if [ -n "$PREFIX_OPT" ]; then
  PREFIX="$PREFIX_OPT"
elif [ "$SYSTEM" = 1 ]; then
  PREFIX="/opt/$PKG_NAME"
else
  PREFIX="$HOME/.$PKG_NAME"
fi
case "$PREFIX" in
  /*) ;;
  *) PREFIX="$(cd "$PWD" && pwd)/$PREFIX" ;;
esac
# 去掉结尾斜杠（否则 rm -rf 的路径校验和拼接都会出怪问题）
while [ "${PREFIX%/}" != "$PREFIX" ] && [ "$PREFIX" != "/" ]; do PREFIX="${PREFIX%/}"; done

if [ "$SYSTEM" = 1 ]; then
  BIN_DIR="/usr/local/bin"
  MODE_LABEL="系统安装（需要 root）"
else
  BIN_DIR="$HOME/.local/bin"
  MODE_LABEL="用户安装"
fi

PKG_VER=""
if [ -f "$PKG_ROOT/VERSION" ]; then
  PKG_VER="$(head -1 "$PKG_ROOT/VERSION" | tr -d '[:space:]')"
elif [ -x "$PKG_ROOT/umbra" ]; then
  # 从仓库直接装（没有 VERSION 文件）时，问原生二进制自己的版本号
  PKG_VER="$("$PKG_ROOT/umbra" --version 2>/dev/null | awk 'NF {v=$NF} END {if (v) print v}' || true)"
fi

# ---- 内核版本 ----
# 「内核」在这套工具里有两层意思，两件都要看：
#   1) 系统内核：uname -r。TUN 靠 utun + 路由接管，老 macOS 上行为不一致。
#   2) sing-box 内核：包里的 bin/sing-box。架构不符 / 缺动态库 / 被 Gatekeeper
#      隔离都会跑不起来，而它跑不起来 = 装完 umbra up 必然失败。
KERNEL_RAW="$(uname -r 2>/dev/null || true)"
MACOS_VER=""
if [ "$OS" = "darwin" ]; then
  MACOS_VER="$(sw_vers -productVersion 2>/dev/null || true)"
fi
if [ -n "${MACOS_VER}" ]; then
  KERNEL_SHOW="Darwin ${KERNEL_RAW}（macOS ${MACOS_VER}）"
else
  KERNEL_SHOW="${KERNEL_RAW:-未知}"
fi

# TUN 的系统基线：低于它不拦安装（系统代理模式照样能用），但要提前说清楚。
TUN_MIN_MACOS=13
MACOS_MAJOR=""
case "${MACOS_VER}" in
  "")  ;;
  *.*) MACOS_MAJOR="${MACOS_VER%%.*}" ;;
  *)   MACOS_MAJOR="${MACOS_VER}" ;;
esac
case "${MACOS_MAJOR}" in
  ''|*[!0-9]*) MACOS_MAJOR="" ;;
esac

# 包内 sing-box：真跑一次 `version`。这是唯一可靠的「能不能在本机跑」的判断，
# 比猜架构字符串准——CPU 类型、动态库、Gatekeeper 隔离全包含在这一次执行里。
CORE_BIN="$PKG_ROOT/bin/sing-box"
CORE_SHOW=""
CORE_BROKEN=0
CORE_MISSING=0
CORE_WHY=""
CORE_OUT=""
CORE_QUARANTINED=0
if [ ! -f "${CORE_BIN}" ]; then
  CORE_SHOW="未随包提供"
  CORE_MISSING=1
elif [ ! -x "${CORE_BIN}" ]; then
  CORE_SHOW="没有可执行位"
  CORE_BROKEN=1
  CORE_WHY="Permission denied"
else
  # macOS 上带 com.apple.quarantine 的二进制一执行就弹 Gatekeeper 对话框，
  # 在无人值守的安装脚本里会直接卡死（实测挂住 60s+）。先查 xattr，查到了不跑。
  if [ "$OS" = "darwin" ] && command -v xattr >/dev/null 2>&1; then
    if xattr "${CORE_BIN}" 2>/dev/null | grep -q '^com\.apple\.quarantine$'; then
      CORE_QUARANTINED=1
    fi
  fi
  if [ "${CORE_QUARANTINED}" = 1 ]; then
    CORE_SHOW="被 Gatekeeper 隔离"
    CORE_BROKEN=1
    CORE_WHY="quarantine"
  else
    # 探测要有超时：损坏/挂死的二进制不能让安装脚本无限等。macOS 自带没有
    # timeout 命令（那是 GNU coreutils），所以自己拿后台进程 + 轮询兜底。
    CORE_RC=0
    CORE_OUT=""
    if command -v timeout >/dev/null 2>&1; then
      CORE_OUT="$(timeout 10 "${CORE_BIN}" version 2>&1)" || CORE_RC=$?
    else
      CORE_TMP="${TMPDIR:-/tmp}/umbra-core.$$"
      "${CORE_BIN}" version >"${CORE_TMP}" 2>&1 &
      CORE_PID=$!
      # 用 SECONDS 内建算截止时间，不数循环次数：小数秒 sleep 不是所有系统都有，
      # 退回 sleep 1 时「次数」就不等于「秒数」了。
      CORE_DEADLINE=$((SECONDS + 10))
      while kill -0 "${CORE_PID}" 2>/dev/null; do
        if [ "${SECONDS}" -ge "${CORE_DEADLINE}" ]; then
          kill -TERM "${CORE_PID}" 2>/dev/null || true
          sleep 1
          kill -KILL "${CORE_PID}" 2>/dev/null || true
          CORE_RC=124
          break
        fi
        sleep 0.1 2>/dev/null || sleep 1
      done
      if [ "${CORE_RC}" = 0 ]; then
        wait "${CORE_PID}" 2>/dev/null || CORE_RC=$?
      else
        wait "${CORE_PID}" 2>/dev/null || true
      fi
      CORE_OUT="$(cat "${CORE_TMP}" 2>/dev/null || true)"
      rm -f "${CORE_TMP}"
    fi

    if [ "${CORE_RC}" = 0 ]; then
      CORE_VER="$(printf '%s\n' "${CORE_OUT}" | sed -n 's/^sing-box version \(.*\)$/\1/p' | head -1)"
      CORE_ENV="$(printf '%s\n' "${CORE_OUT}" | sed -n 's/^Environment: \(.*\)$/\1/p' | head -1)"
      CORE_SHOW="${CORE_VER:-版本未知}（可执行"
      if [ -n "${CORE_ENV}" ]; then CORE_SHOW="${CORE_SHOW}，${CORE_ENV}"; fi
      CORE_SHOW="${CORE_SHOW}）"
    else
      CORE_SHOW="跑不起来"
      CORE_BROKEN=1
      if [ "${CORE_RC}" = 124 ]; then
        CORE_WHY="timeout"
      else
        CORE_WHY="${CORE_OUT}"
      fi
    fi
  fi
fi

# 跑不起来的原因分四类，处理方式完全不同，别混成一句「失败」。
core_hint() {
  case "$1" in
    *"Bad CPU type"*|*"cannot execute binary file"*|*"Exec format error"*)
      printf '内核架构与本机不符（本机 %s）：换对应架构的发布包；或装完跑 umbra setup 从 v2rayN 目录复制本机内核' "$ARCH" ;;
    *"Library not loaded"*|*"dyld"*|*"error while loading shared libraries"*)
      printf '内核缺动态库（打包机系统版本比本机新）：换本机构建的包；或跑 umbra setup 复制本机内核' ;;
    *"Killed"*|*"killed"*|*"Operation not permitted"*|*"cannot be opened"*)
      if [ "$OS" = "darwin" ]; then
        printf '内核被 Gatekeeper 隔离拦下：xattr -d com.apple.quarantine "%s"' "$CORE_BIN"
      else
        printf '内核被系统拦下（noexec 挂载 / SELinux / AppArmor）：检查挂载选项与审计日志'
      fi ;;
    *"Permission denied"*)
      printf '内核没有可执行位：chmod 755 "%s"' "$CORE_BIN" ;;
    quarantine)
      if [ "$OS" = "darwin" ]; then
        printf '被 Gatekeeper 隔离（不会自动执行，避免弹窗卡住安装）：xattr -d com.apple.quarantine "%s"' "$CORE_BIN"
      else
        printf '被安全策略拦下'
      fi ;;
    timeout)
      printf '执行 10 秒无响应（二进制损坏或系统弹窗卡住）：换本机构建的包，或跑 umbra setup 复制内核' ;;
    "") printf '内核无法执行（没有任何输出）' ;;
    *) printf '内核无法执行，原始输出：%s' "$1" ;;
  esac
}

# 表格对齐：printf 的 %-12s 按字节数补空格，中文标签（3 字节/字）会提前顶格，
# 中英混排就对不齐了。按显示宽度补：ASCII 算 1 列、UTF-8 多字节字符算 2 列。
# 只用字节数推算，不依赖 locale（LC_ALL=C 下照样对）。
pad_label() {
  lab="$1"
  nbytes="$(printf '%s' "${lab}" | LC_ALL=C wc -c | tr -d '[:space:]')"
  # tr 不补换行，wc -c 才是纯 ASCII 字节数（用 sed 会多算一个 \n）
  ascii="$(printf '%s' "${lab}" | LC_ALL=C tr -cd '\000-\177' | LC_ALL=C wc -c | tr -d '[:space:]')"
  wide=$(( (nbytes - ascii) / 3 ))
  width=$(( ascii + wide * 2 ))
  out="${lab}"
  while [ "${width}" -lt 12 ]; do out="${out} "; width=$((width + 1)); done
  printf '%s' "${out}"
}

printf '  %s %s (%s)\n' "$(pad_label "系统")" "$OS" "$OS_LABEL"
printf '  %s %s (uname -m 为 %s)\n' "$(pad_label "架构")" "$ARCH" "$ARCH_RAW"
printf '  %s %s\n' "$(pad_label "初始化系统")" "$INIT_SYS"
printf '  %s %s\n' "$(pad_label "安装目录")" "$PREFIX"
printf '  %s %s\n' "$(pad_label "命令目录")" "$BIN_DIR"
printf '  %s %s\n' "$(pad_label "模式")" "$MODE_LABEL"
printf '  %s %s\n' "$(pad_label "包版本")" "${PKG_VER:-未知（无 VERSION 文件）}"
printf '  %s %s\n' "$(pad_label "包目录")" "$PKG_ROOT"
printf '  %s %s\n' "$(pad_label "系统内核")" "$KERNEL_SHOW"
printf '  %s %s\n' "$(pad_label "sing-box")" "$CORE_SHOW"

if [ -n "${MACOS_MAJOR}" ] && [ "${MACOS_MAJOR}" -lt "${TUN_MIN_MACOS}" ]; then
  warn "macOS ${MACOS_VER} 低于 TUN 基线（macOS ${TUN_MIN_MACOS}）：TUN 模式可能起不来"
  info "  不拦安装；装完先用系统代理模式：umbra sysproxy on"
fi
if [ "${CORE_BROKEN}" = 1 ]; then
  warn "包内 sing-box $(core_hint "${CORE_WHY}")"
  info "  不拦安装；装完可跑 umbra setup 从 v2rayN 目录复制本机内核"
elif [ "${CORE_MISSING}" = 1 ]; then
  info "包里没有 bin/sing-box（仓库模式常见）：装完跑 umbra setup 从 v2rayN 目录复制内核"
fi

if [ "$DRY_RUN" = 1 ]; then
  info ""
  warn "dry-run：以下所有动作只打印不执行"
fi

# =========================================================================== 依赖
step "依赖检查"

# 缺失依赖表：每项是 "命令|包名|说明"
missing=()
dep_ok() { printf '  %s✔%s %-14s %s\n' "$C_OK" "$C_R" "$1" "${2:-}"; }

# 程序本体是包内原生 Rust 二进制，不依赖 Python 解释器。
if [ -f "$PKG_ROOT/umbra" ]; then
  if [ -x "$PKG_ROOT/umbra" ]; then
    dep_ok "umbra" "原生二进制（$PKG_ROOT/umbra）"
  else
    printf '  %s✘%s %-14s %s\n' "$C_ERR" "$C_R" "umbra" "没有可执行位"
    missing+=("umbra||安装包里的原生二进制没有可执行位")
  fi
else
  printf '  %s✘%s %-14s %s\n' "$C_ERR" "$C_R" "umbra" "找不到原生二进制"
  missing+=("umbra||安装包缺少原生二进制 umbra")
fi

# 通用依赖 + 平台依赖。值里用 | 分隔「包名」与「用途说明」。
check_cmd() {  # check_cmd <命令> <包名或空> <用途>
  if command -v "$1" >/dev/null 2>&1; then
    dep_ok "$1" "$(command -v "$1")"
    return 0
  fi
  printf '  %s✘%s %-14s %s\n' "$C_ERR" "$C_R" "$1" "缺少（$3）"
  missing+=("$1|${2:-}|$3")
  return 1
}

check_cmd curl "curl" "下载更新与节点订阅"
check_cmd tar  "tar"  "解压发布包"
if [ "$OS" = "darwin" ]; then
  check_cmd plutil       "" "校验 launchd plist 语法（系统自带）"
  check_cmd networksetup "" "设置系统代理与 DNS（系统自带）"
  check_cmd launchctl    "" "加载定时任务（系统自带）"
else
  if command -v systemctl >/dev/null 2>&1; then
    if systemctl --user show-environment >/dev/null 2>&1; then
      dep_ok "systemctl --user" "可用"
    else
      printf '  %s✘%s %-14s %s\n' "$C_ERR" "$C_R" "systemctl --user" "用户实例连不上（见下方修复建议）"
      missing+=("systemctl --user||systemd 用户实例没起来")
    fi
  else
    printf '  %s✘%s %-14s %s\n' "$C_ERR" "$C_R" "systemctl" "缺少（定时任务需要 systemd）"
    missing+=("systemctl|systemd|定时任务需要 systemd")
  fi
  if command -v resolvectl >/dev/null 2>&1; then
    dep_ok "resolvectl" "$(command -v resolvectl)"
  else
    printf '  %s-!%s %-14s %s\n' "$C_WARN" "$C_R" "resolvectl" "可选：TUN 模式下的 DNS 接管会退回手改 /etc/resolv.conf"
  fi
fi

# 依赖缺失的修复建议
distro_hint() {
  if [ "$OS" = "darwin" ]; then
    echo "brew install $1"
    return
  fi
  id=""
  if [ -f /etc/os-release ]; then
    id="$(sed -n 's/^ID=//p' /etc/os-release 2>/dev/null | tr -d '"' | head -1)"
    like="$(sed -n 's/^ID_LIKE=//p' /etc/os-release 2>/dev/null | tr -d '"' | head -1)"
    [ -n "$id" ] || id="$like"
  fi
  case "$id" in
    *debian*|*ubuntu*) echo "sudo apt-get install -y $1" ;;
    *fedora*|*rhel*|*centos*) echo "sudo dnf install -y $1" ;;
    *arch*|*manjaro*) echo "sudo pacman -S $1" ;;
    *suse*|*opensuse*) echo "sudo zypper install -y $1" ;;
    *) echo "用你的包管理器安装 $1" ;;
  esac
}

if [ ${#missing[@]} -gt 0 ]; then
  printf '\n'
  for m in "${missing[@]}"; do
    name="${m%%|*}"
    rest="${m#*|}"
    pkg="${rest%%|*}"
    use="${rest#*|}"
    [ "$rest" = "$m" ] && { pkg=""; use=""; }
    if [ -n "$pkg" ]; then
      err "$name 缺失（${use}）→ $(distro_hint "$pkg")"
    else
      err "$name 缺失（${use}）→ 系统自带组件，请修复系统环境"
    fi
  done
  printf '\n'
  if [ "$OS" = "darwin" ]; then
    info "macOS 上 plutil / networksetup / launchctl 属于系统自带，缺失通常意味着"
    info "Command Line Tools 不完整：xcode-select --install"
  else
    info "Linux 上 systemd --user 连不上（SSH/无登录会话常见），开 linger 后重新登录："
    info "  sudo loginctl enable-linger $USER"
  fi
  if [ "$MAINT" = 1 ]; then
    warn "回滚/卸载不依赖这些组件，继续"
  elif [ "$NO_DEPS" = 1 ]; then
    warn "--no-deps：忽略缺失依赖继续（装完大概率跑不起来）"
  else
    die "依赖不满足，已中止（确定要硬装可加 --no-deps）"
  fi
else
  ok "依赖齐全"
fi

# =========================================================================== 包校验
step "安装包校验"

# MANIFEST.json 用原生 sed/awk 解析（与 build-release.sh 生成的单行 files 格式对应）。
# mf_scalar <字段名> <MANIFEST 路径>
mf_scalar() {
  sed -n "s/^  \"$1\": \"\(.*\)\",\{0,1\}$/\1/p" "$2" | head -1
}
# mf_files <MANIFEST 路径> → 每行 path<TAB>size<TAB>sha256
mf_files() {
  awk '
    /^    \{"path": ".*", "size": [0-9]+, "sha256": "[0-9a-f]+"\},?$/ {
      line=$0
      sub(/^    \{"path": "/, "", line)
      path=line
      sub(/", "size": .*$/, "", path)
      rest=line
      sub(/^[^"]*", "size": /, "", rest)
      size=rest
      sub(/, "sha256": .*$/, "", size)
      sum=rest
      sub(/^[0-9]+, "sha256": "/, "", sum)
      sub(/"},?$/, "", sum)
      printf "%s\t%s\t%s\n", path, size, sum
    }
  ' "$1"
}
sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    openssl dgst -sha256 "$1" | sed 's/.*= *//'
  fi
}

MANIFEST_OK=0
if [ "$MAINT" = 1 ]; then
  # 回滚/卸载用不到包内容：本地文件本来就可能被改过（回滚后 VERSION 与 MANIFEST
  # 天然不一致），在这里卡住会让用户连卸载都做不了。只读一下版本号用于显示。
  info "回滚/卸载不校验安装包完整性（不需要包本身）"
  if [ -f "$PKG_ROOT/MANIFEST.json" ]; then
    PKG_VER="$(sed -n 's/^  "version": "\(.*\)",\{0,1\}$/\1/p' "$PKG_ROOT/MANIFEST.json" | head -1)"
  fi
  [ -n "$PKG_VER" ] || PKG_VER="未知"
elif [ -f "$PKG_ROOT/MANIFEST.json" ]; then
  if [ -z "$(mf_scalar name "$PKG_ROOT/MANIFEST.json")" ] && [ -z "$(mf_scalar version "$PKG_ROOT/MANIFEST.json")" ]; then
    die "MANIFEST.json 解析失败（文件损坏？）" "位置：$PKG_ROOT/MANIFEST.json"
  fi
  MANIFEST_OK=1
else
  warn "没有 MANIFEST.json：按开发模式安装（不做平台/版本校验）"
  info "发布包一定有这个文件；从仓库直接装才会缺"
fi

if [ "$MANIFEST_OK" = 1 ]; then
  MF_NAME="$(mf_scalar name "$PKG_ROOT/MANIFEST.json")"
  MF_VER="$(mf_scalar version "$PKG_ROOT/MANIFEST.json")"
  MF_OS="$(mf_scalar os "$PKG_ROOT/MANIFEST.json")"
  MF_ARCH="$(mf_scalar arch "$PKG_ROOT/MANIFEST.json")"
  [ -n "$MF_NAME" ] || die "MANIFEST.json 缺少 name 字段"
  [ "$MF_NAME" = "$PKG_NAME" ] || die "包名不对：MANIFEST 写 ${MF_NAME}，期望 $PKG_NAME"
  [ -n "$MF_VER" ] || die "MANIFEST.json 缺少 version 字段"
  PKG_VER="$MF_VER"
  if [ -n "$MF_OS" ] && [ "$MF_OS" != "$OS" ]; then
    die "平台不匹配：这个包是 $MF_OS 的，当前系统是 $OS" \
        "请下载 umbra-<版本>-$OS-$ARCH.tar.gz"
  fi
  if [ -n "$MF_ARCH" ] && [ "$MF_ARCH" != "$ARCH" ]; then
    die "架构不匹配：这个包是 $MF_ARCH 的，当前机器是 $ARCH" \
        "请下载 umbra-<版本>-$OS-$ARCH.tar.gz"
  fi
  ok "$PKG_NAME ${PKG_VER}（$MF_OS/${MF_ARCH}，原生 Rust 二进制）"
  info "构建时间：$(mf_scalar built_at "$PKG_ROOT/MANIFEST.json")"
  # 逐文件校验：包在路上被截断/篡改的话，这里就拦住
  if ! command -v sha256sum >/dev/null 2>&1 && ! command -v shasum >/dev/null 2>&1 && ! command -v openssl >/dev/null 2>&1; then
    die "找不到 sha256 校验工具：需要 sha256sum、shasum 或 openssl 之一"
  fi
  bad_sum=0
  checked=0
  TAB="$(printf '\t')"
  while IFS="$TAB" read -r rel size want_sum; do
    [ -n "$rel" ] || continue
    checked=$((checked + 1))
    p="$PKG_ROOT/$rel"
    if [ ! -f "$p" ]; then err "包里缺少文件：$rel"; bad_sum=1; continue; fi
    got_size="$(wc -c < "$p" | tr -d '[:space:]')"
    if [ "$got_size" != "$size" ]; then
      err "文件大小不符（被截断/改过）：$rel（$got_size != $size）"
      bad_sum=1
      continue
    fi
    got_sum="$(sha256_of "$p" || true)"
    if [ "$got_sum" != "$want_sum" ]; then
      err "校验和不符（文件被改过）：$rel"
      bad_sum=1
    fi
  done < <(mf_files "$PKG_ROOT/MANIFEST.json")
  [ "$checked" -gt 0 ] || die "MANIFEST.json 里没有可校验的文件条目" "位置：$PKG_ROOT/MANIFEST.json"
  if [ "$bad_sum" = 0 ]; then
    ok "全部 $checked 个文件校验和一致"
  else
    die "安装包内容校验失败，拒绝安装" "重新下载：官方发布页的 umbra-<版本>-$OS-$ARCH.tar.gz 与同名 .sha256"
  fi
fi

# =========================================================================== 安全路径
# 任何删除/覆盖前都必须过这一关：路径绝对、非空、不是 /、不是 $HOME、不是 $HOME 的祖先。
assert_safe_path() {
  p="$1"
  what="$2"
  [ -n "$p" ] || die "$what 路径为空，拒绝操作"
  case "$p" in
    /*) ;;
    *) die "$what 不是绝对路径（${p}），拒绝操作" ;;
  esac
  [ "$p" != "/" ] || die "$what 是 /，拒绝操作"
  [ "$p" != "$HOME" ] || die "$what 等于 \$HOME（${p}），拒绝操作"
  case "$HOME/" in
    "$p"/*) die "${what}（${p}）是 \$HOME 的上级目录，拒绝操作" ;;
  esac
  case "$p" in
    */..|*/../*) die "$what 含 .. 路径段（${p}），拒绝操作" ;;
  esac
  case "$p" in
    /bin|/boot|/dev|/etc|/lib|/lib64|/opt|/proc|/root|/sbin|/srv|/sys|/usr|/usr/bin|/usr/local|/usr/local/bin|/var|/tmp|/Users|/home)
      die "$what 是系统目录（${p}），拒绝操作" ;;
  esac
  return 0
}

# 只认「看起来像 umbra 安装目录」的目录：避免手滑 rm -rf 掉别的项目
looks_like_install() {
  d="$1"
  [ -f "$d/umbra" ] || [ -f "$d/VERSION" ] || [ -f "$d/MANIFEST.json" ] || [ -d "$d/.snapshots" ] || [ -d "$d/runtime" ]
}

# =========================================================================== 回滚
if [ "$DO_ROLLBACK" = 1 ]; then
  step "回滚到上一份版本快照"
  [ -f "$PREFIX/umbra" ] || die "没找到已安装的 umbra：$PREFIX" "先正常安装一次：bash $SELF"
  if [ "$DRY_RUN" = 1 ]; then
    info "[dry-run] $PREFIX/umbra snapshot list"
    info "[dry-run] $PREFIX/umbra snapshot restore"
    ok "dry-run 结束"
    exit 0
  fi
  info "当前安装：$PREFIX"
  "$PREFIX/umbra" snapshot list || true
  printf '\n'
  warn "即将用最近一份快照覆盖当前程序文件（nodes.json / subs.json / runtime/ 不动）"
  confirm "继续回滚？" || { info "已取消"; exit 0; }
  "$PREFIX/umbra" snapshot restore
  ok "回滚完成（想再往前退一份：umbra snapshot restore <快照名>）"
  exit 0
fi

# =========================================================================== 卸载
if [ "$DO_UNINSTALL" = 1 ]; then
  step "卸载 umbra"
  assert_safe_path "$PREFIX" "安装目录"
  WRAPPER="$BIN_DIR/$PKG_NAME"
  assert_safe_path "$WRAPPER" "命令包装脚本"

  printf '  将删除：\n'
  printf '    · 安装目录      %s\n' "$PREFIX"
  [ -f "$WRAPPER" ] && printf '    · 命令包装脚本  %s\n' "$WRAPPER"
  if [ "$INIT_SYS" = "launchd" ]; then
    printf '    · launchd 任务  %s/Library/LaunchAgents/com.zc.umbra.*.plist\n' "$HOME"
  elif [ "$INIT_SYS" = "systemd" ]; then
    printf '    · systemd 任务  %s/systemd/user/umbra-*.service|timer\n' "${XDG_CONFIG_HOME:-$HOME/.config}"
  fi
  printf '  保留：系统代理/DNS 设置（卸载后若还开着，先 umbra down）\n'

  # 特权助手是系统域 LaunchDaemon（/Library/LaunchDaemons，root:wheel），本脚本没有
  # root 权限删不掉，也不该在用户级卸载里偷偷 sudo。只提示，让用户显式执行。
  HELPER_PLIST="/Library/LaunchDaemons/com.zc.umbra.helper.plist"
  if [ -f "$HELPER_PLIST" ]; then
    warn "检测到特权助手：$HELPER_PLIST"
    info "它不随安装目录一起删除；先执行：sudo $WRAPPER helper uninstall"
  fi

  if ! looks_like_install "$PREFIX" && [ -e "$PREFIX" ]; then
    die "$PREFIX 存在但不像 umbra 安装目录，为安全起见不删" \
        "确认要删请手动执行：rm -rf '$PREFIX'"
  fi
  printf '\n'
  confirm "确认卸载？（不可撤销）" || { info "已取消"; exit 0; }

  if [ -f "$PREFIX/umbra" ]; then
    info "停止内核…"
    if [ "$DRY_RUN" = 1 ]; then
      info "[dry-run] $PREFIX/umbra down"
    else
      "$PREFIX/umbra" down || \
        warn "停内核失败（TUN 模式需要 root：sudo $PREFIX/umbra down）"
    fi
  fi

  # 先备份用户数据，再删目录 —— nodes.json 里是用户攒的节点，删了找不回来
  if [ -f "$PREFIX/nodes.json" ] || [ -f "$PREFIX/subs.json" ]; then
    BK="$HOME/.umbra-uninstalled-$(date +%Y%m%d-%H%M%S)"
    if [ "$DRY_RUN" = 1 ]; then
      info "[dry-run] 备份 nodes.json / subs.json → $BK"
    else
      mkdir -p "$BK"
      for f in nodes.json subs.json MANIFEST.json VERSION; do
        if [ -f "$PREFIX/$f" ]; then cp -p "$PREFIX/$f" "$BK/" 2>/dev/null || true; fi
      done
      chmod 700 "$BK" 2>/dev/null || true
      chmod 600 "$BK"/nodes.json "$BK"/subs.json 2>/dev/null || true
      ok "已备份节点与订阅 → $BK"
    fi
  fi

  if [ "$INIT_SYS" = "launchd" ] && [ -f "$PREFIX/launchd/install.sh" ]; then
    act "卸载 launchd 任务：bash $PREFIX/launchd/install.sh uninstall" \
        bash "$PREFIX/launchd/install.sh" uninstall || warn "launchd 任务卸载失败（可手动 launchctl bootout）"
  elif [ "$INIT_SYS" = "systemd" ] && [ -f "$PREFIX/systemd/install.sh" ]; then
    act "卸载 systemd 任务：bash $PREFIX/systemd/install.sh uninstall" \
        bash "$PREFIX/systemd/install.sh" uninstall || warn "systemd 任务卸载失败（可手动 systemctl --user disable）"
  fi

  if [ -f "$WRAPPER" ] || [ -L "$WRAPPER" ]; then
    act "删除命令包装脚本 $WRAPPER" rm -f "$WRAPPER"
  fi

  act "删除安装目录 $PREFIX" rm -rf "$PREFIX"
  printf '\n'
  ok "已卸载"
  info "如果 $BIN_DIR 是你为 umbra 才加进 PATH 的，可以从 shell 配置里去掉"
  exit 0
fi

# =========================================================================== 安装 / 升级
step "准备安装"

# 旧版 proxyctl 的目录 / 助手不会自动删除：明确提示，避免新旧守护进程并存。
if [ -d "$HOME/.proxyctl" ] && [ "$HOME/.proxyctl" != "$PREFIX" ]; then
  warn "检测到旧版安装目录：$HOME/.proxyctl"
  info "旧配置不会自动迁移；如需沿用，把 nodes.json / subs.json 复制到 $PREFIX/"
  if [ -x "$HOME/.proxyctl/umbra" ]; then
    info "旧版内核若还在运行，先停止：$HOME/.proxyctl/umbra down（TUN 模式加 sudo）"
  fi
  info "确认新版正常后可手动清理：rm -rf \"$HOME/.proxyctl\""
fi
if [ -d "/opt/proxyctl" ] && [ "/opt/proxyctl" != "$PREFIX" ]; then
  warn "检测到旧版系统安装目录：/opt/proxyctl"
  info "确认新版正常后可手动清理：sudo rm -rf /opt/proxyctl"
fi
if [ -d "$HOME/Library/Application Support/ProxyCtl" ]; then
  warn "检测到旧版桌面端设置目录：$HOME/Library/Application Support/ProxyCtl"
  info "新版使用 $HOME/Library/Application Support/Umbra；确认新版正常后可手动删除旧目录"
fi
if [ -f "/Library/LaunchDaemons/com.zc.proxyctl.helper.plist" ]; then
  warn "检测到旧版特权助手：com.zc.proxyctl.helper"
  info "安装完成后清理旧助手并装新助手："
  info "  sudo launchctl bootout system/com.zc.proxyctl.helper 2>/dev/null || true"
  info "  sudo rm -f /Library/LaunchDaemons/com.zc.proxyctl.helper.plist"
  info "  sudo rm -rf /opt/proxyctl-helper /var/db/proxyctl"
  info "  sudo rm -f /var/run/proxyctl-helper.sock /var/run/proxyctl-helper.lock /var/log/proxyctl-helper.log"
  info "  sudo $PREFIX/umbra helper install"
fi

# 安装也要过路径安全校验（不能只在卸载时校验）：
# `--prefix /` 真的会把文件写进根目录，`--prefix /tmp` 会把整个 /tmp 当安装目录。
WRAPPER="$BIN_DIR/$PKG_NAME"
assert_safe_path "$PREFIX" "安装目录"
assert_safe_path "$WRAPPER" "命令包装脚本"

# 系统级安装要 root：/opt 和 /usr/local/bin 普通用户写不了
if [ "$SYSTEM" = 1 ] && [ "$DRY_RUN" = 0 ]; then
  if [ "$(id -u)" != "0" ]; then
    die "--system 需要 root：sudo bash $SELF --system" \
        "不想用 root 就去掉 --system，默认装到 ~/.umbra"
  fi
fi

# 已安装版本：先快照，再覆盖。快照交给 umbra snapshot，不自己实现。
EXISTING=0
if [ -f "$PREFIX/umbra" ]; then
  EXISTING=1
  CUR_VER=""
  if [ -f "$PREFIX/VERSION" ]; then CUR_VER="$(head -1 "$PREFIX/VERSION" | tr -d '[:space:]')"; fi
  ok "检测到已安装版本 ${CUR_VER:-未知}：$PREFIX"
  if [ "$DRY_RUN" = 1 ]; then
    info "[dry-run] $PREFIX/umbra snapshot create"
  else
    info "升级前快照当前版本…"
    if "$PREFIX/umbra" snapshot create; then
      ok "已快照（回滚：bash $SELF --rollback）"
    else
      warn "快照失败：升级后无法自动回滚（仍继续安装）"
    fi
  fi
else
  ok "全新安装（$PREFIX 不存在或为空）"
fi

# 目录权限预检：早点报错，别拷到一半才失败
if [ "$DRY_RUN" = 0 ]; then
  if [ -d "$PREFIX" ]; then
    [ -w "$PREFIX" ] || die "没有写权限：$PREFIX" \
        "换目录：bash $SELF --prefix ~/somewhere   或加 sudo（--system）"
  else
    PARENT="$(dirname "$PREFIX")"
    [ -d "$PARENT" ] || die "上级目录不存在：$PARENT" "先创建它，或换 --prefix"
    [ -w "$PARENT" ] || die "没有写权限：$PARENT" \
        "换目录：bash $SELF --prefix ~/somewhere   或加 sudo（--system）"
  fi
  if [ -d "$BIN_DIR" ]; then
    [ -w "$BIN_DIR" ] || warn "$BIN_DIR 不可写，命令包装脚本会装失败（之后可手动加 PATH）"
  fi
fi

step "复制文件"

# 要装的相对路径清单：有 MANIFEST 就按 files 来（发布包的权威清单），
# 没有就按仓库布局兜底。两种都不会碰 nodes.json / subs.json / runtime/ / backups/。
pkg_files() {
  if [ "$MANIFEST_OK" = 1 ]; then
    mf_files "$PKG_ROOT/MANIFEST.json" | while IFS="$(printf '\t')" read -r rel _ _; do
      [ -n "$rel" ] && printf '%s\n' "$rel"
    done
    return 0
  fi
  for f in umbra monitor-vps.local.example.json README.md TUN.md VERSION install.sh get.sh; do
    if [ -f "$PKG_ROOT/$f" ]; then printf '%s\n' "$f"; fi
  done
  if [ -f "$PKG_ROOT/bin/sing-box" ]; then printf '%s\n' "bin/sing-box"; fi
  for f in "$PKG_ROOT"/assets/srss/*.srs; do
    if [ -f "$f" ]; then printf '%s\n' "assets/srss/$(basename "$f")"; fi
  done
  for f in "$PKG_ROOT"/launchd/*.plist "$PKG_ROOT"/launchd/install.sh; do
    if [ -f "$f" ]; then printf '%s\n' "launchd/$(basename "$f")"; fi
  done
  for f in "$PKG_ROOT"/systemd/*.service "$PKG_ROOT"/systemd/*.timer "$PKG_ROOT"/systemd/install.sh; do
    if [ -f "$f" ]; then printf '%s\n' "systemd/$(basename "$f")"; fi
  done
  return 0
}

FILE_LIST="$(pkg_files)"
[ -n "$FILE_LIST" ] || die "包里没有可安装的文件（${PKG_ROOT}）"

n_files=0
for rel in $FILE_LIST; do
  src="$PKG_ROOT/$rel"
  dst="$PREFIX/$rel"
  [ -f "$src" ] || die "包里缺少文件：$rel" "安装包不完整，重新下载"
  n_files=$((n_files + 1))
  if [ "$DRY_RUN" = 1 ]; then
    continue
  fi
  mkdir -p "$(dirname "$dst")"
  cp -f "$src" "$dst"
  # 可执行位跟着源文件走：umbra / bin/sing-box / *.sh 都是 755
  if [ -x "$src" ]; then chmod 755 "$dst"; else chmod 644 "$dst"; fi
done
if [ "$DRY_RUN" = 1 ]; then
  info "[dry-run] 复制 $n_files 个文件 → $PREFIX"
else
  ok "已复制 $n_files 个文件 → $PREFIX"
fi

# MANIFEST.json 自己不在 files 里（自引用哈希不可能），单独装 ——
# umbra update 之后要读它判断版本，install.sh 下次也要读。
if [ "$MANIFEST_OK" = 1 ]; then
  act "安装 MANIFEST.json" cp -f "$PKG_ROOT/MANIFEST.json" "$PREFIX/MANIFEST.json"
fi
# VERSION 在 files 清单里，上面的复制循环已经装过了。
# 只有「直接从仓库装、没有 MANIFEST 也没有 VERSION」的开发模式才需要兜底写一个。
if [ ! -f "$PKG_ROOT/VERSION" ] && [ "$DRY_RUN" = 0 ] && [ -n "$PKG_VER" ]; then
  printf '%s\n' "$PKG_VER" > "$PREFIX/VERSION"
fi

step "初始化运行时目录"

if [ "$DRY_RUN" = 1 ]; then
  info "[dry-run] mkdir -p $PREFIX/runtime   (chmod 700)"
  info "[dry-run] mkdir -p $PREFIX/.snapshots"
  info "[dry-run] mkdir -p $PREFIX/assets/srss"
else
  mkdir -p "$PREFIX/runtime" "$PREFIX/.snapshots" "$PREFIX/assets/srss"
  # runtime/ 里有 config.json（含全部节点密码/uuid 明文）、日志、pid，必须 700
  chmod 700 "$PREFIX/runtime"
  ok "runtime/ 就绪（0700）"
fi

# 数据文件：只在不存在时写最小骨架，绝不覆盖 —— 里面是用户攒的节点
if [ "$DRY_RUN" = 1 ]; then
  info "[dry-run] nodes.json / subs.json 不存在则写最小骨架（不覆盖已有）"
else
  if [ -f "$PREFIX/nodes.json" ]; then
    ok "保留已有 nodes.json（不覆盖）"
  else
    printf '{\n  "core": {\n    "path": "bin/sing-box"\n  },\n  "nodes": [],\n  "active": ""\n}\n' > "$PREFIX/nodes.json"
    chmod 600 "$PREFIX/nodes.json"
    ok "已生成最小 nodes.json（接着跑 umbra import 或 umbra sub add 导入节点）"
  fi
  if [ -f "$PREFIX/subs.json" ]; then
    ok "保留已有 subs.json（不覆盖）"
  else
    printf '{\n  "subscriptions": []\n}\n' > "$PREFIX/subs.json"
    chmod 600 "$PREFIX/subs.json"
    ok "已生成最小 subs.json"
  fi
fi

step "安装命令"

WRAPPER="$BIN_DIR/$PKG_NAME"
if [ "$DRY_RUN" = 1 ]; then
  info "[dry-run] 写包装脚本 $WRAPPER → exec $PREFIX/umbra"
else
  mkdir -p "$BIN_DIR"
  # 用短包装脚本而不是软链：包装脚本写死当前安装目录的绝对路径，
  # 不依赖任何解释器或 PATH 解析，行为可预测。
  cat > "$WRAPPER.tmp.$$" <<EOF
#!/bin/sh
exec "$PREFIX/umbra" "\$@"
EOF
  chmod 755 "$WRAPPER.tmp.$$"
  mv -f "$WRAPPER.tmp.$$" "$WRAPPER"
  ok "命令已就绪：$WRAPPER"
fi

case ":$PATH:" in
  *":$BIN_DIR:"*) ;;
  *)
    warn "$BIN_DIR 不在 PATH 里，新开终端后直接敲 umbra 会找不到"
    info "加到 shell 配置（~/.zshrc 或 ~/.bashrc）：export PATH=\"$BIN_DIR:\$PATH\""
    ;;
esac

step "生成配置与体检"

run_umbra() { "$PREFIX/umbra" "$@"; }

if [ "$DRY_RUN" = 1 ]; then
  info "[dry-run] $PREFIX/umbra gen"
  info "[dry-run] $PREFIX/umbra doctor"
else
  printf '\n'
  if run_umbra gen; then
    ok "配置已生成"
  else
    warn "配置生成失败（通常是还没有节点，导入后再跑 umbra gen）"
  fi
  printf '\n'
  if run_umbra doctor; then
    ok "体检完成"
  else
    warn "体检发现问题（不影响安装，按提示修：umbra doctor --fix）"
  fi
fi

step "安装定时任务"

# dry-run 时文件还没拷到 $PREFIX，存在性检查要看包内目录，否则会误报"不装定时任务"
CHECK_ROOT="$PREFIX"
[ "$DRY_RUN" = 1 ] && CHECK_ROOT="$PKG_ROOT"

if [ "$NO_SERVICES" = 1 ]; then
  info "跳过定时任务（--no-services）"
elif [ "$INIT_SYS" = "launchd" ] && [ -f "$CHECK_ROOT/launchd/install.sh" ]; then
  # launchd/install.sh 装的是用户级 LaunchAgent（~/Library/LaunchAgents + gui/<uid>）。
  # 在 root 下（sudo ./install.sh --system）跑它只会得到 gui/0：任务装不上，
  # 以前也只 warn 一句，看起来像成功了。系统级安装时明确交给桌面用户自己装。
  if [ "$(id -u)" = "0" ] && [ "$SYSTEM" = "1" ]; then
    info "系统级安装：跳过用户级 launchd 任务"
    info "请用你的桌面账号（不要 sudo）执行一次：$PREFIX/umbra agent install"
  elif [ "$DRY_RUN" = 1 ]; then
    info "[dry-run] bash $PREFIX/launchd/install.sh install"
  else
    if bash "$PREFIX/launchd/install.sh" install; then
      ok "launchd 任务已加载（看门狗/监控/自动更新/开机自救）"
    else
      warn "launchd 任务安装失败：手动跑 bash $PREFIX/launchd/install.sh install"
    fi
  fi
elif [ "$INIT_SYS" = "systemd" ] && [ -f "$CHECK_ROOT/systemd/install.sh" ]; then
  if [ "$DRY_RUN" = 1 ]; then
    info "[dry-run] bash $PREFIX/systemd/install.sh install"
  else
    if bash "$PREFIX/systemd/install.sh" install; then
      ok "systemd --user 任务已启用（看门狗/监控/自动更新/开机自救）"
    else
      warn "systemd 任务启用失败：手动跑 bash $PREFIX/systemd/install.sh install"
      info "SSH/无登录会话的机器需要先：sudo loginctl enable-linger $USER"
    fi
  fi
else
  warn "本机初始化系统为 ${INIT_SYS}，不装定时任务（自动更新/看门狗需手动 cron）"
fi

# =========================================================================== 完成
printf '\n'
printf '%s=== 完成 ===%s\n' "$C_DIM" "$C_R"
if [ "$DRY_RUN" = 1 ]; then
  info "dry-run 结束：没有写入任何文件。去掉 --dry-run 就会装到 $PREFIX"
  printf '\n'
  exit 0
fi
ok "$PKG_NAME $PKG_VER 已安装到 $PREFIX"
printf '\n'
if [ "$EXISTING" = 1 ]; then
  info "升级完成。出问题回滚：bash $SELF --rollback"
fi
info "下一步："
info "  umbra import        # 从 v2rayN 导入节点"
info "  umbra sub add <url> # 或者加一条订阅"
info "  umbra up            # 启动（TUN 需要 sudo）"
info "  umbra doctor        # 体检"
printf '\n'
