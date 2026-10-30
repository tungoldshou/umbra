#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""代理看门狗：定时检查当前节点，挂了自动切到可用的；全挂了自动刷新列表。

launchd：com.zc.proxyctl.watchdog.plist（每 2 小时）
手动：  python3 watchdog.py
        python3 watchdog.py --dry-run        # 只体检不切换
        python3 watchdog.py --simulate-fail  # 假装当前节点死了，验证自动切换链路
"""
import argparse
import fcntl
import json
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
PROXYCTL = os.path.join(HERE, "proxyctl")
NODES = os.path.join(HERE, "nodes.json")
SUBS = os.path.join(HERE, "subs.json")
RUNTIME = os.path.join(HERE, "runtime")
LOG = os.path.join(RUNTIME, "watchdog.log")
LOCK = os.path.join(RUNTIME, "watchdog.lock")
PY = sys.executable or "/opt/homebrew/bin/python3"
CURL = "/usr/bin/curl"
OSASCRIPT = "/usr/bin/osascript"
HEALTH_TARGETS = ["https://www.gstatic.com/generate_204",
                  "https://www.google.com/generate_204"]
REFRESH_MIN_GAP = 6 * 3600  # 自动刷新最短间隔


def mixed_port():
    """代理端口：overrides.json（up --port 写的）优先，其次 nodes.json，最后 10808。

    以前这里硬编码 10808，用 `proxyctl up --port 10818` 改过端口之后，
    看门狗会一直探测一个没人监听的端口，然后判定"全挂了"乱切节点。
    """
    port = None
    try:
        with open(os.path.join(RUNTIME, "overrides.json"), encoding="utf-8") as f:
            port = json.load(f).get("mixed_port")
    except (OSError, ValueError):
        pass
    if not port:
        try:
            with open(NODES, encoding="utf-8") as f:
                port = (json.load(f).get("client") or {}).get("mixed_port")
        except (OSError, ValueError, AttributeError):
            pass
    try:
        return int(port or 10808)
    except (TypeError, ValueError):
        return 10808


def log(msg, quiet=False):
    line = f"{time.strftime('%Y-%m-%d %H:%M:%S')}  {msg}"
    os.makedirs(RUNTIME, exist_ok=True)
    try:
        with open(LOG, "a", encoding="utf-8") as f:
            f.write(line + "\n")
        # 只保留最近 400 行
        with open(LOG, encoding="utf-8", errors="replace") as f:
            lines = f.readlines()
        if len(lines) > 400:
            with open(LOG, "w", encoding="utf-8") as f:
                f.writelines(lines[-400:])
    except OSError:
        pass
    if not quiet:
        print(line, flush=True)


def notify(title, message, quiet=False):
    if quiet:
        return
    try:
        subprocess.run([OSASCRIPT, "-e",
                        f'display notification "{message}" with title "{title}" sound name "Ping"'],
                       capture_output=True, timeout=10)
    except Exception:  # noqa: BLE001
        pass


def run(cmd, timeout=60):
    try:
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
        return r.returncode, (r.stdout or "") + (r.stderr or "")
    except subprocess.TimeoutExpired:
        return -1, "timeout"
    except Exception as e:  # noqa: BLE001
        return -2, str(e)


def load_nodes():
    try:
        d = json.load(open(NODES))
        nodes = [n for n in d.get("nodes", []) if not n.get("disabled")]
        prefer = [x for x in (d.get("prefer") or []) if isinstance(x, str)]
        return d.get("active"), nodes, prefer
    except Exception as e:  # noqa: BLE001
        log(f"读取 nodes.json 失败：{e}")
        return None, [], []


def tun_enabled():
    """nodes.json 里 client.tun.enabled 是否为真。TUN 内核必须以 root 运行，看门狗是普通用户。"""
    try:
        d = json.load(open(NODES))
        return bool((d.get("client") or {}).get("tun", {}).get("enabled"))
    except Exception:  # noqa: BLE001
        return False


def core_running():
    rc, out = run([PROXYCTL, "status"], timeout=20)
    return rc == 0 and "内核运行中" in out


def health(attempts=2, timeout=8):
    """经本机混合端口打两个探测地址；任一成功即认为当前节点可用。"""
    proxy = f"http://127.0.0.1:{mixed_port()}"
    for t in HEALTH_TARGETS:
        for _ in range(attempts):
            rc, out = run([CURL, "-s", "-o", "/dev/null", "-m", str(timeout),
                           "-x", proxy, "-w", "%{http_code}", t],
                          timeout=timeout + 4)
            if rc == 0 and out.strip() in ("204", "200"):
                return True, t
    return False, ""


def switch(name):
    rc, out = run([PROXYCTL, "switch", name, "--no-test"], timeout=30)
    return rc == 0, out.strip()[:200]


def sysproxy_offline():
    rc, out = run([PROXYCTL, "sysproxy", "state"], timeout=20)
    if rc != 0:
        return None
    lines = [l for l in out.splitlines() if l.strip()]
    return bool(lines) and all("关闭" in l for l in lines)


def last_refresh_ts():
    try:
        return os.path.getmtime(NODES)
    except OSError:
        return 0


def do_refresh():
    log("触发自动刷新免费节点（refresh-free-nodes.py，约 3~5 分钟）")
    rc, out = run([PY, os.path.join(HERE, "refresh-free-nodes.py")], timeout=900)
    tail = "\n".join(out.strip().splitlines()[-6:])
    log(f"刷新结束 rc={rc}\n{tail}")
    return rc == 0


def subs_due():
    """返回到了更新间隔的订阅名。"""
    try:
        with open(SUBS, encoding="utf-8") as f:
            d = json.load(f)
    except (OSError, ValueError):
        return []
    now = time.time()
    due = []
    for s in d.get("subscriptions", []):
        hours = float(s.get("interval_hours") or 24)
        if now - float(s.get("last_update") or 0) >= hours * 3600:
            due.append(s["name"])
    return due


def update_due_subs(quiet=False):
    """订阅到期就拉一次（sub update 成功后内部会重启内核并热切）。"""
    names = subs_due()
    if not names:
        log("订阅：没有到期的", quiet=True)
        return 0
    log(f"订阅到期：{'、'.join(names)} → 逐个更新")
    for name in names:
        rc, out = run([PROXYCTL, "sub", "update", name, "--quiet"], timeout=900)
        tail = "\n".join(out.strip().splitlines()[-5:])
        log(f"  订阅 {name} 更新结束 rc={rc}\n{tail}")
    notify("订阅已更新", f"已更新 {len(names)} 个订阅", quiet)
    return 0


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dry-run", action="store_true", help="只体检，不切换")
    ap.add_argument("--simulate-fail", action="store_true", help="假装当前节点已死，验证切换")
    ap.add_argument("--no-refresh", action="store_true", help="全部节点挂掉时不自动刷新")
    ap.add_argument("--no-notify", action="store_true", help="不发系统通知")
    ap.add_argument("--subs-only", action="store_true", help="只更新到期的订阅，不体检节点")
    a = ap.parse_args()
    quiet = a.no_notify

    os.makedirs(RUNTIME, exist_ok=True)
    lockf = open(LOCK, "w")
    try:
        fcntl.flock(lockf, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        log("上一次看门狗还在跑，跳过", quiet=True)
        return 0

    # 日志体积上限：内核在整个运行期握着日志文件，rotate_log 只在 up 时跑得动，
    # 所以这里每轮（默认 2h）顺手压一次，免得单份日志又长回 20MB+。
    # 失败只记一笔，不影响后续体检（老版本 proxyctl 没有这个子命令时也一样）。
    rc, trim_out = run([PROXYCTL, "log-trim", "--quiet"], timeout=30)
    if rc != 0:
        log(f"日志压缩跳过（忽略）：{trim_out.strip()[:200]}", quiet=True)

    if a.subs_only:
        return update_due_subs(quiet)

    active, nodes, prefer = load_nodes()
    if not nodes:
        log("nodes.json 里没有可用节点")
        notify("代理看门狗", "nodes.json 里没有可用节点", quiet)
        return 1

    if not core_running():
        if tun_enabled():
            # TUN 内核必须 root 起；看门狗跑在普通用户下，只能试免密 sudo（通常没有）
            log("内核未运行且处于 TUN 模式 → 尝试 sudo -n up --tun")
            run(["sudo", "-n", PROXYCTL, "up", "--tun"], timeout=90)
            time.sleep(2)
            if not core_running():
                log("TUN 内核启动失败（需要密码）→ 请手动执行：sudo proxyctl up --tun")
                notify("代理看门狗", "TUN 模式内核未运行，请手动执行：sudo proxyctl up --tun", quiet)
                run([PROXYCTL, "dns", "off"], timeout=30)  # 别让整机 DNS 停在死掉的 TUN 上
                return 1
        else:
            log("内核未运行 → proxyctl up")
            run([PROXYCTL, "up"], timeout=60)
            time.sleep(2)
            if not core_running():
                log("内核启动失败")
                notify("代理看门狗", "内核启动失败，代理不可用", quiet)
                return 1

    if sysproxy_offline():
        if tun_enabled():
            log("TUN 模式下系统代理本就该关闭，跳过自动开启", quiet=True)
        else:
            log("检测到系统代理被关闭 → 重新打开")
            run([PROXYCTL, "sysproxy", "on"], timeout=30)

    if tun_enabled() and core_running():
        # 新插网卡/新 Wi-Fi/启用被禁服务后其 DNS 会回落到 DHCP/RDNSS → 泄漏静默复发
        rc, o = run([PROXYCTL, "dns", "state"], timeout=30)
        lines = [l for l in (o or "").splitlines() if ":" in l and l.strip()]
        if rc == 0 and lines and not all("→ TUN" in l for l in lines):
            log("TUN 在跑但系统 DNS 没全指 TUN → 重新强制")
            rc2, o2 = run([PROXYCTL, "dns", "on"], timeout=60)
            if rc2 != 0:
                log(f"DNS 重新强制失败：{o2.strip()[:200]}")

    ok, target = health()
    if a.simulate_fail:
        log(f"[模拟] 忽略当前节点 {active} 的健康结果（实际={'正常' if ok else '异常'}）")
        ok = False

    if ok:
        # 只要自建节点（prefer）还活着，就不许停留在免费节点上
        if prefer and active not in prefer:
            for name in prefer:
                cand = next((n for n in nodes if n["name"] == name), None)
                if not cand:
                    continue
                good, out = switch(name)
                if not good:
                    log(f"  自建节点 {name} 切换失败：{out}")
                    continue
                time.sleep(0.4)
                alive, _ = health(attempts=1, timeout=6)
                if alive:
                    log(f"✅ 自建节点 {name} 可用 → 从 {active} 切回")
                    notify("代理已回到自建节点", f"{name} 恢复，已从 {active} 切回", quiet)
                    update_due_subs(quiet)
                    return 0
                log(f"  自建节点 {name} 探测失败，保持 {active}")
            log(f"当前节点 {active} 正常（{target}），自建节点暂不可用，保持现状")
        else:
            log(f"当前节点 {active} 正常（{target}）")
        update_due_subs(quiet)
        return 0

    # 候选顺序：prefer（自建）优先，其余（免费）垫底
    order, seen = [], set()
    for name in prefer:
        n = next((x for x in nodes if x["name"] == name and x["name"] != active), None)
        if n and name not in seen:
            order.append(n); seen.add(name)
    for n in nodes:
        if n["name"] != active and n["name"] not in seen:
            order.append(n); seen.add(n["name"])

    log(f"当前节点 {active} 无响应，开始找备用节点…")
    if a.dry_run:
        for n in order:
            log(f"  候选：{n['name']} ({n['type']} {n['server']}:{n['port']})")
        return 0

    for n in order:
        good, out = switch(n["name"])
        if not good:
            log(f"  切到 {n['name']} 失败：{out}")
            continue
        time.sleep(0.4)
        alive, _ = health(attempts=1, timeout=6)
        if alive:
            log(f"✅ {active} 挂了 → 已自动切到 {n['name']}")
            notify("代理已自动切换", f"{active} 无响应 → 已切到 {n['name']}", quiet)
            return 0
        log(f"  {n['name']} 探测失败，继续下一个")

    # 全部挂掉
    log("❌ 所有节点均不可用")
    notify("代理全部不可用", "所有节点都探测失败，准备尝试自动刷新", quiet)
    if a.no_refresh:
        return 1
    if time.time() - last_refresh_ts() < REFRESH_MIN_GAP:
        log(f"距上次刷新不足 {REFRESH_MIN_GAP//3600}h，本轮不刷新（避免频繁打 GitHub）")
        notify("代理全部不可用", "节点全挂，且刚刷新过不久，建议手动检查", quiet)
        return 1
    if not do_refresh():
        notify("自动刷新失败", "免费节点全部不可用，请手动处理", quiet)
        return 1

    active, nodes, prefer = load_nodes()
    if active and health(attempts=2):
        log(f"刷新后当前节点 {active} 恢复正常")
        notify("代理已恢复", f"自动刷新成功，当前节点 {active}", quiet)
        return 0
    for n in nodes:
        if n["name"] == active:
            continue
        good, _ = switch(n["name"])
        if good and health(attempts=1, timeout=6)[0]:
            log(f"刷新后切到 {n['name']} 成功")
            notify("代理已恢复", f"自动刷新成功，已切到 {n['name']}", quiet)
            return 0
    notify("自动刷新未救回", "刷新后依然没有可用节点", quiet)
    return 1


if __name__ == "__main__":
    sys.exit(main())
