#!/usr/bin/env bash
# 打包 proxyctl 发布归档。
#
# 用法：
#   bash build-release.sh                      # 版本取 proxyctl 里的 VERSION，产物进 dist/
#   bash build-release.sh --version 0.3.1      # 覆盖版本号
#   bash build-release.sh --out /tmp/rel       # 指定输出目录
#   bash build-release.sh --all-arch           # 额外尝试交叉打包（默认只打本机）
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
ALL_ARCH=0
STAGE_ROOT=""
CHECK_ROOT=""

usage() {
  cat <<'USAGE'
打包 proxyctl 发布归档。

用法：
  bash build-release.sh                    # 版本取 proxyctl 里的 VERSION，产物进 dist/
  bash build-release.sh --version 0.3.1    # 覆盖版本号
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
VER="$WANT_VER"
if [ -z "$VER" ]; then
  VER="$(sed -n 's/^VERSION = "\(.*\)"/\1/p' "$REPO_ROOT/proxyctl" | head -1)"
  [ -n "$VER" ] || die "读不到版本号：$REPO_ROOT/proxyctl 里没有 VERSION = \"...\"" \
    "用 --version 显式指定"
fi
case "$VER" in
  *[!0-9A-Za-z._-]*) die "版本号非法：$VER" "只允许数字、字母、点、下划线、连字符" ;;
esac

step "打包 proxyctl $VER ($OS/$ARCH)"
printf '  %-10s %s\n' "仓库" "$REPO_ROOT"
printf '  %-10s %s\n' "输出目录" "$OUT_DIR"

# ---- 前置检查：必需文件都在 ----
required_files="proxyctl subcmd.py watchdog.py monitor-vps.py refresh-free-nodes.py
helperd.py monitor-vps.local.example.json README.md TUN.md install.sh get.sh bin/sing-box"
missing=""
for f in $required_files; do
  [ -f "$REPO_ROOT/$f" ] || missing="$missing $f"
done
if [ -n "$missing" ]; then
  die "仓库缺少必需文件：$missing" \
    "bin/sing-box 是 32MB 内核二进制，发布包必须带；先跑 proxyctl setup 或手动放入"
fi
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

# ---- 暂存目录 ----
STAGE_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/proxyctl-release.XXXXXX")" || die "创建暂存目录失败"
PKG_NAME="proxyctl-$VER-$OS-$ARCH"
STAGE="$STAGE_ROOT/$PKG_NAME"
mkdir -p "$STAGE"

step "收集文件"
copy_into() {  # copy_into <仓库相对路径> <包内相对路径>
  src="$REPO_ROOT/$1"; rel="${2:-$1}"
  [ -f "$src" ] || die "缺少文件：$1"
  mkdir -p "$STAGE/$(dirname "$rel")"
  cp -p "$src" "$STAGE/$rel"
}

# 程序本体（升级时会被替换的）
copy_into proxyctl
copy_into subcmd.py
copy_into watchdog.py
copy_into monitor-vps.py
copy_into refresh-free-nodes.py
copy_into helperd.py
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

# ---- 版本号一致性 ----
# `proxyctl` 里的 VERSION 常量才是运行时真相（--version、update 的版本比较都用它）。
# --version 只改 VERSION 文件而不改常量，会打出一个「文件写 0.3.1、程序自称 0.3.0」的包，
# 装上之后 update 会永远认为有新版本、无限重复升级。所以覆盖版本时必须同步改常量。
PY="$(command -v python3 || true)"
[ -n "$PY" ] || die "找不到 python3，打包和 MANIFEST 校验都要它"
SRC_VER="$(sed -n 's/^VERSION = "\(.*\)"/\1/p' "$STAGE/proxyctl" | head -1)"
if [ -n "$SRC_VER" ] && [ "$SRC_VER" != "$VER" ]; then
  "$PY" - "$STAGE/proxyctl" "$SRC_VER" "$VER" <<'PY' || die "改写 proxyctl 里的 VERSION 常量失败"
import io, sys
path, old, new = sys.argv[1:4]
with io.open(path, encoding="utf-8") as f:
    text = f.read()
before = 'VERSION = "%s"' % old
after = 'VERSION = "%s"' % new
if text.count(before) != 1:
    sys.stderr.write("  VERSION 常量出现 %d 次，无法安全改写\n" % text.count(before))
    sys.exit(1)
with io.open(path, "w", encoding="utf-8") as f:
    f.write(text.replace(before, after, 1))
PY
  chmod 755 "$STAGE/proxyctl"
  ok "proxyctl 里的 VERSION 常量已改写：$SRC_VER → $VER"
elif [ -z "$SRC_VER" ]; then
  die "在 proxyctl 里找不到 VERSION = \"...\" 常量" "运行时版本号和发布包版本号必须一致"
fi

# ---- VERSION ----
printf '%s\n' "$VER" > "$STAGE/VERSION"
chmod 644 "$STAGE/VERSION"
ok "VERSION = $VER"

# ---- MANIFEST.json ----
# 用 python 生成：JSON 转义和 sha256 都交给标准库，别在 shell 里拼。
PY="$(command -v python3 || true)"
[ -n "$PY" ] || die "找不到 python3，无法生成 MANIFEST.json"
"$PY" - "$STAGE" "$VER" "$OS" "$ARCH" <<'PY' || die "生成 MANIFEST.json 失败"
import datetime
import hashlib
import json
import os
import sys

stage, ver, os_name, arch = sys.argv[1:5]
files = []
for root, dirs, names in os.walk(stage):
    dirs.sort()
    for name in sorted(names):
        p = os.path.join(root, name)
        rel = os.path.relpath(p, stage).replace(os.sep, "/")
        if rel == "MANIFEST.json":
            continue          # 自引用：MANIFEST 不能含自己的哈希
        # VERSION 必须进清单：proxyctl update 只按 files 清单替换文件，
        # 不在清单里的 VERSION 升级后会停在旧版本号，和程序本体对不上。
        with open(p, "rb") as f:
            data = f.read()
        files.append({"path": rel, "size": len(data),
                      "sha256": hashlib.sha256(data).hexdigest()})

manifest = {
    "name": "proxyctl",
    "version": ver,
    "os": os_name,
    "arch": arch,
    "built_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "python_min": "3.9",
    "files": files,
}
with open(os.path.join(stage, "MANIFEST.json"), "w", encoding="utf-8") as f:
    json.dump(manifest, f, ensure_ascii=False, indent=2)
    f.write("\n")
print("  files: %d, total %.1f MB" % (len(files), sum(x["size"] for x in files) / 1048576))
PY
ok "MANIFEST.json 已生成"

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
SUM="$(python3 - "$TARBALL" <<'PY'
import hashlib, sys
h = hashlib.sha256()
with open(sys.argv[1], "rb") as f:
    for chunk in iter(lambda: f.read(1 << 20), b""):
        h.update(chunk)
print(h.hexdigest())
PY
)"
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

# 逐个比对 MANIFEST 里的 sha256，并确认没有多出来的文件
"$PY" - "$VERIFY_DIR" <<'PY' || die "自检失败：MANIFEST 与归档内容不一致"
import hashlib
import json
import os
import sys

root = sys.argv[1]
mf = json.load(open(os.path.join(root, "MANIFEST.json"), encoding="utf-8"))
bad = []
for f in mf["files"]:
    p = os.path.join(root, f["path"])
    if not os.path.exists(p):
        bad.append("%s 缺失" % f["path"]); continue
    data = open(p, "rb").read()
    if len(data) != f["size"]:
        bad.append("%s 大小不符（%d != %d）" % (f["path"], len(data), f["size"])); continue
    if hashlib.sha256(data).hexdigest() != f["sha256"]:
        bad.append("%s sha256 不符" % f["path"])
declared = {f["path"] for f in mf["files"]} | {"MANIFEST.json", "VERSION"}
actual = set()
for base, dirs, names in os.walk(root):
    for n in names:
        actual.add(os.path.relpath(os.path.join(base, n), root).replace(os.sep, "/"))
extra = sorted(actual - declared)
if extra:
    bad.append("归档里有 MANIFEST 未声明的文件：%s" % ", ".join(extra[:5]))
if bad:
    print("  " + "\n  ".join(bad), file=sys.stderr)
    sys.exit(1)
print("  %d 个文件全部通过 sha256 校验" % len(mf["files"]))
PY
ok "MANIFEST 与归档内容一致"

# 关键文件必须在
for f in proxyctl helperd.py bin/sing-box VERSION MANIFEST.json install.sh; do
  [ -f "$VERIFY_DIR/$f" ] || die "自检失败：包里缺少 $f"
done
ok "关键文件齐全（proxyctl / helperd.py / bin/sing-box / VERSION / MANIFEST.json / install.sh）"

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
if grep -l "$REPO_ROOT" $TPL_FILES 2>/dev/null | head -3 | grep -q .; then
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
if tar -tzf "$TARBALL" | grep -Eq '(^/|/\.\./|^\.\./)'; then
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
