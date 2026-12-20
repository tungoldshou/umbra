#!/usr/bin/env bash
# proxyctl 引导安装脚本：下载发布包 → 校验 SHA256 → 解压 → 交给包内 install.sh。
#
# 用法：
#   curl -fsSL https://raw.githubusercontent.com/zc/proxyctl/main/get.sh | bash
#   curl -fsSL .../get.sh | bash -s -- --version 0.3.0 --prefix /opt/proxyctl
#
# 选项：
#   --version VER    指定版本（默认读 latest.txt）
#   --prefix DIR     安装目录（透传给 install.sh）
#   --system         系统级安装（透传给 install.sh，需要 root）
#   --rollback       回滚（透传给 install.sh，需要已安装）
#   --uninstall      卸载（透传给 install.sh）
#   --dry-run        只打印不执行（透传给 install.sh）
#   --force          跳过交互确认（透传给 install.sh）
#   --no-deps        依赖缺失只警告（透传给 install.sh）
#   --base-url URL   覆盖下载源（也可用环境变量 PROXYCTL_BASE_URL）
#
# 环境变量：
#   PROXYCTL_BASE_URL   下载源，默认 GitHub Releases
#   PROXYCTL_NO_COLOR   设为非空则不上色
#
# 兼容 macOS 自带的 bash 3.2。
set -euo pipefail

DEFAULT_BASE_URL="https://github.com/zc/proxyctl/releases/latest/download"
BASE_URL="${PROXYCTL_BASE_URL:-$DEFAULT_BASE_URL}"
ALLOW_UNSIGNED="${PROXYCTL_ALLOW_UNSIGNED:-0}"
PKG="proxyctl"
WANT_VER=""
PASSTHRU=""

usage() {
  cat <<'USAGE'
proxyctl 引导安装脚本：下载发布包 -> 校验 SHA256 -> 解压 -> 交给包内 install.sh

用法：
  curl -fsSL https://raw.githubusercontent.com/zc/proxyctl/main/get.sh | bash
  curl -fsSL .../get.sh | bash -s -- --version 0.3.0 --prefix /opt/proxyctl

选项：
  --version VER    指定版本（默认读 latest.txt）
  --prefix DIR     安装目录（透传给 install.sh）
  --system         系统级安装（透传给 install.sh，需要 root）
  --rollback       回滚（透传给 install.sh，需要已安装）
  --uninstall      卸载（透传给 install.sh）
  --dry-run        只打印不执行（透传给 install.sh）
  --force          跳过交互确认（透传给 install.sh）
  --no-deps        依赖缺失只警告（透传给 install.sh）
  --no-services    不安装定时任务（透传给 install.sh，适合测试/容器）
  --base-url URL   覆盖下载源（也可用环境变量 PROXYCTL_BASE_URL）
  --allow-unsigned 允许没有 .sha256 的发布源 / 明文 http 源（默认拒绝）

环境变量：
  PROXYCTL_BASE_URL   下载源，默认 GitHub Releases
  PROXYCTL_ALLOW_UNSIGNED  设为 1 等同于 --allow-unsigned
  PROXYCTL_NO_COLOR   设为非空则不上色
USAGE
}

while [ $# -gt 0 ]; do
  case "$1" in
    --version)
      [ $# -ge 2 ] || { echo "✘ --version 需要一个版本号" >&2; exit 1; }
      WANT_VER="$2"; shift 2 ;;
    --version=*)
      WANT_VER="${1#--version=}"; shift ;;
    --base-url)
      [ $# -ge 2 ] || { echo "✘ --base-url 需要一个 URL" >&2; exit 1; }
      BASE_URL="$2"; shift 2 ;;
    --base-url=*)
      BASE_URL="${1#--base-url=}"; shift ;;
    --allow-unsigned)
      ALLOW_UNSIGNED=1; shift ;;
    --prefix)
      [ $# -ge 2 ] || { echo "✘ --prefix 需要一个目录" >&2; exit 1; }
      PASSTHRU="$PASSTHRU --prefix $2"; shift 2 ;;
    --prefix=*)
      PASSTHRU="$PASSTHRU --prefix ${1#--prefix=}"; shift ;;
    --system|--rollback|--uninstall|--dry-run|-n|--force|-f|--no-deps|--no-services)
      PASSTHRU="$PASSTHRU $1"; shift ;;
    --help|-h) usage; exit 0 ;;
    *) echo "✘ 未知参数：$1（--help 看用法）" >&2; exit 1 ;;
  esac
done

# ---- 输出 ----
C_DIM=""; C_R=""; C_OK=""; C_WARN=""; C_ERR=""
if [ -t 1 ] && [ -z "${NO_COLOR:-}" ] && [ -z "${PROXYCTL_NO_COLOR:-}" ]; then
  C_DIM=$'\033[2m'; C_R=$'\033[0m'; C_OK=$'\033[32m'; C_WARN=$'\033[33m'; C_ERR=$'\033[31m'
fi
step() { printf '\n%s=== %s ===%s\n' "$C_DIM" "$1" "$C_R"; }
ok()   { printf '  %s✔%s %s\n' "$C_OK" "$C_R" "$1"; }
warn() { printf '  %s!%s %s\n' "$C_WARN" "$C_R" "$1"; }
err()  { printf '  %s✘%s %s\n' "$C_ERR" "$C_R" "$1" >&2; }
info() { printf '  %s%s%s\n' "$C_DIM" "$1" "$C_R"; }
die()  { err "$1"; shift || true; for l in "$@"; do printf '    %s\n' "$l" >&2; done; exit 1; }

# ---- 临时目录：无论怎么退出都清掉 ----
TMP=""
cleanup() {
  rc=$?
  if [ -n "$TMP" ] && [ -d "$TMP" ]; then
    rm -rf "$TMP"
  fi
  exit $rc
}
trap cleanup EXIT INT TERM

step "环境检测"
OS_RAW="$(uname -s)"
case "$OS_RAW" in
  Darwin) OS="darwin" ;;
  Linux)  OS="linux" ;;
  *) die "不支持的系统：$OS_RAW" "proxyctl 只支持 macOS 与 Linux" ;;
esac
ARCH_RAW="$(uname -m)"
case "$ARCH_RAW" in
  arm64|aarch64) ARCH="arm64" ;;
  x86_64|amd64|x64) ARCH="x86_64" ;;
  *) die "不支持的架构：$ARCH_RAW" "目前只发布 arm64 与 x86_64" ;;
esac
printf '  %-10s %s\n' "系统" "$OS ($OS_RAW)"
printf '  %-10s %s\n' "架构" "$ARCH ($ARCH_RAW)"
printf '  %-10s %s\n' "下载源" "$BASE_URL"

command -v curl >/dev/null 2>&1 || die "缺少 curl" \
  "macOS: 系统自带（缺失请 xcode-select --install）" \
  "Debian/Ubuntu: sudo apt-get install -y curl    Fedora: sudo dnf install -y curl    Arch: sudo pacman -S curl"
command -v tar >/dev/null 2>&1 || die "缺少 tar" \
  "Debian/Ubuntu: sudo apt-get install -y tar    Fedora: sudo dnf install -y tar    Arch: sudo pacman -S tar"

# 下载一个小文本文件：URL 用 curl，本地路径用 cat（便于离线测试）
fetch_text() {
  url="$1"
  case "$url" in
    http://*|https://*)
      curl -fsSL --max-time 30 --retry 2 -A "proxyctl-get/1.0" "$url" ;;
    *)
      [ -f "$url" ] || return 1
      cat "$url" ;;
  esac
}

# 下载大文件到指定路径
fetch_file() {
  url="$1"; dest="$2"
  case "$url" in
    http://*|https://*)
      curl -fsSL --max-time 600 --retry 3 --retry-delay 2 -A "proxyctl-get/1.0" -o "$dest" "$url" ;;
    *)
      [ -f "$url" ] || return 1
      cp -f "$url" "$dest" ;;
  esac
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  elif command -v openssl >/dev/null 2>&1; then
    openssl dgst -sha256 "$1" | sed 's/.*= *//'
  else
    return 1
  fi
}

# ---- 版本 ----
step "确定版本"
VER="$WANT_VER"
if [ -z "$VER" ]; then
  VER="$(fetch_text "$BASE_URL/latest.txt" 2>/dev/null | head -1 | tr -d '[:space:]')" || true
  if [ -z "$VER" ]; then
    die "拿不到版本号：$BASE_URL/latest.txt" \
      "检查网络，或用 --base-url 指定镜像/本地目录" \
      "也可以直接指定版本：--version 0.3.0"
  fi
  ok "最新版本 $VER"
else
  ok "指定版本 $VER"
fi
# 版本号会拼进文件名和路径，先做形状校验，防止 --version '../../x' 这种
case "$VER" in
  *[!0-9A-Za-z._-]*) die "版本号非法：$VER" "只允许数字、字母、点、下划线、连字符" ;;
esac

ARTIFACT="$PKG-$VER-$OS-$ARCH.tar.gz"
URL="$BASE_URL/$ARTIFACT"
# 明文 http 的源任何人都能改内容：允许它等于放弃完整性校验，必须显式同意。
case "$BASE_URL" in
  http://*)
    if [ "$ALLOW_UNSIGNED" != "1" ]; then
      die "下载源是明文 http：$BASE_URL" \
        "http 无法防篡改，安装脚本会被以 root 执行" \
        "换 https 源，或确认可信后加 --allow-unsigned"
    fi
    warn "使用明文 http 下载源（已显式允许）：$BASE_URL" ;;
esac

step "下载"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/proxyctl-get.XXXXXX")" || die "创建临时目录失败"
info "临时目录：$TMP"
info "下载：$URL"
if ! fetch_file "$URL" "$TMP/$ARTIFACT"; then
  die "下载失败：$URL" \
    "可能原因：该版本没有 $OS/$ARCH 的包、网络不通、或下载源不对" \
    "用 --base-url 换源，或 --version 换版本"
fi
SIZE="$(wc -c < "$TMP/$ARTIFACT" | tr -d ' ')"
ok "已下载 $(printf '%s' "$SIZE" | awk '{printf "%.1f MB", $1/1048576}')"

step "校验 SHA256"
WANT_SUM="$(fetch_text "$URL.sha256" 2>/dev/null | awk '{print $1}' | head -1 | tr -d '[:space:]')" || true
if [ -z "$WANT_SUM" ]; then
  # 以前这里只 warn 就继续解压并执行包内 install.sh（还会 sudo）——
  # 一个 404 的 .sha256 就足以绕过唯一的完整性校验。现在默认拒绝。
  if [ "$ALLOW_UNSIGNED" != "1" ]; then
    die "发布源没有提供 .sha256：$URL.sha256" \
      "无法确认包完整/未被篡改，默认拒绝安装" \
      "确认这个源可信后加 --allow-unsigned，或换官方 https 源"
  fi
  warn "发布源没提供 .sha256（已显式允许），跳过校验：$URL"
else
  GOT_SUM="$(sha256_of "$TMP/$ARTIFACT")" || die "本机没有 sha256 工具" \
    "需要 sha256sum / shasum / openssl 之一"
  if [ "$WANT_SUM" != "$GOT_SUM" ]; then
    err "SHA256 不匹配，拒绝安装"
    printf '    期望 %s\n' "$WANT_SUM" >&2
    printf '    实际 %s\n' "$GOT_SUM" >&2
    die "下载的包可能被截断或篡改" \
      "重试一次；仍失败请检查下载源是否为官方地址：$BASE_URL"
  fi
  ok "SHA256 一致：$GOT_SUM"
fi

step "解压"
tar -xzf "$TMP/$ARTIFACT" -C "$TMP" || die "解压失败：$TMP/$ARTIFACT" "包可能损坏，删除重下"
# 归档顶层必须是恰好一个目录
TOPS=""
for d in "$TMP"/*/; do
  [ -d "$d" ] || continue
  TOPS="$TOPS$d
"
done
TOP_COUNT="$(printf '%s' "$TOPS" | grep -c . || true)"
[ "$TOP_COUNT" = "1" ] || die "归档结构异常：期望单个顶层目录，实际 $TOP_COUNT 个" \
  "包可能损坏或不是官方发布包"
PKG_DIR="$(printf '%s' "$TOPS" | head -1)"
PKG_DIR="${PKG_DIR%/}"
ok "解压到 $(basename "$PKG_DIR")"
[ -f "$PKG_DIR/install.sh" ] || die "包里没有 install.sh" "不是有效的 proxyctl 发布包"
[ -f "$PKG_DIR/proxyctl" ] || die "包里没有原生二进制 proxyctl" "不是有效的 proxyctl 发布包"

step "运行安装器"
info "bash $PKG_DIR/install.sh $PASSTHRU"
printf '\n'
# shellcheck disable=SC2086  # PASSTHRU 就是要按空格拆开
rc=0
bash "$PKG_DIR/install.sh" $PASSTHRU || rc=$?
if [ "$rc" != 0 ]; then
  die "安装器返回失败（退出码 ${rc}）" "看上面的报错；包已解压在 ${PKG_DIR}（会被自动清理）"
fi
