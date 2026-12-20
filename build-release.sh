#!/usr/bin/env bash
# 打包 proxyctl 发布归档。
#
# 用法：
#   bash build-release.sh                      # 版本取 Cargo.toml 的 [workspace.package].version，产物进 dist/
#   bash build-release.sh --version 0.3.1      # 覆盖版本号（仅改发布包标注，二进制内嵌版本仍来自 Cargo.toml）
#   bash build-release.sh --skip-build         # 跳过 cargo build，复用 target/release/proxyctl
#   bash build-release.sh --out /tmp/rel       # 指定输出目录
#   bash build-release.sh --all-arch           # 额外尝试交叉打包（默认只打本机）
#
# 构建：调用 `cargo build --release --bin proxyctl`，把 target/release/proxyctl
# 作为包内原生二进制 `proxyctl` 打包。整个归档不包含任何 *.py 文件，
# 打包与自检只依赖系统原生命令（awk/sed/find/tar/sha256sum|shasum|openssl），不依赖 Python。
#
# 产物（发布源就是一个能放这三个东西的目录）：
#   latest.txt                              —— 最新版本号（一行）
#   proxyctl-<ver>-<os>-<arch>.tar.gz       —— 发布归档
#   proxyctl-<ver>-<os>-<arch>.tar.gz.sha256 —— 校验和（格式：<hex>␣␣<文件名>）
#
# 归档内顶层恰好一个目录 proxyctl-<ver>-<os>-<arch>/，含 MANIFEST.json。
# MANIFEST.json 的 files 数组是「升级时会被替换的程序本体」，**不含 MANIFEST.json 自身**
# （自引用哈希不可能），也不含 nodes.json / subs.json / runtime/ / backups/。
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PKG="proxyctl"
OUT_DIR="$REPO_ROOT/dist"
WANT_VER=""
SKIP_BUILD=0
ALL_ARCH=0
STAGE_ROOT=""
CHECK_ROOT=""

usage() {
  cat <<'USAGE'
打包 proxyctl 发布归档。

用法：
  bash build-release.sh                    # 版本取 Cargo.toml 的 [workspace.package].version，产物进 dist/
  bash build-release.sh --version 0.3.1    # 覆盖版本号
  bash build-release.sh --skip-build       # 跳过 cargo build，复用 target/release/proxyctl
  bash build-release.sh --out /tmp/rel     # 指定输出目录

产物：
  latest.txt
  proxyctl-<ver>-<os>-<arch>.tar.gz
  proxyctl-<ver>-<os>-<arch>.tar.gz.sha256
USAGE
}

while [ $# -gt 0 ]; do
  case "$1" in
    --version)
      [ $# -ge 2 ] || { echo "✘ --version 需要版本号" >&2; exit 1; }
      WANT_VER="$2"; shift 2 ;;
    --version=*) WANT_VER="${1#--version=}"; shift ;;
    --out)
      [ $# -ge 2 ] || { echo "✘ --out 需要目录" >&2; exit 1; }
      OUT_DIR="$2"; shift 2 ;;
    --out=*) OUT_DIR="${1#--out=}"; shift ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    --all-arch) ALL_ARCH=1; shift ;;
    --help|-h) usage; exit 0 ;;
    *) echo "✘ 未知参数：$1（--help 看用法）" >&2; exit 1 ;;
  esac
done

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

cleanup() {
  # $? 必须在函数体第一行就取：后面任何命令都会覆盖它。
  # （之前 trap 里先跑 rm -rf 再调 cleanup，失败码被 rm 的 0 顶掉，
  #   自检 die 之后脚本仍然 exit 0，CI 会当成打包成功。）
  rc=$?
  trap - EXIT INT TERM
  if [ -n "$STAGE_ROOT" ] && [ -d "$STAGE_ROOT" ]; then rm -rf "$STAGE_ROOT"; fi
  if [ -n "$CHECK_ROOT" ] && [ -d "$CHECK_ROOT" ]; then rm -rf "$CHECK_ROOT"; fi
  exit $rc
}
trap cleanup EXIT INT TERM

# ---- 平台 ----
case "$(uname -s)" in
  Darwin) OS="darwin" ;;
  Linux)  OS="linux" ;;
  *) die "不支持的系统：$(uname -s)" ;;
esac
case "$(uname -m)" in
  arm64|aarch64) ARCH="arm64" ;;
  x86_64|amd64|x64) ARCH="x86_64" ;;
  *) die "不支持的架构：$(uname -m)" ;;
esac

# ---- 版本 ----
# 版本号唯一来源：根 Cargo.toml 的 [workspace.package] version = "..."
CARGO_VER="$(awk '
  /^\[workspace\.package\]/ { in_pkg=1; next }
  /^\[/ { in_pkg=0 }
  in_pkg && /^[[:space:]]*version[[:space:]]*=/ {
    line=$0
    sub(/^[^=]*=[[:space:]]*"/, "", line)
    sub(/".*$/, "", line)
    print line
    exit
  }
' "$REPO_ROOT/Cargo.toml" 2>/dev/null || true)"
if [ -n "$WANT_VER" ]; then
  VER="$WANT_VER"
  if [ -n "$CARGO_VER" ] && [ "$CARGO_VER" != "$VER" ]; then
    warn "版本覆盖：发布包标注为 $VER，但 cargo 构建的二进制内嵌版本仍是 Cargo.toml 的 $CARGO_VER"
    warn "如需 --version 与包一致，请同步修改 Cargo.toml 的 [workspace.package].version 后重新构建"
  fi
else
  VER="$CARGO_VER"
  [ -n "$VER" ] || die "读不到版本号：$REPO_ROOT/Cargo.toml 里没有 [workspace.package] version = \"...\"" \
    "用 --version 显式指定"
fi
case "$VER" in
  *[!0-9A-Za-z._-]*) die "版本号非法：$VER" "只允许数字、字母、点、下划线、连字符" ;;
esac

step "打包 proxyctl $VER ($OS/$ARCH)"
printf '  %-10s %s\n' "仓库" "$REPO_ROOT"
printf '  %-10s %s\n' "输出目录" "$OUT_DIR"
printf '  %-10s %s\n' "Cargo版本" "${CARGO_VER:-未读到}"
printf '  %-10s %s\n' "构建方式" "$([ "$SKIP_BUILD" = 1 ] && echo '复用已有二进制 (--skip-build)' || echo 'cargo build --release --bin proxyctl')"

# ---- 前置检查：必需文件都在 ----
required_files="Cargo.toml monitor-vps.local.example.json README.md TUN.md install.sh get.sh bin/sing-box"
missing=""
for f in $required_files; do
  [ -f "$REPO_ROOT/$f" ] || missing="$missing $f"
done
if [ -n "$missing" ]; then
  die "仓库缺少必需文件：$missing" \
    "bin/sing-box 是 32MB 内核二进制，发布包必须带；先跑 proxyctl setup 或手动放入"
fi
# 打包 / 自检用到的原生 sha256 工具（不依赖 Python）
if ! command -v sha256sum >/dev/null 2>&1 && ! command -v shasum >/dev/null 2>&1 && ! command -v openssl >/dev/null 2>&1; then
  die "找不到 sha256 工具：需要 sha256sum、shasum 或 openssl 之一"
fi
sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    openssl dgst -sha256 "$1" | sed 's/.*= *//'
  fi
}
json_escape() { printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'; }
[ -d "$REPO_ROOT/assets/srss" ] || die "缺少 assets/srss/（分流规则集）"
n_srs="$(ls -1 "$REPO_ROOT"/assets/srss/*.srs 2>/dev/null | wc -l | tr -d ' ')"
[ "$n_srs" -gt 0 ] || die "assets/srss/ 里没有 .srs 规则集" "先跑 proxyctl rules update"

# 平台任务目录：macOS 带 launchd/，Linux 带 systemd/；两个都带也无妨（体积很小），
# 但严格按平台只带一个，包更干净、install.sh 的分支也更明确。
if [ "$OS" = "darwin" ]; then
  TASK_DIRS="launchd"
  [ -f "$REPO_ROOT/launchd/install.sh" ] || die "缺少 launchd/install.sh"
else
  TASK_DIRS="systemd"
  [ -f "$REPO_ROOT/systemd/install.sh" ] || die "缺少 systemd/install.sh" \
    "Linux 发布包需要 systemd 模板；先确认 systemd/ 已提交"
fi

# ---- 构建原生二进制 ----
step "构建原生二进制"
TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"
case "$TARGET_DIR" in
  /*) ;;
  *) TARGET_DIR="$REPO_ROOT/$TARGET_DIR" ;;
esac
BIN_SRC="$TARGET_DIR/release/proxyctl"
if [ "$SKIP_BUILD" = 1 ]; then
  [ -x "$BIN_SRC" ] || die "--skip-build 需要已编译的二进制：$BIN_SRC" \
    "先执行：cargo build --release --bin proxyctl"
  info "跳过构建，复用已有二进制：$BIN_SRC"
else
  command -v cargo >/dev/null 2>&1 || die "找不到 cargo，无法构建 proxyctl" \
    "安装 Rust 工具链，或先手动编译后加 --skip-build"
  info "执行：cargo build --release --bin proxyctl"
  (cd "$REPO_ROOT" && cargo build --release --bin proxyctl) || die "cargo build --release --bin proxyctl 失败"
  [ -x "$BIN_SRC" ] || die "构建完成但找不到可执行文件：$BIN_SRC" \
    "检查 Cargo.toml / crates/proxyctl-cli/Cargo.toml 是否定义了 [[bin]] name = \"proxyctl\""
  ok "构建完成：$BIN_SRC"
fi

# ---- 暂存目录 ----
STAGE_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/proxyctl-release.XXXXXX")" || die "创建暂存目录失败"
PKG_NAME="proxyctl-$VER-$OS-$ARCH"
STAGE="$STAGE_ROOT/$PKG_NAME"
mkdir -p "$STAGE"

step "收集文件"
copy_into() {  # copy_into <源路径（仓库相对或绝对）> <包内相对路径>
  case "$1" in
    /*) src="$1" ;;
    *) src="$REPO_ROOT/$1" ;;
  esac
  rel="${2:-$1}"
  [ -f "$src" ] || die "缺少文件：$1"
  mkdir -p "$STAGE/$(dirname "$rel")"
  cp -p "$src" "$STAGE/$rel"
}

# 程序本体：单一原生 Rust 二进制（升级时会被替换）
copy_into "$BIN_SRC" proxyctl
copy_into monitor-vps.local.example.json
copy_into README.md
copy_into TUN.md
copy_into install.sh
copy_into get.sh
copy_into bin/sing-box
for f in "$REPO_ROOT"/assets/srss/*.srs; do
  copy_into "assets/srss/$(basename "$f")"
done
if [ "$OS" = "darwin" ]; then
  for f in "$REPO_ROOT"/launchd/*.plist "$REPO_ROOT"/launchd/install.sh; do
    [ -f "$f" ] || continue
    copy_into "launchd/$(basename "$f")"
  done
else
  for f in "$REPO_ROOT"/systemd/*.service "$REPO_ROOT"/systemd/*.timer "$REPO_ROOT"/systemd/install.sh; do
    [ -f "$f" ] || continue
    copy_into "systemd/$(basename "$f")"
  done
fi
ok "已收集到暂存目录"
printf '%s\n' "$VER" > "$STAGE/VERSION"
chmod 644 "$STAGE/VERSION"
ok "VERSION = $VER"

# ---- MANIFEST.json ----
# 用原生 shell 工具生成（awk/sed/find + sha256），不依赖 Python。
# 每个 files 条目保持单行，方便 install.sh 与自检用 sed 解析：
#   {"path": "...", "size": N, "sha256": "<hex>"},
step "生成 MANIFEST.json"
BUILT_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
ENTRIES="$STAGE_ROOT/manifest.entries"
FILELIST="$STAGE_ROOT/filelist"
: > "$ENTRIES"
(cd "$STAGE" && find . -type f | sed 's|^\./||' | LC_ALL=C sort) > "$FILELIST"
N_FILES=0
TOTAL_BYTES=0
while IFS= read -r rel; do
  [ -n "$rel" ] || continue
  [ "$rel" = "MANIFEST.json" ] && continue   # 自引用：MANIFEST 不能含自己的哈希
  p="$STAGE/$rel"
  size="$(wc -c < "$p" | tr -d '[:space:]')"
  sum="$(sha256_file "$p")"
  printf '    {"path": "%s", "size": %s, "sha256": "%s"},\n' \
    "$(json_escape "$rel")" "$size" "$sum" >> "$ENTRIES"
  N_FILES=$((N_FILES + 1))
  TOTAL_BYTES=$((TOTAL_BYTES + size))
done < "$FILELIST"
[ "$N_FILES" -gt 0 ] || die "暂存目录为空，无法生成 MANIFEST.json"
# VERSION 必须进清单：proxyctl update 只按 files 清单替换文件，
# 不在清单里的 VERSION 升级后会停在旧版本号，和程序本体对不上。
{
  printf '{\n'
  printf '  "name": "proxyctl",\n'
  printf '  "version": "%s",\n' "$(json_escape "$VER")"
  printf '  "os": "%s",\n' "$OS"
  printf '  "arch": "%s",\n' "$ARCH"
  printf '  "built_at": "%s",\n' "$BUILT_AT"
  printf '  "files": [\n'
  sed '$ s/,$//' "$ENTRIES"
  printf '\n  ]\n}\n'
} > "$STAGE/MANIFEST.json"
ok "MANIFEST.json 已生成"
info "files: $N_FILES, total $(awk -v b="$TOTAL_BYTES" 'BEGIN { printf "%.1f MB", b / 1048576 }')"

# ---- 可执行位 ----
chmod 755 "$STAGE/proxyctl" "$STAGE/bin/sing-box"
[ -f "$STAGE/install.sh" ] && chmod 755 "$STAGE/install.sh"
[ -f "$STAGE/get.sh" ] && chmod 755 "$STAGE/get.sh"
[ -f "$STAGE/launchd/install.sh" ] && chmod 755 "$STAGE/launchd/install.sh"
[ -f "$STAGE/systemd/install.sh" ] && chmod 755 "$STAGE/systemd/install.sh"

# ---- 打包 ----
step "生成归档"
mkdir -p "$OUT_DIR"
ARTIFACT="$PKG_NAME.tar.gz"
TARBALL="$OUT_DIR/$ARTIFACT"
rm -f "$TARBALL" "$TARBALL.sha256"

# 用 --owner/--group 归零：发布包不该带本机的 uid/gid。
# macOS 的 bsdtar 不支持 --owner，GNU tar 才支持 —— 按 tar 类型选参数。
tar_flags="-czf"
if tar --version 2>/dev/null | grep -q 'GNU tar'; then
  tar --owner=0 --group=0 --numeric-owner $tar_flags "$TARBALL" -C "$STAGE_ROOT" "$PKG_NAME"
else
  COPYFILE_DISABLE=1 tar $tar_flags "$TARBALL" -C "$STAGE_ROOT" "$PKG_NAME"
fi
ok "归档：${TARBALL}（$(wc -c < "$TARBALL" | awk '{printf "%.1f MB", $1/1048576}')）"

# ---- .sha256（两个空格分隔，和 sha256sum 输出一致）----
SUM="$(sha256_file "$TARBALL")"
printf '%s  %s\n' "$SUM" "$ARTIFACT" > "$TARBALL.sha256"
ok "校验和：$TARBALL.sha256"
info "$SUM  $ARTIFACT"

# ---- latest.txt ----
printf '%s\n' "$VER" > "$OUT_DIR/latest.txt"
ok "latest.txt = $VER"

# ---- 自检：解压到临时目录，逐文件核对 ----
step "自检"
CHECK_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/proxyctl-verify.XXXXXX")" || die "创建自检目录失败"
# CHECK_ROOT 的清理由上面的 cleanup 统一做，不要在这里再挂一个 trap（会吞掉失败码）

tar -xzf "$TARBALL" -C "$CHECK_ROOT" || die "自检失败：归档解不开"
# 顶层必须恰好一个目录
tops=0
for d in "$CHECK_ROOT"/*/; do [ -d "$d" ] && tops=$((tops + 1)); done
[ "$tops" = 1 ] || die "自检失败：归档顶层目录数为 ${tops}，期望 1"
VERIFY_DIR="$CHECK_ROOT/$PKG_NAME"
[ -d "$VERIFY_DIR" ] || die "自检失败：解压后的顶层目录不是 $PKG_NAME"
[ -f "$VERIFY_DIR/MANIFEST.json" ] || die "自检失败：缺少 MANIFEST.json"
ok "归档结构正确（顶层单目录 ${PKG_NAME}）"

# 逐个比对 MANIFEST 里的 size 与 sha256，并确认没有多出来的文件（原生工具解析）
MF_VER="$(sed -n 's/^  "version": "\(.*\)",$/\1/p' "$VERIFY_DIR/MANIFEST.json" | head -1)"
[ "$MF_VER" = "$VER" ] || die "自检失败：MANIFEST version ($MF_VER) 与 $VER 不一致"
MF_FILES="$CHECK_ROOT/manifest.files"
DECLARED="$CHECK_ROOT/declared.txt"
ACTUAL="$CHECK_ROOT/actual.txt"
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
' "$VERIFY_DIR/MANIFEST.json" > "$MF_FILES"
[ -s "$MF_FILES" ] || die "自检失败：MANIFEST.json 里解析不到 files 条目"
TAB="$(printf '\t')"
: > "$DECLARED"
checked=0
bad=0
while IFS="$TAB" read -r rel size want_sum; do
  [ -n "$rel" ] || continue
  checked=$((checked + 1))
  printf '%s\n' "$rel" >> "$DECLARED"
  p="$VERIFY_DIR/$rel"
  if [ ! -f "$p" ]; then err "自检失败：$rel 缺失"; bad=1; continue; fi
  got_size="$(wc -c < "$p" | tr -d '[:space:]')"
  if [ "$got_size" != "$size" ]; then
    err "自检失败：$rel 大小不符（$got_size != $size）"; bad=1; continue
  fi
  got_sum="$(sha256_file "$p")"
  if [ "$got_sum" != "$want_sum" ]; then err "自检失败：$rel sha256 不符"; bad=1; fi
done < "$MF_FILES"
[ "$bad" = 0 ] || die "自检失败：MANIFEST 与归档内容不一致"
ok "$checked 个文件全部通过 size 与 sha256 校验"
(cd "$VERIFY_DIR" && find . -type f | sed 's|^\./||' | LC_ALL=C sort) > "$ACTUAL"
while IFS= read -r rel; do
  [ -n "$rel" ] || continue
  [ "$rel" = "MANIFEST.json" ] && continue
  if ! grep -Fxq "$rel" "$DECLARED"; then
    err "自检失败：归档里有 MANIFEST 未声明的文件：$rel"
    bad=1
  fi
done < "$ACTUAL"
[ "$bad" = 0 ] || die "自检失败：MANIFEST 与归档内容不一致"
ok "MANIFEST 与归档内容一致"

# 关键文件必须在
for f in proxyctl bin/sing-box VERSION MANIFEST.json install.sh; do
  [ -f "$VERIFY_DIR/$f" ] || die "自检失败：包里缺少 $f"
done
[ -x "$VERIFY_DIR/proxyctl" ] || die "自检失败：proxyctl 不是可执行的原生二进制"
PY_FOUND="$(cd "$VERIFY_DIR" && find . -name '*.py')"
if [ -n "$PY_FOUND" ]; then
  die "自检失败：归档里不应包含任何 *.py 文件" "$PY_FOUND"
fi
ok "关键文件齐全（proxyctl / bin/sing-box / VERSION / MANIFEST.json / install.sh，无 *.py）"

# 平台任务目录对得上
if [ "$OS" = "darwin" ]; then
  [ -d "$VERIFY_DIR/launchd" ] || die "自检失败：darwin 包缺少 launchd/"
  [ -f "$VERIFY_DIR/launchd/install.sh" ] || die "自检失败：缺少 launchd/install.sh"
else
  [ -d "$VERIFY_DIR/systemd" ] || die "自检失败：linux 包缺少 systemd/"
  [ -f "$VERIFY_DIR/systemd/install.sh" ] || die "自检失败：缺少 systemd/install.sh"
fi
ok "平台任务目录正确（$TASK_DIRS/）"

# 占位符必须还在（没渲染的模板才正确 —— 渲染发生在安装时）。
# 反过来也要检查：模板若被误渲染成绝对路径，包里会泄漏构建机的路径。
# 只查模板文件本身，不查 */install.sh —— 那里面本来就有 "s|__ROOT__|$ROOT|g" 这类代码。
TPL_FILES=""
for f in "$VERIFY_DIR/$TASK_DIRS"/*.plist "$VERIFY_DIR/$TASK_DIRS"/*.service \
         "$VERIFY_DIR/$TASK_DIRS"/*.timer; do
  [ -f "$f" ] && TPL_FILES="$TPL_FILES $f"
done
[ -n "$TPL_FILES" ] || die "自检失败：$TASK_DIRS/ 下没有任何模板文件"
# shellcheck disable=SC2086
if ! grep -lq '__ROOT__' $TPL_FILES 2>/dev/null; then
  die "自检失败：$TASK_DIRS/ 模板里没有 __ROOT__ 占位符" \
    "模板应在安装时才渲染，不能把构建机的绝对路径打进发布包"
fi
# shellcheck disable=SC2086
LEAK="$(grep -l "$REPO_ROOT" $TPL_FILES 2>/dev/null || true)"
if [ -n "$LEAK" ]; then
  die "自检失败：$TASK_DIRS/ 里泄漏了构建机路径 $REPO_ROOT" \
    "模板被误渲染了；检查是否有人手改了 $TASK_DIRS/ 下的模板"
fi
ok "模板占位符完好（安装时才渲染）"

# 不该出现的东西
for bad in nodes.json subs.json runtime backups __pycache__ .git .snapshots; do
  if [ -e "$VERIFY_DIR/$bad" ]; then
    die "自检失败：包里不该有 $bad" "build-release.sh 的 copy_into 清单漏了排除"
  fi
done
ok "无用户数据/运行时垃圾（nodes.json、subs.json、runtime/、__pycache__）"

# 归档里不能有可疑路径
tar -tzf "$TARBALL" > "$CHECK_ROOT/tar-list.txt"
if grep -Eq '(^/|/\.\./|^\.\./)' "$CHECK_ROOT/tar-list.txt"; then
  die "自检失败：归档里有绝对路径或 .. 路径" "proxyctl update 会拒绝这种包"
fi
ok "归档内路径安全（无绝对路径、无 ..）"

step "完成"
printf '  %-12s %s\n' "归档" "$TARBALL"
printf '  %-12s %s\n' "校验和" "$TARBALL.sha256"
printf '  %-12s %s\n' "版本文件" "$OUT_DIR/latest.txt"
printf '\n'
info "发布源就是这个目录（${OUT_DIR}）：把这三个文件一起传上去即可。"
info "本地验证升级："
info "  proxyctl update --source $OUT_DIR --check"
info "  proxyctl update --source $OUT_DIR"
printf '\n'
