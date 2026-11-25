#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""helperd — proxyctl 的特权助手（root LaunchDaemon）。

为什么需要它
  TUN 模式必须由 root 起 sing-box，而普通用户进程无法提权。每次操作都弹一次管理员
  密码体验差，还容易让人养成"随手 sudo"的习惯。助手把提权收敛成"安装一次"：
  root 常驻进程只监听一个 Unix socket，按 uid 白名单 + 命令白名单执行固定 argv，
  绝不拼接 shell。所以即使 GUI 被攻破，它能做的也只有下面这几条固定命令。

协议（AF_UNIX SOCK_STREAM，一行一个 JSON，一个连接一次请求）
  请求   {"v": 1, "cmd": "up", "args": ["--tun"]}
  成功   {"ok": true, "code": 0, "out": "...", "err": "...", "ms": 123}
  失败   {"ok": false, "error": "人类可读中文", "code": "forbidden"}
  ok=true 只表示"助手执行了这条命令"，code 是 proxyctl 的退出码（可能非 0）；
  ok=false 是助手自己拒绝/失败，code 是短标识：
    forbidden / invalid / too_large / timeout / busy / exec / internal

安全边界
  · root 只执行 /Library/Application Support/proxyctl/code 下的副本（root:wheel，
    组/他人不可写）；仓库在用户目录里，改仓库不会变成 root 执行；
  · socket 0660 root:staff，对端 uid 必须是 state.allowed_uids（安装者）+ 0；
  · 命令白名单是 argv 的精确映射，参数只接受枚举值（多一个参数就是 invalid）；
  · 子进程注入 SUDO_UID/SUDO_GID=对端 uid/gid —— 否则 proxyctl 会把
    runtime/config.json 与 api_secret 写成 root:0600，普通用户 GUI 读不到 secret，
    Clash API 一律 401；
  · 审计 JSONL（ts/peer_uid/cmd/args/ok/code/ms），超过 2MB 轮转一份；
  · flock 串行：proxyctl 内部不是并发安全的，两个特权操作并行会互相覆盖配置。

入口（由 `proxyctl helper ...` 转发，也可直接 python3 helperd.py ...）
  install [--uid N] [--python P]   安装/升级（需要 root）
  uninstall                        卸载（需要 root，保留审计日志）
  status [--json]                  查看状态（不需要 root）
  serve --root                     （launchd 内部）前台跑 socket 服务
"""
from __future__ import annotations

import argparse
import datetime
import fcntl
import grp
import json
import os
import plistlib
import shutil
import signal
import socket
import stat
import struct
import subprocess
import sys
import threading
import time
from pathlib import Path

# 与 proxyctl 的 VERSION 同步：安装时写进 state，用来判断"助手是不是这套程序的"。
# 0.3.4：restart 多放行 --no-tun（界面关掉 TUN 开关用）。**必须在旧助手重装/重启后
# 才生效** —— 白名单是进程内存里的常量，光改文件不会热更新。
VERSION = "0.3.6"

# 代码目录：helperd.py 与 proxyctl 永远在同一层，所以从这里反推即可。
#
# 安全边界的关键：root 只执行这里的东西，所以安装时会把 proxyctl / subcmd.py /
# urilib.py / helperd.py 复制到 CODE_INSTALL_DIR（root:wheel，0755/0644），plist
# 与 run_command 都指向副本。仓库本身在 ~/Projects 下、属主是普通用户 —— 如果
# root 直接跑仓库里的脚本，任何以该用户身份运行的代码（被钓鱼的 GUI、恶意 npm
# 包）改一下 proxyctl 就能拿到 root，白名单也就形同虚设。
#
# 数据（nodes.json / runtime / backups）仍留在仓库，安装时记进 state["root"]，
# 由 proxyctl 的 PROXYCTL_HOME 指回去：代码可以只读，数据必须可写。
CODE_DIR = Path(__file__).resolve().parent
HELPERD = Path(__file__).resolve()
TEMPLATE = CODE_DIR / "launchd" / "com.zc.proxyctl.helper.plist"
CODE_INSTALL_DIR = Path("/Library/Application Support/proxyctl/code")
# 复制进 code 目录的文件：够 helper 跑白名单命令 + 再次执行 `helper install` 即可。
CODE_FILES = ("proxyctl", "subcmd.py", "urilib.py", "helperd.py")
CODE_TEMPLATE_DIR = "launchd"

# 系统路径。socket 放 /var/run（重启自动清空），state 放 /var/db（跨重启保留），
# 审计日志放 /var/log（保留给事后排查）。
SOCKET_PATH = Path("/var/run/proxyctl-helper.sock")
LOCK_PATH = Path("/var/run/proxyctl-helper.lock")
STATE_PATH = Path("/var/db/proxyctl/helper.json")
AUDIT_LOG = Path("/var/log/proxyctl-helper.log")
PLIST_PATH = Path("/Library/LaunchDaemons/com.zc.proxyctl.helper.plist")
LABEL = "com.zc.proxyctl.helper"

SOCKET_MODE = 0o660          # root:staff —— staff 组成员才连得上，uid 白名单再判一次
STATE_DIR_MODE = 0o700       # 白名单不给其他用户看
STATE_MODE = 0o600
AUDIT_MODE = 0o640           # 审计要能被管理员组读到，但不能被任意用户改
AUDIT_MAX = 2 * 1024 * 1024  # 超过 2MB 轮转一份
MAX_REQUEST = 8 * 1024       # 单条请求上限
MAX_CONN = 8                 # 同时在处理的连接数（超出直接回 busy）
READ_TIMEOUT = 5.0           # 读一行请求的超时
EXEC_TIMEOUT = 180.0         # proxyctl 执行超时（TUN 起内核、doctor --fix 都慢）
LOCK_TIMEOUT = 5.0           # 等执行锁的超时
PING_TIMEOUT = 2.0           # status/install 探测用
INSTALL_WAIT = 5.0           # 安装后等 socket 就绪的时间

# 失败响应的 code：短标识（Rust/前端直接透传给 UI 决定文案）。
E_FORBIDDEN = "forbidden"
E_INVALID = "invalid"
E_TOO_LARGE = "too_large"
E_TIMEOUT = "timeout"
E_BUSY = "busy"
E_EXEC = "exec"
E_INTERNAL = "internal"

# 命令白名单：cmd -> {args 元组: 真实 argv}。
# 只做精确匹配 —— 多一个参数、顺序不同、大小写不同都算 invalid。
# 这是整个助手的核心安全边界：任何"把 args 拼进命令行"的写法都会立刻变成
# 本地提权漏洞（例如 args=["--tun; rm -rf /"]），所以这里连 prefix 匹配都没有。
COMMANDS = {
    "up": {("--tun",): ("up", "--tun")},
    "down": {(): ("down",)},
    "restart": {(): ("restart",), ("--tun",): ("restart", "--tun"),
                ("--no-tun",): ("restart", "--no-tun")},
    "dns": {("on",): ("dns", "on"), ("off",): ("dns", "off")},
    "repair": {(): ("repair",)},
    "doctor": {("--fix",): ("doctor", "--fix")},
}

_C_OK, _C_WARN, _C_ERR, _C_DIM, _C_R = "\033[32m", "\033[33m", "\033[31m", "\033[2m", "\033[0m"
if not sys.stdout.isatty():
    _C_OK = _C_WARN = _C_ERR = _C_DIM = _C_R = ""


def _out(msg=""):
    print(msg, flush=True)


def _ok(msg):
    _out(f"{_C_OK}✔{_C_R} {msg}")


def _warn(msg):
    _out(f"{_C_WARN}!{_C_R} {msg}")


def _err(msg):
    # 错误一律走 stderr：GUI 用 `osascript … do shell script` 提权，那条路径只会把
    # stderr 回给调用方，写 stdout 的话"为什么装失败"就丢了。
    print(f"{_C_ERR}✘{_C_R} {msg}", file=sys.stderr, flush=True)


def _hint(msg):
    """失败时的补充说明：跟错误一起走 stderr，别让提权调用吞掉排查线索。"""
    print(f"{_C_DIM}·{_C_R} {msg}", file=sys.stderr, flush=True)


def _info(msg):
    _out(f"{_C_DIM}·{_C_R} {msg}")


def _now_iso():
    """带时区的 ISO 时间戳：审计日志跨时区/夏令时也能对上。"""
    return datetime.datetime.now().astimezone().isoformat(timespec="seconds")


def _is_root():
    try:
        return os.geteuid() == 0
    except AttributeError:      # 非 POSIX 平台没有 euid
        return False


def _need_root(action):
    """安装/卸载必须 root：写 /Library/LaunchDaemons、launchctl system 域都要 root。"""
    _err(f"需要 root：sudo proxyctl helper {action}")
    _hint("（App 里从「设置 → 特权助手」安装时会用系统授权弹窗提权）")
    return 1


def _run(argv, timeout=30):
    """跑一条系统命令，返回 (rc, stdout+stderr)。用于 launchctl。"""
    try:
        p = subprocess.run(argv, capture_output=True, text=True, timeout=timeout,
                           errors="replace")
    except FileNotFoundError:
        return 127, f"command not found: {argv[0]}"
    except subprocess.TimeoutExpired:
        return 124, f"timeout: {' '.join(argv)}"
    return p.returncode, ((p.stdout or "") + (p.stderr or "")).strip()


def _launchctl(argv, timeout=30):
    """launchctl 包装：命令不存在（非 macOS）时也返回结构化结果而不是抛异常。"""
    return _run(["launchctl"] + list(argv), timeout=timeout)


# --------------------------------------------------------------------------- 状态文件


def load_state():
    """读安装状态。读不到（没装 / 非 root 读 0600）就返回 {}，绝不抛异常：
    serve 启动时 state 缺失也要能跑（只是除 root 外谁都不许连）。"""
    try:
        data = json.loads(STATE_PATH.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    return data if isinstance(data, dict) else {}


def save_state(state):
    """写 state：目录 0700、文件 0600，先写临时文件再原子替换。

    内容是 uid 白名单与安装路径：不让别的用户读到"谁能用特权助手"，
    也不给"写一半崩溃留下空白名单"留窗口。"""
    parent = STATE_PATH.parent
    parent.mkdir(parents=True, exist_ok=True)
    try:
        os.chmod(parent, STATE_DIR_MODE)   # mkdir 在 umask 022 下是 0755
    except OSError:
        pass
    tmp = STATE_PATH.with_name(STATE_PATH.name + ".tmp")
    fd = os.open(str(tmp), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, STATE_MODE)
    try:
        os.write(fd, (json.dumps(state, ensure_ascii=False, indent=2) + "\n").encode("utf-8"))
    finally:
        os.close(fd)
    try:
        os.chmod(tmp, STATE_MODE)
    except OSError:
        pass
    os.replace(tmp, STATE_PATH)
    return STATE_PATH


def allowed_uids(state=None):
    """谁可以连助手：root（0）永远可以 + state 里记录的安装者 uid。

    state 缺失时只剩 root —— 这是刻意的失败安全方向：宁可让 GUI 拿到 forbidden
    提示重新安装，也不能让"读不到白名单"变成"谁都能提权"。"""
    st = state if state is not None else load_state()
    uids = {0}
    for u in st.get("allowed_uids") or []:
        try:
            uids.add(int(u))
        except (TypeError, ValueError):
            continue
    return uids


def merge_uids(state, uid):
    """安装/升级时把本次安装者并进白名单（旧 uid 保留：sudo 装过、后来 GUI 装，
    或者多账户共用一台机器）。返回排好序的 list。"""
    uids = set()
    for u in state.get("allowed_uids") or []:
        try:
            uids.add(int(u))
        except (TypeError, ValueError):
            continue
    if uid is not None:
        uids.add(int(uid))
    return sorted(uids)


def data_root():
    """数据根目录：安装时写进 state 的仓库路径；state 丢了就退回代码目录。

    老安装（0.3.4 及以前）没有 root 字段，此时代码就在仓库里，两者相同。"""
    r = load_state().get("root")
    if isinstance(r, str) and r:
        p = Path(r)
        if p.is_dir():
            return p
    return CODE_DIR


# --------------------------------------------------------------------------- 审计


_audit_lock = threading.Lock()


def audit(peer_uid, cmd, args, okv, code, ms, error=""):
    """记一条审计。写不进去也不能影响特权操作本身，所以异常一律吞掉。"""
    rec = {"ts": _now_iso(), "peer_uid": peer_uid, "cmd": cmd, "args": list(args),
           "ok": bool(okv), "code": code, "ms": int(ms)}
    if error:
        rec["error"] = error
    line = (json.dumps(rec, ensure_ascii=False) + "\n").encode("utf-8")
    with _audit_lock:
        try:
            try:
                if AUDIT_LOG.stat().st_size > AUDIT_MAX:
                    # 原地截断保留后一半，而不是 rename 成 .1：
                    # launchd 的 StandardOut/StandardError 一直握着这个文件的 fd，
                    # rename 之后控制台输出（含 traceback）会写进永不轮转的 .1。
                    # 审计的价值是"最近发生过什么"，不是长期归档。
                    keep = AUDIT_MAX // 2
                    with open(AUDIT_LOG, "rb") as f:
                        f.seek(-keep, os.SEEK_END)
                        tail = f.read()
                    # 从第一个换行之后开始写：否则新文件第一行是半条 JSON，
                    # 任何按行解析审计的脚本都会在这一行崩掉。
                    nl = tail.find(b"\n")
                    tail = tail[nl + 1:] if nl >= 0 else b""
                    fd = os.open(str(AUDIT_LOG),
                                 os.O_WRONLY | os.O_CREAT | os.O_TRUNC, AUDIT_MODE)
                    try:
                        os.write(fd, tail)
                    finally:
                        os.close(fd)
            except OSError:
                pass
            fd = os.open(str(AUDIT_LOG), os.O_WRONLY | os.O_CREAT | os.O_APPEND, AUDIT_MODE)
            try:
                os.write(fd, line)
            finally:
                os.close(fd)
        except OSError:
            pass


# --------------------------------------------------------------------------- 串行锁


def acquire_exec_lock(timeout=None):
    """拿执行锁：同一时刻只允许一个 proxyctl 在跑。

    proxyctl 内部不是并发安全的（nodes.json 读改写、runtime/config.json 重建），
    两个特权操作并行会互相覆盖。拿不到锁最多等 timeout 秒然后回 busy ——
    比无声排队到 GUI 自己超时更好诊断。返回 fd（调用方负责 close），失败返回 None。"""
    timeout = LOCK_TIMEOUT if timeout is None else float(timeout)
    try:
        LOCK_PATH.parent.mkdir(parents=True, exist_ok=True)
    except OSError:
        pass
    try:
        fd = os.open(str(LOCK_PATH), os.O_RDWR | os.O_CREAT, 0o600)
    except OSError:
        return None
    deadline = time.monotonic() + max(0.0, timeout)
    while True:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return fd
        except OSError:
            if time.monotonic() >= deadline:
                os.close(fd)
                return None
            time.sleep(0.05)


# --------------------------------------------------------------------------- 执行 proxyctl


class SpawnError(RuntimeError):
    """proxyctl 进程起不来（解释器被删、路径不对、权限不对）。"""


def _trusted_bin(p):
    """root 将要执行的文件必须 root 拥有且不可被组/其他人写。

    这一条是给"安装目录被换成用户可写路径"兜底的：即便有人把文件放到
    /Library/Application Support 里，只要属主不是 root 就不执行。"""
    try:
        st = os.stat(p)
    except OSError:
        return False
    return st.st_uid == 0 and not (st.st_mode & 0o022) and os.access(p, os.X_OK)


def _python_bin():
    """用哪个解释器跑 proxyctl：安装时记在 state 里的那个（已校验属主）。

    Homebrew 的 python3 在 /opt/homebrew 下、属主是普通用户 —— 用它跑 root
    进程等于把"改解释器"变成提权。所以安装时只接受 root 拥有的解释器
    （/usr/bin/python3），这里再校验一次，state 被改也无效。"""
    p = load_state().get("python")
    if p and _trusted_bin(p):
        return p
    if _trusted_bin("/usr/bin/python3"):
        return "/usr/bin/python3"
    return sys.executable or "/usr/bin/python3"


def _child_env(peer_uid, peer_gid):
    """子进程环境。

    SUDO_UID/SUDO_GID 是这里最关键的两行：proxyctl 的 invoking_user() 靠它们决定
    root 写出来的 runtime/config.json、api_secret 该归谁。助手本身以 root 跑、没有
    这两个变量，不注入的话这些文件会变成 root:0600 —— 普通用户 GUI 读不到 secret，
    Clash API 一律 401，用户看到的就是"助手装好了但还是连不上"。

    PROXYCTL_HOME 让 proxyctl 的数据根目录指向仓库，而脚本本身从只读的代码副本跑。

    HOME 指到 /var/root：不让 root 进程去碰用户 home 里的配置。
    PATH 固定：root 的 PATH 在不同启动方式下差别很大，显式给出常用目录更可预测。"""
    return {
        "PATH": "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin",
        "HOME": "/var/root",
        "PROXYCTL_HOME": str(data_root()),
        "SUDO_UID": str(int(peer_uid)),
        "SUDO_GID": str(int(peer_gid)),
        # proxyctl 输出中文；root 的 locale 往往是 C，强制 UTF-8 免得 out 变乱码
        "LANG": "en_US.UTF-8",
        "LC_ALL": "en_US.UTF-8",
        "PYTHONIOENCODING": "utf-8",
        "PYTHONUNBUFFERED": "1",
    }


def _kill_group(p, grace=3.0):
    """超时先 SIGTERM 再 SIGKILL，并且杀整个进程组。

    proxyctl up 会再拉 sing-box（root 内核），只杀 proxyctl 会留下一个占着端口和
    TUN 的内核，下一次 up 直接失败、DNS 还指着已经不存在的接口。"""
    try:
        pgid = os.getpgid(p.pid)
    except OSError:
        pgid = None
    if pgid is None:
        try:
            p.kill()
        except OSError:
            pass
        return
    for sig in (signal.SIGTERM, signal.SIGKILL):
        try:
            os.killpg(pgid, sig)
        except OSError:
            pass
        deadline = time.monotonic() + grace
        while time.monotonic() < deadline:
            if p.poll() is not None:
                return
            time.sleep(0.05)


def _drain(p, timeout=5.0):
    """超时杀掉之后把管道读干净，别把僵尸和没读完的输出留在后台。"""
    try:
        return p.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        for f in (p.stdout, p.stderr):
            try:
                if f:
                    f.close()
            except OSError:
                pass
        try:
            p.wait(timeout=1)
        except subprocess.TimeoutExpired:
            pass
        return "", ""


def run_command(argv, peer_uid, peer_gid, timeout=None):
    """以对端的身份语义跑 proxyctl，返回 (rc|None, out, err, ms)。

    rc=None 表示超时被杀。argv 必须是白名单里查出来的元组，绝不接受外部拼接。"""
    timeout = EXEC_TIMEOUT if timeout is None else float(timeout)
    script = CODE_DIR / "proxyctl"
    if not _trusted_bin(script):
        # 代码副本被换过/权限不对：拒绝执行，而不是"照跑但心里没底"。
        raise SpawnError(f"proxyctl 代码副本不可信：{script}（属主须为 root，且不可组/他人写）")
    full = [_python_bin(), str(script)] + list(argv)
    env = _child_env(peer_uid, peer_gid)
    # 受信任的内核二进制：与 proxyctl:core_path() 的约定一致，只在 root 身份下
    # 指向 root:wheel、0755、非符号链接的副本；校验不过就不设，让 proxyctl 自己回退。
    trusted_core = CODE_INSTALL_DIR / "bin" / "sing-box"
    try:
        if (trusted_core.is_file() and not trusted_core.is_symlink()
                and _trusted_bin(trusted_core)):
            env["PROXYCTL_TRUSTED_CORE"] = str(trusted_core)
    except OSError:
        pass
    t0 = time.monotonic()
    try:
        p = subprocess.Popen(full, cwd=str(data_root()), env=env,
                             stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                             stderr=subprocess.PIPE, text=True, encoding="utf-8",
                             errors="replace", start_new_session=True)
    except OSError as e:
        raise SpawnError(f"无法启动 proxyctl：{e}") from e
    try:
        o, e = p.communicate(timeout=timeout)
        rc = p.returncode
    except subprocess.TimeoutExpired:
        _kill_group(p)
        o, e = _drain(p)
        rc = None
    ms = int((time.monotonic() - t0) * 1000)
    return rc, (o or ""), (e or ""), ms


def handback(peer_uid, peer_gid):
    """把 root 写出来的文件交还给发起者（兜底），返回实际交接的条目数。

    proxyctl 自己会按 SUDO_UID 交接（secure_write → handback），但有些路径是裸
    write_text / 由 root 内核创建的（runtime/overrides.json、sing-box.pid、日志…），
    属主仍可能是 root。GUI 以普通用户跑，读不到 0600 的 root 文件 = Clash API 401、
    日志页空白。这里只动 runtime/ 顶层与 nodes.json，且只动属主是 root 的条目。

    安全要点（曾是本地提权漏洞）：以前用 `(ROOT/"runtime").iterdir()` + lstat，
    lstat 只对路径**最后一个**分量不跟随符号链接，而 runtime 是父级分量。用户把
    runtime 换成指向 /etc 的符号链接后，一次普通请求就会把 /etc/passwd、/etc/sudoers
    这些 root 文件 chown 给发起者。现在用 O_NOFOLLOW 打开运行目录，后续 stat/chown
    全部通过 dir_fd 锚定在这个已打开的目录上，符号链接进不来；只处理普通文件，
    且要求硬链接数为 1（防"预先硬链接到别的 root 文件"）。
    """
    if int(peer_uid) == 0:
        return 0
    uid, gid = int(peer_uid), int(peer_gid)
    n = 0

    def take(name, st, **kw):
        nonlocal n
        if not stat.S_ISREG(st.st_mode):
            return
        if st.st_uid != 0 or st.st_nlink != 1:
            return
        try:
            os.chown(name, uid, gid, **kw)
            n += 1
        except OSError:
            pass

    runtime = data_root() / "runtime"
    dfd = None
    try:
        flags = os.O_RDONLY | getattr(os, "O_DIRECTORY", 0) | getattr(os, "O_NOFOLLOW", 0)
        dfd = os.open(str(runtime), flags)
    except OSError:
        dfd = None
    if dfd is not None:
        try:
            with os.scandir(dfd) as it:
                for entry in it:
                    try:
                        st = os.stat(entry.name, dir_fd=dfd, follow_symlinks=False)
                    except OSError:
                        continue
                    take(entry.name, st, dir_fd=dfd, follow_symlinks=False)
        except OSError:
            pass
        finally:
            os.close(dfd)

    nodes = data_root() / "nodes.json"
    try:
        st = os.lstat(nodes)
    except OSError:
        return n
    take(nodes, st, follow_symlinks=False)
    return n


# --------------------------------------------------------------------------- 请求处理


def _fail(code, text):
    """失败响应：error 给人看，code 给程序判断。"""
    return {"ok": False, "error": text, "code": code}


def _fail_text(code):
    return {
        E_FORBIDDEN: "当前用户不在助手白名单",
        E_INVALID: "请求不合法",
        E_TOO_LARGE: f"请求超过 {MAX_REQUEST // 1024}KB",
        E_TIMEOUT: f"命令执行超时（{int(EXEC_TIMEOUT)}s）已终止",
        E_BUSY: "助手正忙（上一个操作未结束），稍后重试",
        E_EXEC: "无法启动 proxyctl",
        E_INTERNAL: "助手内部错误",
    }.get(code, "助手拒绝执行")


def process_request(raw, peer_uid, peer_gid):
    """处理一条请求，返回响应 dict（同时写审计）。

    不碰 socket，所以可以直接单测：tests/test_helper.py 用它验证白名单与非法参数。
    响应里的 ms 是 proxyctl 的执行耗时；审计里的 ms 是整个请求的处理耗时。"""
    t0 = time.monotonic()
    rec = {"cmd": "?", "args": [], "ok": False, "code": E_INVALID, "error": ""}

    def done(resp):
        rec["code"] = resp.get("code")
        rec["ok"] = bool(resp.get("ok"))
        rec["error"] = resp.get("error") or ""
        ms = int((time.monotonic() - t0) * 1000)
        audit(peer_uid, rec["cmd"], rec["args"], rec["ok"], rec["code"], ms, rec["error"])
        return resp

    # 鉴权先于解析：不在白名单的 uid 连"请求格式对不对"都不该知道。
    if peer_uid not in allowed_uids():
        return done(_fail(E_FORBIDDEN, f"当前用户（uid {peer_uid}）不在助手白名单"))

    try:
        req = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return done(_fail(E_INVALID, "请求不是合法 JSON"))
    if not isinstance(req, dict):
        return done(_fail(E_INVALID, "请求必须是 JSON 对象"))
    if req.get("v") != 1:
        return done(_fail(E_INVALID, f"不支持的协议版本：{req.get('v')!r}"))
    cmd = req.get("cmd")
    args = req.get("args", [])
    if not isinstance(cmd, str) or not cmd:
        return done(_fail(E_INVALID, "缺少 cmd"))
    if not isinstance(args, list) or not all(isinstance(a, str) for a in args):
        return done(_fail(E_INVALID, "args 必须是字符串数组"))
    rec["cmd"], rec["args"] = cmd, list(args)

    if cmd == "ping":
        # ping 不执行任何东西、不占执行锁：GUI 用它判断"助手在不在、我有没有权限"。
        # 额外带 version，让非 root 的 status 也能报版本（state 是 0600 读不到）。
        return done({"ok": True, "code": 0, "out": "pong", "err": "", "ms": 0,
                     "version": VERSION})

    table = COMMANDS.get(cmd)
    if table is None:
        return done(_fail(E_INVALID, f"命令不在白名单：{cmd}"))
    argv = table.get(tuple(args))
    if argv is None:
        return done(_fail(E_INVALID, f"{cmd} 不接受这些参数：{args!r}"))

    lock = acquire_exec_lock()
    if lock is None:
        return done(_fail(E_BUSY, _fail_text(E_BUSY)))
    try:
        try:
            rc, o, e, ms = run_command(argv, peer_uid, peer_gid)
        except SpawnError as exc:
            resp = _fail(E_EXEC, str(exc))
        except Exception as exc:      # 守护进程绝不能因为一条请求崩掉
            resp = _fail(E_INTERNAL, f"{type(exc).__name__}: {exc}")
            handback(peer_uid, peer_gid)    # 可能已经以 root 身份动过文件
        else:
            # 超时也要交接：内核可能已经在挂掉前写了 root 属主的 config.json，
            # 不 chown 回去就是 GUI 读不到 api_secret → Clash API 401。
            handback(peer_uid, peer_gid)
            if rc is None:
                resp = _fail(E_TIMEOUT, _fail_text(E_TIMEOUT) + f"：{cmd}")
            else:
                # doctor 的"检出问题"本身是成功执行（rc 非零只表示有毛病可修）；
                # 其余命令（up/down/restart/dns/repair）rc 非零就是真的失败。
                resp = {"ok": (cmd == "doctor" or rc == 0), "code": rc,
                        "out": o, "err": e, "ms": ms}
    finally:
        try:
            os.close(lock)            # close 即释放 flock
        except OSError:
            pass
    return done(resp)


def peer_ids(conn):
    """对端 (uid, gid)。拿不到就返回 None —— 绝不"拿不到就当 root"。

    优先 getpeereid()（BSD/macOS 的官方接口），但它不是所有 CPython 构建都编译了
    （本机 homebrew 3.14 就没有），所以退到 getsockopt：
      macOS: SOL_LOCAL(0) / LOCAL_PEERCRED(0x001) → struct xucred，76 字节
      Linux: SOL_SOCKET / SO_PEERCRED(17)        → struct ucred，12 字节
    这条链路必须有兜底：否则助手会"装好了但所有人都 forbidden"，而且没有任何报错。"""
    try:
        return conn.getpeereid()
    except (AttributeError, OSError):
        pass
    # macOS/BSD: xucred = {u_int cr_version; uid_t cr_uid; short cr_ngroups;
    #                      gid_t cr_groups[16]}（含 2 字节对齐填充）
    try:
        raw = conn.getsockopt(0, 0x001, 76)
        fields = struct.unpack("=IIh2x16i", raw)
        if len(fields) >= 4:
            return int(fields[1]), int(fields[3])   # cr_uid, cr_groups[0]=有效 gid
    except (OSError, AttributeError, struct.error):
        pass
    # Linux: ucred = {pid_t pid; uid_t uid; gid_t gid}
    try:
        raw = conn.getsockopt(socket.SOL_SOCKET, getattr(socket, "SO_PEERCRED", 17), 12)
        _pid, uid, gid = struct.unpack("=3i", raw)
        return int(uid), int(gid)
    except (OSError, AttributeError, struct.error):
        return None


def _read_line(conn, limit):
    """读一行 NDJSON，返回 (bytes, None) 或 (None, 原因)。

    上限先于换行判断：恶意客户端发 1GB 无换行数据不能把内存吃光。"""
    buf = b""
    while True:
        try:
            chunk = conn.recv(4096)
        except socket.timeout:
            return None, "timeout"
        except OSError:
            return None, "io"
        if not chunk:
            return None, "eof"
        buf += chunk
        if b"\n" in buf:
            line = buf.split(b"\n", 1)[0]
            if len(line) > limit:
                return None, "too_large"
            return line, None
        if len(buf) > limit:
            return None, "too_large"


def _send_json(conn, payload):
    data = (json.dumps(payload, ensure_ascii=False) + "\n").encode("utf-8")
    try:
        conn.sendall(data)
    except OSError:
        pass


def probe(timeout=None):
    """连一下 socket 发 ping，返回 (running, resp|None, why)。

    running=True 表示助手活着并回了合法响应（即使当前 uid 被 forbidden）——
    "在跑但没授权"和"没在跑"对用户是完全不同的提示。"""
    timeout = PING_TIMEOUT if timeout is None else float(timeout)
    if not SOCKET_PATH.exists():
        return False, None, "socket 不存在"
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        s.settimeout(timeout)
        s.connect(str(SOCKET_PATH))
        s.sendall(b'{"v":1,"cmd":"ping","args":[]}\n')
        buf = b""
        while b"\n" not in buf:
            chunk = s.recv(4096)
            if not chunk:
                break
            buf += chunk
        if not buf.strip():
            return False, None, "助手没有响应"
        resp = json.loads(buf.split(b"\n", 1)[0].decode("utf-8"))
        if not isinstance(resp, dict):
            return False, None, "响应格式不对"
        if resp.get("ok"):
            return True, resp, ""
        if resp.get("code") == E_FORBIDDEN:
            return True, resp, "forbidden"
        return False, resp, str(resp.get("error") or "unknown")
    except (OSError, ValueError) as e:
        return False, None, str(e)
    finally:
        try:
            s.close()
        except OSError:
            pass


# --------------------------------------------------------------------------- socket 服务


class HelperServer:
    """socket 服务：监听 → 每连接一线程 → 鉴权/解析/串行执行。

    为什么每连接一个线程：坏客户端（连上不发、慢慢发）不能把助手堵死，否则任何一个
    staff 用户都能用"连上不发"让 GUI 的特权按钮全部超时。真正的执行仍然被 flock
    串行化，线程只负责 IO。"""

    def __init__(self):
        self._sock = None
        self._stop = threading.Event()
        self._threads = []
        self._gate = threading.Semaphore(MAX_CONN)

    def bind(self):
        SOCKET_PATH.parent.mkdir(parents=True, exist_ok=True)
        if SOCKET_PATH.exists():
            # 上次异常退出会留下 socket 文件：先看有没有活着的助手。活着就拒绝启动
            # （两个进程抢一个 socket 会出现"随机 forbidden"），死的就删掉重来
            # （launchd KeepAlive 重启时就是后一种）。
            if probe(timeout=1.0)[0]:
                raise RuntimeError(f"另一个助手实例已在运行：{SOCKET_PATH}")
            try:
                SOCKET_PATH.unlink()
            except OSError:
                pass
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            s.bind(str(SOCKET_PATH))
        except OSError:
            s.close()
            raise
        os.chmod(SOCKET_PATH, SOCKET_MODE)
        try:
            # 组必须是 staff：GUI 用户在 staff 组里，0660 root:staff 才连得上；
            # 真正的身份判定是 getpeereid + uid 白名单，文件权限只是第一道门。
            os.chown(SOCKET_PATH, 0, grp.getgrnam("staff").gr_gid)
        except (KeyError, OSError):
            pass
        s.listen(16)
        s.settimeout(1.0)   # 让 accept 周期性看 stop 标志，而不是干等连接
        self._sock = s
        return s

    def serve_forever(self):
        if self._sock is None:
            self.bind()
        while not self._stop.is_set():
            try:
                conn, _ = self._sock.accept()
            except socket.timeout:
                continue
            except OSError:
                if self._stop.is_set():
                    break
                time.sleep(0.1)
                continue
            # 身份鉴定必须在占用并发槽位之前：以前先把 gate 拿满再鉴权，
            # 任何 staff 用户开 8 条空连接（不发数据，只等 READ_TIMEOUT）就能让
            # GUI 一直收到 busy —— 不需要白名单，也不需要知道协议。
            try:
                conn.settimeout(READ_TIMEOUT)
                peer = peer_ids(conn)
                if peer is None:
                    _send_json(conn, _fail(E_FORBIDDEN, "无法确认连接方身份"))
                    audit(-1, "?", [], False, E_FORBIDDEN, 0, "no_peer_cred")
                    conn.close()
                    continue
                if int(peer[0]) not in allowed_uids():
                    _send_json(conn, _fail(E_FORBIDDEN,
                                           f"当前用户（uid {peer[0]}）不在助手白名单"))
                    audit(int(peer[0]), "?", [], False, E_FORBIDDEN, 0, "uid_not_allowed")
                    conn.close()
                    continue
                if not self._gate.acquire(blocking=False):
                    _send_json(conn, _fail(E_BUSY, "助手正忙（并发连接过多）"))
                    conn.close()
                    continue
            except OSError:
                try:
                    conn.close()
                except OSError:
                    pass
                continue
            t = threading.Thread(target=self._handle, args=(conn, peer), daemon=True)
            self._threads = [x for x in self._threads if x.is_alive()] + [t]
            t.start()

    def _handle(self, conn, peer):
        try:
            peer_uid, peer_gid = peer
            raw, why = _read_line(conn, MAX_REQUEST)
            if raw is None:
                if why == "too_large":
                    _send_json(conn, _fail(E_TOO_LARGE, _fail_text(E_TOO_LARGE)))
                    audit(peer_uid, "?", [], False, E_TOO_LARGE, 0, "too_large")
                elif why == "timeout":
                    _send_json(conn, _fail(E_TIMEOUT, f"读取请求超时（{int(READ_TIMEOUT)}s）"))
                    audit(peer_uid, "?", [], False, E_TIMEOUT, 0, "read_timeout")
                return
            _send_json(conn, process_request(raw, peer_uid, peer_gid))
        finally:
            try:
                conn.close()
            except OSError:
                pass
            self._gate.release()

    def close(self):
        self._stop.set()
        s, self._sock = self._sock, None
        if s is not None:
            try:
                s.close()
            except OSError:
                pass
        try:
            SOCKET_PATH.unlink()
        except OSError:
            pass


# --------------------------------------------------------------------------- 安装 / 卸载


def _console_uid():
    """图形登录用户的 uid（/dev/console 的属主）。

    osascript 的 "do shell script ... with administrator privileges" 是直接以 root
    执行命令、不设 SUDO_UID；这时唯一可靠的"发起者"就是控制台会话的属主。"""
    try:
        st = os.stat("/dev/console")
    except OSError:
        return None
    return st.st_uid or None


def installer_uid(explicit=None):
    """要写进白名单的 uid：显式 --uid > SUDO_UID > /dev/console 属主 > 只有 root。

    为什么 SUDO_UID 要排除 0：root 再跑一次 sudo 时 SUDO_UID 会是 0，直接采信等于
    白名单里只有 root，GUI（普通用户）永远 forbidden。"""
    if explicit is not None:
        return int(explicit)
    v = os.environ.get("SUDO_UID", "")
    if v.isdigit() and int(v) != 0:
        return int(v)
    u = _console_uid()
    if u:
        return int(u)
    return 0


def _pick_python():
    """挑一个能跑 proxyctl 的 python3 —— 只接受 root 拥有的解释器。

    Homebrew 的 python3 在 /opt/homebrew 下、属主是普通用户：让 root 用它执行
    proxyctl，等于把"替换解释器"变成提权，与"代码副本必须 root 拥有"是同一件事。
    优先系统 python3（SIP 保护、root:wheel），路径不存在再退到别的候选。"""
    cand = ["/usr/bin/python3",
            "/usr/local/bin/python3", "/opt/homebrew/bin/python3",
            sys.executable]
    for p in cand:
        if p and os.path.isfile(p) and os.access(p, os.X_OK) and _trusted_bin(p):
            return p
    return sys.executable or "/usr/bin/python3"


def _xml_escape(s):
    return (str(s).replace("&", "&amp;").replace("<", "&lt;")
            .replace(">", "&gt;").replace('"', "&quot;"))


def render_plist(python, root=None, helperd=None):
    """渲染 LaunchDaemon 模板。

    __PYTHON__/__HELPERD__/__ROOT__ 三个占位符必须全部替换：漏一个 launchd 会把
    字面量当路径，任务起不来却没有任何提示。替换值要 XML 转义 —— 路径里带 & 或 <
    时，直接字符串替换会渲染出非法 plist，安装卡在"渲染出的 plist 不合法"。
    渲染完用 plistlib 自检一次语法，免得把坏 plist 装进 /Library 才发现。"""
    try:
        tpl = TEMPLATE.read_text(encoding="utf-8")
    except OSError as e:
        raise RuntimeError(f"找不到 plist 模板：{TEMPLATE}（安装包不完整？）") from e
    text = (tpl.replace("__PYTHON__", _xml_escape(python))
               .replace("__HELPERD__", _xml_escape(helperd or HELPERD))
               .replace("__ROOT__", _xml_escape(root or CODE_DIR)))
    for ph in ("__PYTHON__", "__HELPERD__", "__ROOT__"):
        if ph in text:
            raise RuntimeError(f"模板里还有没替换的占位符：{ph}")
    try:
        plistlib.loads(text.encode("utf-8"))
    except Exception as e:          # plistlib 抛的异常类型不固定，统一转成可读错误
        raise RuntimeError(f"渲染出的 plist 不合法：{e}") from e
    return text


def write_plist(text):
    """0644 root:wheel 写 /Library/LaunchDaemons。

    必须是 0644：launchd 拒绝加载"组或其他用户可写"的 plist；root:wheel 是
    LaunchDaemons 的标准属主（wheel 的 gid 就是 0）。"""
    PLIST_PATH.parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(str(PLIST_PATH), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o644)
    try:
        os.write(fd, text.encode("utf-8"))
    finally:
        os.close(fd)
    try:
        os.chmod(PLIST_PATH, 0o644)
        os.chown(PLIST_PATH, 0, 0)
    except OSError:
        pass
    return PLIST_PATH


def _install_code():
    """把 root 要执行的代码复制到 CODE_INSTALL_DIR（root:wheel，不可被他人写）。

    先复制到同目录的临时目录、改好属主权限，再整体换上去：避免出现"目录里一半
    是新代码、一半是旧代码"的窗口。返回最终代码目录。"""
    parent = CODE_INSTALL_DIR.parent
    parent.mkdir(parents=True, exist_ok=True)
    try:
        os.chown(parent, 0, 0)
        os.chmod(parent, 0o755)
    except OSError:
        pass
    tmp = CODE_INSTALL_DIR.with_name(f"{CODE_INSTALL_DIR.name}.tmp-{os.getpid()}")
    if tmp.exists():
        shutil.rmtree(tmp)
    tmp.mkdir(mode=0o700)
    try:
        for name in CODE_FILES:
            src = CODE_DIR / name
            if not src.is_file():
                raise RuntimeError(f"缺少文件：{src}")
            dst = tmp / name
            shutil.copy2(src, dst)
            os.chown(dst, 0, 0)
            os.chmod(dst, 0o755 if name == "proxyctl" else 0o644)
        tpl_dir = tmp / CODE_TEMPLATE_DIR
        tpl_dir.mkdir()
        for tpl in (CODE_DIR / CODE_TEMPLATE_DIR).glob("com.zc.proxyctl.*.plist"):
            dst = tpl_dir / tpl.name
            shutil.copy2(tpl, dst)
            os.chown(dst, 0, 0)
            os.chmod(dst, 0o644)
        # 内核二进制也放进受信任目录：root 启动/重启时用这份 root:wheel 0755 的
        # 副本（proxyctl 通过 PROXYCTL_TRUSTED_CORE 拿到），不再执行用户目录里
        # 可被替换的 bin/sing-box。没有这个文件就跳过（用户可能用系统 sing-box）。
        core_src = CODE_DIR / "bin" / "sing-box"
        if core_src.is_file():
            core_dst = tmp / "bin" / "sing-box"
            core_dst.parent.mkdir(mode=0o755)
            shutil.copy2(core_src, core_dst)
            os.chown(core_dst, 0, 0)
            os.chmod(core_dst, 0o755)
        for dirpath, _dirnames, filenames in os.walk(tmp):
            os.chown(dirpath, 0, 0)
            os.chmod(dirpath, 0o755)
            for f in filenames:
                # sing-box 必须保持可执行；其余按"只有主程序可执行"收敛权限。
                os.chmod(os.path.join(dirpath, f),
                         0o755 if f in ("proxyctl", "sing-box") else 0o644)
    except (OSError, RuntimeError):
        shutil.rmtree(tmp, ignore_errors=True)
        raise
    old = CODE_INSTALL_DIR.with_name(f"{CODE_INSTALL_DIR.name}.old-{os.getpid()}")
    had_old = CODE_INSTALL_DIR.exists()
    if had_old:
        try:
            os.replace(CODE_INSTALL_DIR, old)
        except OSError:
            shutil.rmtree(CODE_INSTALL_DIR, ignore_errors=True)
            had_old = False
    os.replace(tmp, CODE_INSTALL_DIR)
    # 旧副本先留着：调用方做完冒烟测试再删。否则冒烟失败时已经没有代码可回退，
    # 而 plist 指向的路径上是这份没验证通过的新代码 —— 下次开机助手就起不来。
    return CODE_INSTALL_DIR, (old if had_old else None)


def _smoke_test(py, code, data):
    """确认"用这个解释器跑这份代码"真的能起来。装完才发现不行 = 用户失去代理。"""
    env = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "HOME": "/var/root",
           "PROXYCTL_HOME": str(data), "LANG": "en_US.UTF-8",
           "PYTHONIOENCODING": "utf-8"}
    try:
        p = subprocess.run([py, str(code / "proxyctl"), "--version"],
                           capture_output=True, text=True, timeout=30, env=env,
                           errors="replace")
    except (OSError, subprocess.TimeoutExpired) as e:
        return False, f"{type(e).__name__}: {e}"
    if p.returncode != 0:
        return False, ((p.stdout or "") + (p.stderr or "")).strip()[:400]
    return True, (p.stdout or "").strip()


def _rollback_install(prev_plist, prev_state):
    """bootstrap 失败时恢复上一份 plist/state，别把"本来能用"的助手换成"起不来"。"""
    try:
        if prev_plist is None:
            try:
                PLIST_PATH.unlink()
            except OSError:
                pass
        else:
            write_plist(prev_plist.decode("utf-8"))
        if prev_state:
            save_state(prev_state)
        else:
            try:
                STATE_PATH.unlink()
            except OSError:
                pass
        _launchctl(["bootout", f"system/{LABEL}"])
        if prev_plist is not None:
            _launchctl(["bootstrap", "system", str(PLIST_PATH)])
        _warn("已回滚到安装前的 plist / state")
    except OSError as e:
        _err(f"回滚失败：{e}（先别重启机器，手动检查 {PLIST_PATH}）")


def _install_now(uid, python=None):
    """安装流程（调用方已确认 root）。拆出来是为了能在测试里用临时路径跑通整条链路。"""
    py = python or _pick_python()
    if not _trusted_bin(py):
        _err(f"解释器不可信：{py}（必须是 root 拥有、且组/他人不可写）")
        _hint("macOS 请用系统解释器：/usr/bin/python3")
        return 1
    data = data_root()
    try:
        code, code_old = _install_code()
    except (OSError, RuntimeError) as e:
        _err(f"复制代码失败：{e}")
        return 1
    _ok(f"代码副本：{code}（root:wheel，仅 root 可写）")
    ok, why = _smoke_test(py, code, data)
    if not ok:
        # 新代码跑不起来：把旧副本换回去，别留下一个"装好但起不来"的助手。
        shutil.rmtree(code, ignore_errors=True)
        if code_old is not None:
            try:
                os.replace(code_old, code)
            except OSError:
                pass
        _err(f"用 {py} 跑代码副本失败：{why}")
        _hint("换解释器重试：sudo proxyctl helper install --python /usr/bin/python3")
        return 1
    if code_old is not None:
        shutil.rmtree(code_old, ignore_errors=True)
    old = load_state()
    prev_plist = None
    try:
        prev_plist = PLIST_PATH.read_bytes()
    except OSError:
        pass
    try:
        text = render_plist(py, root=code, helperd=code / "helperd.py")
    except RuntimeError as e:
        _err(str(e))
        return 1
    try:
        write_plist(text)
    except OSError as e:
        _err(f"写 LaunchDaemon 失败：{e}")
        _hint(f"检查 {PLIST_PATH.parent} 是否可写（需要 root）")
        return 1
    _ok(f"已写入 LaunchDaemon：{PLIST_PATH}")
    # state 先写：launchd 一 bootstrap 就可能有请求进来，白名单必须已经就位。
    state = {
        "version": VERSION,
        "root": str(data),
        "code": str(code),
        "python": py,
        "allowed_uids": merge_uids(old, uid),
        "installed_at": _now_iso(),
    }
    save_state(state)
    _ok("已授权 uid：" + ", ".join(str(u) for u in state["allowed_uids"]))
    _launchctl(["bootout", f"system/{LABEL}"])      # 未加载时 bootout 报错，忽略
    rc, o = _launchctl(["bootstrap", "system", str(PLIST_PATH)])
    if rc != 0:
        _err(f"launchctl bootstrap 失败（{rc}）：{o}")
        _hint(f"手动排查：launchctl print system/{LABEL}")
        _rollback_install(prev_plist, old)
        return 1
    rc, o = _launchctl(["enable", f"system/{LABEL}"])
    if rc != 0:
        _warn(f"launchctl enable 失败（{rc}）：{o}（RunAtLoad 仍会拉起，可忽略）")
    # 等 socket 起来：GUI 装完会立刻 ping，这里必须确认真的可用再报成功。
    deadline = time.monotonic() + INSTALL_WAIT
    why = "未探测"
    while time.monotonic() < deadline:
        running, resp, why = probe(timeout=1.0)
        if running and isinstance(resp, dict) and resp.get("ok"):
            _ok(f"特权助手已就绪：{SOCKET_PATH}")
            _info(f"审计日志：{AUDIT_LOG}")
            return 0
        time.sleep(0.2)
    _err(f"助手已安装但 {int(INSTALL_WAIT)}s 内没有就绪（{why}）")
    _hint(f"看日志：tail -50 {AUDIT_LOG}")
    _hint(f"或：launchctl print system/{LABEL}")
    _rollback_install(prev_plist, old)
    return 1


def install(uid=None, python=None):
    """安装/升级特权助手。需要 root（写 LaunchDaemons + launchctl system 域）。"""
    if not _is_root():
        return _need_root("install")
    if sys.platform != "darwin":
        _err("特权助手只支持 macOS（launchd LaunchDaemon）")
        return 1
    who = installer_uid(uid)
    if who == 0:
        _hint("没能确认发起安装的用户（SUDO_UID 与 /dev/console 都不可用）")
        _hint("白名单里只有 root，普通用户 GUI 仍会被拒绝；用 --uid N 显式指定")
    return _install_now(who, python=python)


def _uninstall_now():
    """卸载流程（调用方已确认 root）。保留审计日志：它是"谁在什么时候提权做了什么"
    的唯一记录，卸载助手时最需要留着。"""
    rc, o = _launchctl(["bootout", f"system/{LABEL}"])
    # 以前的 bug：bootout 的返回码直接丢掉，然后照样删 plist / socket / state。
    # bootout 失败时守护进程还在跑，但白名单与状态已经没了 —— 唯一能连的只剩 root，
    # 用户只能手动 launchctl bootout。现在先确认它真的停了，否则什么都不删。
    alive, _resp, why = probe(timeout=1.0)
    if rc != 0 and alive:
        _err(f"launchctl bootout 失败（{rc}）：{o}")
        _hint(f"助手仍在运行（{why}），未删除任何文件")
        _hint(f"手动停止：sudo launchctl bootout system/{LABEL}")
        return 1
    removed = []
    failed = 0
    for p in (PLIST_PATH, SOCKET_PATH):
        try:
            p.unlink()
            removed.append(str(p))
        except FileNotFoundError:
            pass
        except OSError as e:
            _err(f"删除 {p} 失败：{e}")
            failed += 1
    try:
        STATE_PATH.unlink()
        removed.append(str(STATE_PATH))
    except FileNotFoundError:
        pass
    except OSError as e:
        _err(f"删除 {STATE_PATH} 失败：{e}")
        failed += 1
    try:
        STATE_PATH.parent.rmdir()       # 只在目录为空时成功
    except OSError:
        pass
    # 代码副本是 root 执行的唯一入口，卸载必须一起删；否则下次安装前它仍然在
    # /Library 里，且没有任何东西会用到它。
    try:
        shutil.rmtree(CODE_INSTALL_DIR, ignore_errors=False)
        removed.append(str(CODE_INSTALL_DIR))
    except FileNotFoundError:
        pass
    except OSError as e:
        _err(f"删除代码副本失败：{e}")
        failed += 1
    if removed:
        _ok("已卸载特权助手：" + "、".join(removed))
    else:
        _info("没有安装痕迹，无需卸载")
    _info(f"审计日志保留：{AUDIT_LOG}")
    return 1 if failed else 0


def uninstall():
    if not _is_root():
        return _need_root("uninstall")
    return _uninstall_now()


# --------------------------------------------------------------------------- 状态 / 服务入口


def status(as_json=False):
    """查看助手状态：不需要 root，也绝不改任何东西。

    非 root 读不到 0600 的 state（/var/db/proxyctl 0700），所以 version 走 ping
    响应里的 version 字段兜底 —— 否则 GUI 永远显示 version: null。"""
    state = load_state()
    installed = PLIST_PATH.exists()
    running, resp, why = probe()
    version = state.get("version")
    if not version and running and isinstance(resp, dict):
        version = resp.get("version")
    error = None
    if not installed:
        error = "特权助手未安装（sudo proxyctl helper install）"
    elif not running:
        error = f"已安装但不可用：{why}"
    elif why == "forbidden":
        error = "当前用户不在助手白名单，重新安装助手可授权"
    data = {"ok": True, "installed": bool(installed), "running": bool(running),
            "version": version, "socket": str(SOCKET_PATH), "error": error}
    if as_json:
        # 只输出 JSON 单行：Rust 侧直接当 stdout 解析，不能混任何提示文本。
        _out(json.dumps(data, ensure_ascii=False))
        return 0
    if installed and running and not error:
        _ok(f"特权助手已安装并运行（{version or '?'}）")
        _info(f"socket：{SOCKET_PATH}（0660 root:staff，uid 白名单）")
        _info(f"审计日志：{AUDIT_LOG}")
    elif installed and running:
        _warn("特权助手在运行，但当前用户没有被授权")
        _info(error)
        _info("重新授权：sudo proxyctl helper install")
    elif installed:
        _warn("特权助手已安装，但没有在运行")
        _info(error)
        _info(f"重启任务：sudo launchctl kickstart -k system/{LABEL}")
    else:
        _warn("特权助手未安装（TUN/DNS 等特权操作需要它）")
        _info("安装：sudo proxyctl helper install")
    return 0


def serve(root_only=True):
    """前台跑 socket 服务（launchd 的 ProgramArguments 就是 serve --root）。

    必须以 root：助手要能拉起 TUN 内核、改系统 DNS。--root 是显式声明，防止有人
    把它当普通用户进程启动后"看起来装了但什么都做不了"。

    正常运行时一行都不打印：plist 把 stdout/stderr 都指向审计日志，往那里写普通
    文本会污染 JSONL。只有致命错误才写 stderr，方便事后排查。"""
    if root_only and not _is_root():
        _err("serve 必须以 root 运行（launchd LaunchDaemon 会这么做）")
        return 1
    srv = HelperServer()
    try:
        srv.bind()
    except RuntimeError as e:
        _err(str(e))
        return 1
    except OSError as e:
        _err(f"无法监听 {SOCKET_PATH}：{e}")
        return 1

    def _shutdown(signum, frame):
        srv.close()
        raise SystemExit(0)

    for sig in (signal.SIGTERM, signal.SIGINT):
        try:
            signal.signal(sig, _shutdown)
        except (ValueError, OSError):
            pass
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        srv.close()
    return 0


# --------------------------------------------------------------------------- CLI


def build_parser():
    p = argparse.ArgumentParser(prog="proxyctl helper",
                                description="proxyctl 特权助手（root LaunchDaemon）")
    p.add_argument("-V", "--version", action="version", version=f"helperd {VERSION}")
    sub = p.add_subparsers(dest="action")

    si = sub.add_parser("install", help="安装/升级特权助手（需要 root）")
    si.add_argument("--uid", type=int, help="要授权的用户 uid（默认自动探测）")
    si.add_argument("--python", help="用哪个 python 解释器跑 proxyctl（默认当前解释器）")

    sub.add_parser("uninstall", help="卸载特权助手（需要 root）")

    ss = sub.add_parser("status", help="查看安装与运行状态（不需要 root）")
    ss.add_argument("--json", action="store_true", help="输出 JSON")

    sv = sub.add_parser("serve", help="（launchd 内部）前台运行 socket 服务")
    sv.add_argument("--root", action="store_true", help="要求以 root 运行")
    return p


def main(argv=None):
    argv = list(sys.argv[1:] if argv is None else argv)
    args = build_parser().parse_args(argv)
    action = args.action or "status"
    if action == "install":
        return install(uid=args.uid, python=args.python)
    if action == "uninstall":
        return uninstall()
    if action == "status":
        return status(as_json=args.json)
    if action == "serve":
        return serve(root_only=args.root)
    _err(f"未知动作：{action}")
    return 2


if __name__ == "__main__":
    sys.exit(main())
