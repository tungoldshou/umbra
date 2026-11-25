#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""特权助手 helperd 的回归测试。

不碰真实系统：socket / state / 审计 / plist 全部落在临时目录，proxyctl 换成可控的
假脚本，launchctl 打桩。所以普通用户直接跑就行，不需要 root，也不会装任何东西。

跑法：
  python3 tests/test_helper.py
"""
import atexit
import fcntl
import importlib.util
import io
import json
import contextlib
import os
import pathlib
import plistlib
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
from importlib.machinery import SourceFileLoader

ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.dont_write_bytecode = True
os.environ["PYTHONDONTWRITEBYTECODE"] = "1"

loader = SourceFileLoader("hd", str(ROOT / "helperd.py"))
spec = importlib.util.spec_from_loader("hd", loader)
hd = importlib.util.module_from_spec(spec)
sys.modules["hd"] = hd
loader.exec_module(hd)

FAILS = []


def check(cond, msg):
    if cond:
        print(f"  ✔ {msg}")
    else:
        print(f"  ✘ {msg}")
        FAILS.append(msg)


check(hd.VERSION == "0.3.6", "helperd VERSION 与 proxyctl 0.3.6 同步")


def capture(fn, *a, **kw):
    """跑一个会打印的函数，返回 (返回值, stdout+stderr)。"""
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(buf):
        rc = fn(*a, **kw)
    return rc, buf.getvalue()


# 假的 proxyctl：把 argv / 环境 / cwd 记到 calls.jsonl，再按 mode.txt 决定表现。
# 用 r''' 是因为脚本里要写 "\n" 字面量（那是它自己的源码，不是这里的转义）。
FAKE_PROXYCTL = r'''#!/usr/bin/env python3
import json
import os
import sys
import time

here = os.path.dirname(os.path.abspath(__file__))


def mode():
    try:
        with open(os.path.join(here, "mode.txt")) as f:
            return f.read().strip()
    except OSError:
        return "ok"


rec = {
    "argv": sys.argv[1:],
    "cwd": os.getcwd(),
    "SUDO_UID": os.environ.get("SUDO_UID"),
    "SUDO_GID": os.environ.get("SUDO_GID"),
    "HOME": os.environ.get("HOME"),
    "PATH": os.environ.get("PATH"),
    "pid": os.getpid(),
}
with open(os.path.join(here, "calls.jsonl"), "a") as f:
    f.write(json.dumps(rec) + "\n")
m = mode()
if m == "slow":
    time.sleep(30)
if m == "work":
    time.sleep(0.6)
if m == "fail":
    sys.stderr.write("boom\n")
    sys.exit(3)
if m == "fail4":
    sys.stderr.write("boom4\n")
    sys.exit(4)
print("fake ok " + " ".join(sys.argv[1:]))
'''

TMP = pathlib.Path(tempfile.mkdtemp(prefix="proxyctl-helper-test."))
atexit.register(shutil.rmtree, TMP, ignore_errors=True)


def sandbox():
    """把 helperd 的所有路径挪进临时目录，并造一个假 proxyctl。"""
    d = pathlib.Path(tempfile.mkdtemp(prefix="s.", dir=str(TMP)))
    root = d / "root"
    root.mkdir()
    (root / "runtime").mkdir()
    (root / "proxyctl").write_text(FAKE_PROXYCTL, encoding="utf-8")
    (root / "nodes.json").write_text("{}\n", encoding="utf-8")
    (root / "mode.txt").write_text("ok", encoding="utf-8")
    hd.ROOT = root
    hd.CODE_DIR = root          # 代码目录与数据目录在测试里是同一个
    hd._trusted_bin = lambda p: True   # 假 proxyctl 是普通文件，测试不看属主
    hd.SOCKET_PATH = d / "helper.sock"
    hd.LOCK_PATH = d / "helper.lock"
    hd.STATE_PATH = d / "db" / "helper.json"
    hd.AUDIT_LOG = d / "audit.log"
    hd.PLIST_PATH = d / "LaunchDaemons" / "com.zc.proxyctl.helper.plist"
    hd.TEMPLATE = ROOT / "launchd" / "com.zc.proxyctl.helper.plist"
    hd.EXEC_TIMEOUT = 10.0
    hd.LOCK_TIMEOUT = 5.0
    hd.READ_TIMEOUT = 2.0
    hd.INSTALL_WAIT = 1.0
    return d


def grant(uid=None):
    """写 state：授权当前用户（默认）。"""
    hd.save_state({"version": hd.VERSION, "root": str(hd.ROOT),
                   "python": sys.executable,
                   "allowed_uids": [os.getuid() if uid is None else uid],
                   "installed_at": "2026-10-29T00:00:00+08:00"})


def set_mode(m):
    (hd.ROOT / "mode.txt").write_text(m, encoding="utf-8")


def calls():
    p = hd.ROOT / "calls.jsonl"
    if not p.exists():
        return []
    return [json.loads(line) for line in p.read_text(encoding="utf-8").splitlines() if line.strip()]


class Server:
    """在后台线程跑 HelperServer（测试里不走 serve()，因为 serve 要求 root）。"""

    def __init__(self):
        self.srv = hd.HelperServer()
        self.thread = None

    def __enter__(self):
        self.srv.bind()
        self.thread = threading.Thread(target=self.srv.serve_forever, daemon=True)
        self.thread.start()
        return self

    def __exit__(self, *exc):
        self.srv.close()
        if self.thread:
            self.thread.join(timeout=3)
        return False


def call(req, timeout=20):
    """发一条请求读回一行响应。req 可以是 dict（自动编码）或已编码的 bytes。"""
    data = req if isinstance(req, bytes) else (json.dumps(req) + "\n").encode()
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(timeout)
    try:
        s.connect(str(hd.SOCKET_PATH))
        try:
            s.sendall(data)
        except BrokenPipeError:
            # 助手判定 too_large 后会立刻关连接，客户端可能还在发 —— 这本身是预期行为
            pass
        buf = b""
        while b"\n" not in buf:
            chunk = s.recv(65536)
            if not chunk:
                break
            buf += chunk
    finally:
        s.close()
    if not buf.strip():
        return None
    return json.loads(buf.split(b"\n", 1)[0].decode())


def run_cli(argv, timeout=60):
    p = subprocess.run([sys.executable, str(ROOT / "proxyctl")] + argv,
                       capture_output=True, text=True, timeout=timeout, errors="replace")
    return p.returncode, (p.stdout or "") + (p.stderr or "")


# =========================================================================== 测试
print("[F1] 协议基础：ping 免锁、成功响应形状")
sandbox()
grant()
with Server():
    r = call({"v": 1, "cmd": "ping", "args": []})
    check(isinstance(r, dict) and r.get("ok") is True, "ping 返回 ok=true")
    check(r.get("code") == 0 and r.get("out") == "pong", "ping code=0 / out=pong")
    check(isinstance(r.get("ms"), int), "成功响应带 ms（int）")
    check({"ok", "code", "out", "err", "ms"}.issubset(set(r)), "成功响应字段 ok/code/out/err/ms 齐全")
    check(r.get("version") == hd.VERSION, "ping 额外带 version（非 root 的 status 靠它报版本）")
    check(calls() == [], "ping 不会执行 proxyctl")

print("\n[F2] uid 白名单：不在白名单一律 forbidden（且鉴权先于解析）")
sandbox()
hd.save_state({"version": hd.VERSION, "allowed_uids": [os.getuid() + 4242]})
with Server():
    if os.geteuid() == 0:
        check(call({"v": 1, "cmd": "ping", "args": []}).get("ok") is True,
              "root 永远在白名单里")
    else:
        r = call({"v": 1, "cmd": "ping", "args": []})
        check(r.get("ok") is False and r.get("code") == "forbidden", "非白名单 uid → forbidden")
        check(isinstance(r.get("error"), str) and r.get("error"), "forbidden 带人类可读 error")
        check(set(r) == {"ok", "error", "code"}, "失败响应只有 ok/error/code")
        r = call(b"garbage\n")
        check(r.get("code") == "forbidden", "非法 JSON 也先判鉴权（不泄漏解析细节）")
# state 不存在：只有 root 能连（失败安全）
sandbox()
with Server():
    r = call({"v": 1, "cmd": "ping", "args": []})
    check(r.get("ok") is (os.geteuid() == 0), "没有 state 时只放行 root")

print("\n[F3] 命令白名单：精确 argv 映射，禁止拼接 shell")
sandbox()
grant()
with Server():
    bad = [
        ({"v": 1, "cmd": "shell", "args": ["rm -rf /"]}, "未知命令"),
        ({"v": 1, "cmd": "up", "args": []}, "up 必须带 --tun"),
        ({"v": 1, "cmd": "up", "args": ["--tun", "--node", "x"]}, "up 多参数"),
        ({"v": 1, "cmd": "dns", "args": ["state"]}, "dns 只接受 on/off"),
        ({"v": 1, "cmd": "doctor", "args": []}, "doctor 必须带 --fix"),
        ({"v": 1, "cmd": "up; rm -rf /", "args": []}, "命令名注入"),
        ({"v": 1, "cmd": "down", "args": ["; ls"]}, "参数注入"),
        ({"v": 1, "cmd": "down", "args": ["--force"]}, "多余参数"),
        ({"v": 1, "cmd": "restart", "args": ["--tun", "--node", "x"]}, "restart 多余参数"),
    ]
    for req, why in bad:
        r = call(req)
        check(r.get("ok") is False and r.get("code") == "invalid", f"{why} → invalid")
    check(calls() == [], "被拒绝的请求一条都没执行")
    r = call({"v": 1, "cmd": "up", "args": ["--tun"]})
    check(r.get("ok") is True and r.get("code") == 0, "up --tun 执行成功")
    call({"v": 1, "cmd": "dns", "args": ["on"]})
    call({"v": 1, "cmd": "doctor", "args": ["--fix"]})
    call({"v": 1, "cmd": "restart", "args": ["--tun"]})
    call({"v": 1, "cmd": "down", "args": []})
    check([c["argv"] for c in calls()] == [["up", "--tun"], ["dns", "on"],
                                          ["doctor", "--fix"],
                                          ["restart", "--tun"], ["down"]],
          "argv 与白名单精确一致（没有 shell 拼接）")

print("\n[F4] 畸形请求一律 invalid")
sandbox()
grant()
with Server():
    for req, why in [
        (b"not json\n", "非 JSON"),
        (b"[1,2,3]\n", "JSON 数组"),
        ({"cmd": "ping", "args": []}, "缺 v"),
        ({"v": 2, "cmd": "ping", "args": []}, "版本不对"),
        ({"v": 1, "args": []}, "缺 cmd"),
        ({"v": 1, "cmd": "ping", "args": "--tun"}, "args 不是数组"),
        ({"v": 1, "cmd": "ping", "args": [1]}, "args 含非字符串"),
        ({"v": 1, "cmd": 123, "args": []}, "cmd 不是字符串"),
    ]:
        r = call(req)
        check(r.get("code") == "invalid", f"{why} → invalid")
    check(calls() == [], "畸形请求不会触发执行")

print("\n[F5] 请求上限 8KB")
sandbox()
grant()
with Server():
    big = b'{"v":1,"cmd":"ping","args":["' + b"x" * (hd.MAX_REQUEST + 100) + b'"]}\n'
    r = call(big)
    check(r.get("code") == "too_large", f"超过 {hd.MAX_REQUEST} 字节 → too_large")
    check(calls() == [], "超大请求不会被执行")
    # 连上不发：读超时（生产是 5s，测试调小）后回 timeout 并关连接，不能一直挂着
    hd.READ_TIMEOUT = 0.3
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(10)
    s.connect(str(hd.SOCKET_PATH))
    buf = b""
    while b"\n" not in buf:
        chunk = s.recv(4096)
        if not chunk:
            break
        buf += chunk
    s.close()
    hd.READ_TIMEOUT = 2.0
    check(json.loads(buf.split(b"\n", 1)[0].decode()).get("code") == "timeout",
          "连上不发 → 读超时回 timeout")

print("\n[F6] 执行超时：kill 整个进程组")
sandbox()
grant()
set_mode("slow")
hd.EXEC_TIMEOUT = 0.5
t0 = time.monotonic()
with Server():
    r = call({"v": 1, "cmd": "down", "args": []})
elapsed = time.monotonic() - t0
check(r.get("ok") is False and r.get("code") == "timeout", "超时 → timeout")
check(elapsed < 8, f"超时后迅速返回（{elapsed:.2f}s，没等假脚本睡满 30s）")
rec = calls()
check(len(rec) == 1, "超时前命令确实启动了")
if rec:
    pid = rec[0]["pid"]
    gone = False
    for _ in range(60):
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            gone = True
            break
        except PermissionError:
            break
        time.sleep(0.1)
    check(gone, "超时后被 kill（进程已不存在）")
set_mode("ok")
hd.EXEC_TIMEOUT = 10.0

print("\n[F7] 并发串行：flock 让两个请求排队，而不是互相踩配置")
sandbox()
grant()
set_mode("work")
hd.LOCK_TIMEOUT = 5.0
results = []


def _one():
    results.append(call({"v": 1, "cmd": "down", "args": []}))


with Server():
    t0 = time.monotonic()
    ts = [threading.Thread(target=_one) for _ in range(2)]
    for t in ts:
        t.start()
    for t in ts:
        t.join(timeout=30)
    elapsed = time.monotonic() - t0
check(len(results) == 2 and all(r and r.get("ok") for r in results), "两个并发请求都成功")
check(elapsed >= 1.0, f"两次 0.6s 的执行被串行化（总耗时 {elapsed:.2f}s ≥ 1.0s）")
check(len(calls()) == 2, "两个请求各执行一次")
set_mode("ok")

print("\n[F8] 等锁超时 → busy；ping 不占锁")
sandbox()
grant()
with Server():
    fd = os.open(str(hd.LOCK_PATH), os.O_RDWR | os.O_CREAT, 0o600)
    fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    try:
        hd.LOCK_TIMEOUT = 0.2
        t0 = time.monotonic()
        r = call({"v": 1, "cmd": "down", "args": []})
        waited = time.monotonic() - t0
        check(r.get("code") == "busy", "锁被占用 → busy")
        check(waited >= 0.15, f"确实等过锁（{waited:.2f}s）")
        r = call({"v": 1, "cmd": "ping", "args": []})
        check(r.get("ok") is True, "ping 不需要执行锁（锁被占用也能回）")
        check(calls() == [], "busy 时没有执行 proxyctl")
    finally:
        os.close(fd)
hd.LOCK_TIMEOUT = 5.0

print("\n[F9] 审计 JSONL：字段齐全、拒绝也记、超阈值轮转")
sandbox()
grant()
with Server():
    call({"v": 1, "cmd": "ping", "args": []})
    call({"v": 1, "cmd": "dns", "args": ["on"]})
    call({"v": 1, "cmd": "nope", "args": []})
lines = [json.loads(x) for x in hd.AUDIT_LOG.read_text(encoding="utf-8").splitlines() if x.strip()]
check(len(lines) >= 3, f"每次请求都有审计（{len(lines)} 条）")
check(all({"ts", "peer_uid", "cmd", "args", "ok", "code", "ms"}.issubset(set(x)) for x in lines),
      "审计字段 ts/peer_uid/cmd/args/ok/code/ms 齐全")
check(any(x["cmd"] == "dns" and x["ok"] is True and x["code"] == 0 for x in lines),
      "成功请求记 ok=true + proxyctl 退出码")
check(any(x["cmd"] == "nope" and x["ok"] is False and x["code"] == "invalid" for x in lines),
      "被拒绝的请求也记审计")
check(all(x["peer_uid"] == os.getuid() for x in lines), "审计记录对端 uid")
hd.AUDIT_MAX = 400
for _ in range(30):
    hd.audit(os.getuid(), "down", [], True, 0, 1)
check(hd.AUDIT_LOG.stat().st_size <= hd.AUDIT_MAX,
      f"超过阈值（测试里调小到 400B）后原地截断（{hd.AUDIT_LOG.stat().st_size}B）")
check(not hd.AUDIT_LOG.with_name(hd.AUDIT_LOG.name + ".1").exists(),
      "不再 rename 出 .1（launchd 的 stdout/stderr 句柄会跟着写进 .1）")
kept = [json.loads(x) for x in hd.AUDIT_LOG.read_text(encoding="utf-8").splitlines() if x.strip()]
check(kept and all(x.get("cmd") == "down" for x in kept), "截断后留下的都是最近的有效 JSON 行")
hd.AUDIT_MAX = 2 * 1024 * 1024

print("\n[F10] plist 渲染与 state 权限")
sandbox()
text = hd.render_plist("/opt/homebrew/bin/python3")
check(all(ph not in text for ph in ("__PYTHON__", "__HELPERD__", "__ROOT__")),
      "三个占位符全部替换")
pl = plistlib.loads(text.encode("utf-8"))
check(pl.get("Label") == "com.zc.proxyctl.helper", "Label = com.zc.proxyctl.helper")
check(pl.get("ProgramArguments") == ["/opt/homebrew/bin/python3", str(hd.HELPERD),
                                     "serve", "--root"],
      "ProgramArguments = python helperd serve --root")
check(pl.get("RunAtLoad") is True and pl.get("KeepAlive") is True, "RunAtLoad / KeepAlive = true")
check(pl.get("ProcessType") == "Background" and pl.get("ThrottleInterval") == 5,
      "ProcessType=Background / ThrottleInterval=5")
check("UserName" not in pl, "不设 UserName（以 root 运行）")
check(pl.get("StandardOutPath") == pl.get("StandardErrorPath") == "/var/log/proxyctl-helper.log",
      "stdout/stderr 都指向审计日志")
check(pl.get("WorkingDirectory") == str(hd.CODE_DIR), "WorkingDirectory = 代码目录")
try:
    hd.render_plist("/usr/bin/python3", root="/tmp/x", helperd="/tmp/x/helperd.py")
    check(True, "显式传 root/helperd 时渲染正常")
except RuntimeError as e:
    check(False, f"显式传 root/helperd 时渲染正常（{e}）")
hd.save_state({"version": hd.VERSION, "allowed_uids": [os.getuid()]})
check(oct(hd.STATE_PATH.stat().st_mode & 0o777) == "0o600", "state 文件 0600")
check(oct(hd.STATE_PATH.parent.stat().st_mode & 0o777) == "0o700", "state 目录 0700")
check(hd.load_state().get("allowed_uids") == [os.getuid()], "state 可读回")
check(hd.merge_uids({"allowed_uids": [501, 502]}, 501) == [501, 502], "升级安装合并 uid（去重）")
check(hd.merge_uids({}, 501) == [501], "首次安装写入 uid")
check(hd.allowed_uids({"allowed_uids": ["501", 502]}) == {0, 501, 502},
      "白名单解析容错，且 root 恒在")
check(hd.allowed_uids({}) == {0}, "没有 state 时白名单只有 root")

print("\n[F11] socket 权限 0660、安装/卸载流程（launchctl 打桩）")
sandbox()
with Server():
    mode = stat.S_IMODE(os.stat(str(hd.SOCKET_PATH)).st_mode)
    check(mode == 0o660, f"socket 权限 0660（实际 {oct(mode)}）")
    if os.geteuid() != 0:
        # 错误必须走 stderr：GUI 用 osascript 提权时只回传 stderr，写 stdout 会丢
        err_buf = io.StringIO()
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err_buf):
            rc_install = hd.install()
            rc_uninstall = hd.uninstall()
        err = err_buf.getvalue()
        check(rc_install != 0 and "root" in err, "非 root 执行 install 明确报错（走 stderr）")
        check(rc_uninstall != 0 and "root" in err, "非 root 执行 uninstall 明确报错（走 stderr）")
        err_buf = io.StringIO()
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(err_buf):
            rc_serve = hd.serve(root_only=True)
        check(rc_serve != 0 and "root" in err_buf.getvalue(), "非 root 跑 serve 明确拒绝")
# 用临时路径跑通真实安装流程：launchctl 与探测打桩，不碰系统
real_launchctl, real_probe = hd._launchctl, hd.probe
lc_calls = []
hd._launchctl = lambda argv, timeout=30: (lc_calls.append(list(argv)) or (0, ""))
hd.probe = lambda timeout=None: (True, {"ok": True, "version": hd.VERSION}, "")
# 代码副本目录 /Library/... 只有 root 能写：测试用临时目录替代复制与冒烟测试
code_dir = pathlib.Path(tempfile.mkdtemp(prefix="code.", dir=str(TMP))) / "code"


def fake_install_code():
    code_dir.mkdir(parents=True, exist_ok=True)
    for n in hd.CODE_FILES:
        shutil.copy2(ROOT / n, code_dir / n)      # 从真实仓库复制
    return code_dir, None


hd.CODE_INSTALL_DIR = code_dir
hd._install_code = fake_install_code
hd._smoke_test = lambda py, code, data: (True, "proxyctl 0.3.5")
try:
    rc, _ = capture(hd._install_now, os.getuid(), python=sys.executable)
    check(rc == 0, "install 流程返回 0")
    check(hd.PLIST_PATH.exists(), "plist 已落盘")
    check(stat.S_IMODE(hd.PLIST_PATH.stat().st_mode) == 0o644, "plist 0644")
    check(any(c[:2] == ["bootstrap", "system"] for c in lc_calls), "调用了 launchctl bootstrap system")
    check(any(c[:1] == ["bootout"] for c in lc_calls), "重装前先 bootout（幂等）")
    st = hd.load_state()
    check(st.get("allowed_uids") == [os.getuid()], "state 写入安装者 uid")
    check(st.get("root") == str(hd.ROOT) and st.get("python") == sys.executable,
          "state 记录数据根/解释器")
    check(st.get("code") == str(code_dir), "state 记录代码副本目录")
    check(st.get("version") == hd.VERSION, "state 记录版本")
    rc, _ = capture(hd._install_now, os.getuid() + 1, python=sys.executable)
    check(rc == 0 and set(hd.load_state()["allowed_uids"]) == {os.getuid(), os.getuid() + 1},
          "重复安装幂等，且白名单合并而不是覆盖")
    hd.AUDIT_LOG.write_text('{"ts":"x"}\n', encoding="utf-8")
    rc, _ = capture(hd._uninstall_now)
    check(rc == 0, "uninstall 返回 0")
    check(not hd.PLIST_PATH.exists(), "卸载删除 plist")
    check(not hd.STATE_PATH.exists(), "卸载删除 state")
    check(hd.AUDIT_LOG.exists(), "卸载保留审计日志")
finally:
    hd._launchctl, hd.probe = real_launchctl, real_probe

print("\n[F12] status：非 root 优雅、JSON 形状与 Rust 契约一致")
sandbox()
rc, text = capture(hd.status, as_json=True)
data = json.loads(text.strip())
check(rc == 0, "未安装时 status 退出码 0（不崩）")
check(data.get("installed") is False and data.get("running") is False, "未安装 → installed/running false")
check({"ok", "installed", "running", "version", "socket", "error"}.issubset(set(data)),
      "status JSON 字段与 HelperState 契约一致")
check(data.get("socket") == str(hd.SOCKET_PATH) and data.get("error"), "未安装时给 socket 与 error 提示")
hd.PLIST_PATH.parent.mkdir(parents=True, exist_ok=True)
hd.PLIST_PATH.write_text("x", encoding="utf-8")
grant()
with Server():
    rc, text = capture(hd.status, as_json=True)
    data = json.loads(text.strip())
    check(data.get("installed") is True and data.get("running") is True
          and data.get("version") == hd.VERSION, "运行中 → installed/running/version 都对")
    check(data.get("error") is None, "一切正常时 error 为 null")
    rc, text = capture(hd.status)
    check(rc == 0 and "特权助手" in text, "文本模式有中文提示")
    # 生产环境里普通用户读不到 0600 的 state（这里用"没有 version 字段"等价模拟）：
    # version 必须从 ping 响应兜底，否则 GUI 永远显示 version: null
    hd.save_state({"allowed_uids": [os.getuid()]})
    rc, text = capture(hd.status, as_json=True)
    data = json.loads(text.strip())
    check(data.get("version") == hd.VERSION, "state 里没有 version 时从 ping 兜底（非 root 真实路径）")
    grant()
# 已安装但进程没起来（launchd 任务挂了）：installed=true / running=false
sandbox()
hd.PLIST_PATH.parent.mkdir(parents=True, exist_ok=True)
hd.PLIST_PATH.write_text("x", encoding="utf-8")
dead = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
dead.bind(str(hd.SOCKET_PATH))       # 只留个 socket 文件，没人 listen
dead.close()
rc, text = capture(hd.status, as_json=True)
data = json.loads(text.strip())
check(data.get("installed") is True and data.get("running") is False and data.get("error"),
      "已安装但没运行 → installed=true / running=false / 有 error")
# 在跑但当前 uid 没被授权
grant(uid=os.getuid() + 4242)
with Server():
    rc, text = capture(hd.status, as_json=True)
    data = json.loads(text.strip())
    if os.geteuid() != 0:
        check(data.get("running") is True and data.get("error")
              and "白名单" in data.get("error", ""), "在跑但未授权 → running=true + 白名单提示")
    rc, text = capture(hd.status)
    check(rc == 0 and "特权助手" in text, "未授权时文本提示不崩溃")
sandbox()
rc, text = capture(hd.status)
check(rc == 0 and "未安装" in text, "未安装的文本提示清晰且不崩溃")

print("\n[F13] 子进程环境：注入 SUDO_UID/SUDO_GID（否则 GUI 读不到 api_secret）")
sandbox()
grant()
with Server():
    r = call({"v": 1, "cmd": "up", "args": ["--tun"]})
check(r.get("ok") is True, "up --tun 执行成功")
rec = calls()[-1]
check(rec["SUDO_UID"] == str(os.getuid()), "SUDO_UID = 发起请求的用户")
check(rec["SUDO_GID"] == str(os.getgid()), "SUDO_GID = 发起请求的用户组")
check(rec["HOME"] == "/var/root", "HOME = /var/root（不碰用户 home）")
check(rec["PATH"] == "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin", "PATH 固定")
check(pathlib.Path(rec["cwd"]).resolve() == hd.ROOT.resolve(), "cwd = 程序目录")
set_mode("fail")
with Server():
    r = call({"v": 1, "cmd": "down", "args": []})
check(r.get("ok") is False and r.get("code") == 3,
      "proxyctl 非 0 退出 → ok=false + 真实退出码")
check("boom" in (r.get("err") or ""), "stderr 原样带回")
with Server():
    r = call({"v": 1, "cmd": "doctor", "args": ["--fix"]})
check(r.get("ok") is True and r.get("code") == 3,
      "doctor 非 0 退出仍 ok=true（诊断结果本身是有效输出）")
set_mode("fail4")
with Server():
    r = call({"v": 1, "cmd": "restart", "args": []})
check(r.get("ok") is False and r.get("code") == 4,
      "restart rc=4 → ok=false + code=4（内核已停的契约）")
check("boom4" in (r.get("err") or ""), "restart 失败 stderr 原样带回")
set_mode("ok")

print("\n[F14] 收尾：属主是 root 的文件交还发起者（含符号链接提权防护）")
import types
d = sandbox()
rt = hd.ROOT / "runtime"
f1 = rt / "config.json"
f1.write_text("{}", encoding="utf-8")
f2 = hd.ROOT / "nodes.json"
mine = rt / "mine.log"
mine.write_text("", encoding="utf-8")

# 模拟“root 写的文件”：只把 uid 换成 0，其余元数据用真实值。
saved_stat, saved_lstat, saved_chown = os.stat, os.lstat, os.chown
saved_data_root = hd.data_root
hd.data_root = lambda: hd.ROOT          # 只操作沙箱里的 runtime/nodes.json
chowned = []


def fake_stat(path, *a, **kw):
    real = saved_stat(path, *a, **kw)
    if os.path.basename(str(path)) in ("config.json", "nodes.json"):
        return types.SimpleNamespace(st_mode=real.st_mode, st_uid=0,
                                     st_nlink=real.st_nlink, st_gid=real.st_gid)
    return real


def fake_chown(path, uid, gid, **kw):
    chowned.append((str(path), kw.get("dir_fd")))


try:
    os.stat, os.lstat, os.chown = fake_stat, fake_stat, fake_chown
    n = hd.handback(os.getuid(), os.getgid())
finally:
    os.stat, os.lstat, os.chown = saved_stat, saved_lstat, saved_chown
check(n == 2, f"只交接属主是 root 的条目（实际 {n} 个）")
check({p for p, _ in chowned} == {"config.json", str(f2)},
      "runtime/ 顶层与 nodes.json 都被交接（runtime 走 dir_fd）")
check(all(fd is not None for p, fd in chowned if p == "config.json"),
      "runtime 里的条目通过 dir_fd 操作，不拼路径")
check(hd.handback(0, 0) == 0, "root 发起的请求不做交接")

# P0 提权回归：把 runtime 换成指向别处的符号链接后，不能去 chown 链接目标里的文件。
outside = d / "outside"
outside.mkdir()
victim = outside / "passwd"
victim.write_text("root:x:0:0::/:/bin/sh\n", encoding="utf-8")
rt.rename(d / "runtime.bak")
os.symlink(outside, rt)
chowned.clear()
try:
    os.stat, os.lstat, os.chown = fake_stat, fake_stat, fake_chown
    n = hd.handback(os.getuid(), os.getgid())
finally:
    os.stat, os.chown = saved_stat, saved_chown
check(n == 1, f"符号链接的 runtime 被拒绝，只交接 nodes.json（实际 {n}）")
check(not any(p == "passwd" for p, _ in chowned), "链接目标里的文件没有被 chown（P0 提权已封）")
hd.data_root = saved_data_root

print("\n[F15] proxyctl helper 子命令接线")
rc, text = run_cli(["--help"])
check(rc == 0 and "helper" in text, "--help 里能看到 helper 子命令")
rc, text = run_cli(["helper", "status", "--json"])
try:
    data = json.loads(text.strip().splitlines()[-1])
except (ValueError, IndexError):
    data = {}
check(rc == 0, "helper status --json 非 root 退出码 0")
check({"ok", "installed", "running", "version", "socket", "error"}.issubset(set(data)),
      "helper status --json 形状正确")
rc, text = run_cli(["helper", "status"])
check(rc == 0 and "特权助手" in text, "helper status 文本模式不崩溃")
check(str(ROOT / "helperd.py") in (ROOT / "helperd.py").as_posix() and
      (ROOT / "helperd.py").exists(), "helperd.py 在仓库根")

# =========================================================================== 收尾
print()
if FAILS:
    print(f"✘ {len(FAILS)} 项失败")
    for f in FAILS:
        print(f"   - {f}")
    print(f"  临时目录：{TMP}")
    sys.exit(1)
print("✔ 全部通过")
shutil.rmtree(TMP, ignore_errors=True)
