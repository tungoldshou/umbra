#!/usr/bin/env python3
"""VPS 监控：流量用量 + 服务健康 + 线路延迟。

设计取舍：
- 纯标准库，不依赖第三方包；只读，不做任何切换（切换交给 watchdog.py，避免两者抢动作）。
- 流量统计来自 hysteria 的 trafficStats（服务端 127.0.0.1:9999），经 ssh 读取，不暴露公网。
- trafficStats 是内存计数，服务重启就归零 —— 所以本地用「累计偏移 + 当月份」的方式记账。
- 套餐流量未知时按 QUOTA_GB 估算，第一次跑会提示你改。
- 服务端地址 / SSH 端口 / stats secret 属于私有数据，放在 monitor-vps.local.json
  （已在 .gitignore，建议 chmod 600），仓库只提交 monitor-vps.local.example.json。

用法：
    cp monitor-vps.local.example.json monitor-vps.local.json  # 先填真实值
    python3 monitor-vps.py                # 巡检一次，正常/异常都打印
    python3 monitor-vps.py --quiet        # 只在有问题时打印并通知
    python3 monitor-vps.py --json         # 机器可读
    python3 monitor-vps.py --speed        # 额外做一次 10MB 下载测速（会消耗流量）
    python3 monitor-vps.py --set-quota 8000   # 写入套餐月流量（GB）
"""
from __future__ import annotations

import argparse
import calendar
import json
import os
import shlex
import subprocess
import sys
import time
from datetime import datetime, timezone

# ----------------------------------------------------------------- 配置

BASE = os.path.dirname(os.path.abspath(__file__))

# 私有数据（服务端地址/端口/secret）不入库：放 monitor-vps.local.json，环境变量可覆盖。
LOCAL_CONFIG = os.path.join(BASE, "monitor-vps.local.json")


def _load_local_config() -> dict:
    try:
        with open(LOCAL_CONFIG, encoding="utf-8") as f:
            data = json.load(f)
    except FileNotFoundError:
        return {}
    except Exception as e:  # noqa: BLE001
        print(f"读取 {os.path.basename(LOCAL_CONFIG)} 失败：{e}", file=sys.stderr)
        return {}
    return data if isinstance(data, dict) else {}


_LOCAL = _load_local_config()


def _conf(key: str, env: str, default):
    """环境变量 > monitor-vps.local.json > 默认值。"""
    val = os.environ.get(env)
    if val not in (None, ""):
        return val
    return _LOCAL.get(key, default)


VPS_HOST = str(_conf("vps_host", "PROXYCTL_VPS_HOST", ""))
VPS_SSH_PORT = int(_conf("vps_ssh_port", "PROXYCTL_VPS_SSH_PORT", 22))
VPS_USER = str(_conf("vps_user", "PROXYCTL_VPS_USER", "root"))
STATS_SECRET = str(_conf("stats_secret", "PROXYCTL_STATS_SECRET", ""))
STATS_URL = str(_conf("stats_url", "PROXYCTL_STATS_URL", "http://127.0.0.1:9999/traffic"))
CONFIGURED = bool(VPS_HOST and STATS_SECRET)



def mixed_port():
    """代理端口：overrides.json（up --port 写的）优先，其次 nodes.json，最后 10808。

    以前这里硬编码 10808，`proxyctl up --port 10818` 之后测速会全部超时，
    看起来像"节点全挂了"，实际是端口不对。
    """
    port = None
    try:
        with open(os.path.join(BASE, "runtime", "overrides.json"), encoding="utf-8") as f:
            port = json.load(f).get("mixed_port")
    except (OSError, ValueError):
        pass
    if not port:
        try:
            with open(NODES_FILE, encoding="utf-8") as f:
                port = (json.load(f).get("client") or {}).get("mixed_port")
        except (OSError, ValueError, AttributeError):
            pass
    try:
        return int(port or 10808)
    except (TypeError, ValueError):
        return 10808


LATENCY_URL = "https://www.gstatic.com/generate_204"
LATENCY_WARN_MS = 3000

STATE_FILE = os.path.join(BASE, "runtime", "monitor-state.json")
LOG_FILE = os.path.join(BASE, "runtime", "monitor.log")
NODES_FILE = os.path.join(BASE, "nodes.json")
PROXY = f"http://127.0.0.1:{mixed_port()}"   # 本机 sing-box 混合端口

DEFAULT_QUOTA_GB = 2000                   # 未知套餐时的保守值，用 --set-quota 覆盖
WARN_RATIO = 0.80
CRIT_RATIO = 0.95

CONFIG_HINT = (
    "缺少服务端连接信息：把 monitor-vps.local.example.json 复制为 "
    "monitor-vps.local.json 并填入 vps_host / vps_ssh_port / stats_secret"
    "（chmod 600；该文件已在 .gitignore 中）。"
)


def ssh_argv() -> list[str] | None:
    """SSH 命令前缀；未配置时返回 None。"""
    if not CONFIGURED:
        return None
    return [
        "ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10",
        "-o", "StrictHostKeyChecking=yes",
        "-p", str(VPS_SSH_PORT), f"{VPS_USER}@{VPS_HOST}",
    ]

# ----------------------------------------------------------------- 小工具


def now_iso() -> str:
    return datetime.now().astimezone().isoformat(timespec="seconds")


def run(cmd: list[str], timeout: int = 25, stdin_text: str | None = None) -> tuple[int, str]:
    try:
        p = subprocess.run(cmd, input=stdin_text, capture_output=True, text=True, timeout=timeout)
        return p.returncode, (p.stdout or "") + (p.stderr or "")
    except subprocess.TimeoutExpired:
        return 124, "timeout"
    except Exception as e:  # noqa: BLE001
        return 1, f"{type(e).__name__}: {e}"


def ssh_run(remote_cmd: str, timeout: int = 25,
            stdin_text: str | None = None) -> tuple[int, str]:
    argv = ssh_argv()
    if argv is None:
        return 2, CONFIG_HINT
    return run(argv + [remote_cmd], timeout=timeout, stdin_text=stdin_text)


def load_state() -> dict:
    try:
        with open(STATE_FILE, encoding="utf-8") as f:
            return json.load(f)
    except Exception:  # noqa: BLE001
        return {}


def save_state(st: dict) -> None:
    os.makedirs(os.path.dirname(STATE_FILE), exist_ok=True)
    tmp = STATE_FILE + ".tmp"
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(st, f, ensure_ascii=False, indent=2)
    os.replace(tmp, STATE_FILE)


def log(line: str) -> None:
    os.makedirs(os.path.dirname(LOG_FILE), exist_ok=True)
    with open(LOG_FILE, "a", encoding="utf-8") as f:
        f.write(f"{now_iso()}  {line}\n")


def notify(title: str, msg: str) -> None:
    """macOS 原生通知；失败静默降级为日志。"""
    script = (
        f'display notification {json.dumps(msg, ensure_ascii=False)} '
        f'with title {json.dumps(title, ensure_ascii=False)} sound name "Glass"'
    )
    rc, _ = run(["osascript", "-e", script], timeout=10)
    if rc != 0:
        log(f"通知发送失败：{title} / {msg}")


def human_bytes(n: float) -> str:
    for unit in ("B", "KB", "MB", "GB", "TB"):
        if abs(n) < 1024 or unit == "TB":
            return f"{n:.1f}{unit}"
        n /= 1024
    return f"{n:.1f}TB"

# ----------------------------------------------------------------- 各检查项


def check_services() -> dict:
    """服务端两个内核是否都在跑 + 端口是否在听。"""
    cmd = (
        "echo SVC=$(systemctl is-active hysteria-server),"\
        "$(systemctl is-active xray),$(systemctl is-active ssh);"
        "echo UDP=$(ss -lunp | grep -c '\"hysteria\"');"
        "echo TCP=$(ss -lnptu | grep -c '\"xray\"');"
        "echo NFTHOP=$(nft list tables | grep -c hysteria)"
    )
    rc, out = ssh_run(cmd, timeout=30)
    res = {"ssh_ok": rc == 0, "raw": out.strip()}
    if rc != 0:
        res.update(hy2=False, xray=False, ssh=False, udp_listener=False, nft_hop=False)
        return res
    vals = {}
    for line in out.splitlines():
        if "=" in line:
            k, v = line.split("=", 1)
            vals[k.strip()] = v.strip()
    svc = vals.get("SVC", "").split(",")
    res.update(
        hy2=len(svc) > 0 and svc[0] == "active",
        xray=len(svc) > 1 and svc[1] == "active",
        ssh=len(svc) > 2 and svc[2] == "active",
        udp_listener=vals.get("UDP", "0").strip() not in ("0", ""),
        nft_hop=vals.get("NFTHOP", "0").strip() not in ("0", ""),
    )
    return res


def fetch_traffic() -> dict | None:
    """从 trafficStats 拿累计收发字节；返回 {'total': bytes, 'per_id': {...}}。"""
    # 密钥不能出现在 argv 里：本地 `ps`、ssh 远端审计、以及本机 shell history
    # 都能看到它。改成把 header 从 stdin 交给 curl 的 -K -（curl 配置模式）。
    cmd = "curl -s -m 8 -K - %s" % shlex.quote(STATS_URL)
    rc, out = ssh_run(cmd, timeout=20,
                      stdin_text='header = "Authorization: %s"\n' % STATS_SECRET)
    if rc != 0:
        return None
    body = out.strip().splitlines()[-1] if out.strip() else ""
    try:
        data = json.loads(body)
    except Exception:  # noqa: BLE001
        return None
    per_id, total = {}, 0
    for k, v in data.items():
        if not isinstance(v, dict):
            continue
        b = int(v.get("tx", 0)) + int(v.get("rx", 0))
        per_id[k] = b
        total += b
    return {"total": total, "per_id": per_id}


def account_traffic(cur: dict, st: dict) -> dict:
    """把内存计数换算成「本月累计」，并处理服务重启导致的归零。"""
    raw = cur["total"]
    month = datetime.now().strftime("%Y-%m")
    if st.get("month") != month:
        # 跨月时服务端计数是「进程启动以来」的累计值，直接清 offset 会让
        # used = raw 变成"服务启动以来全部流量"（月初必报 95% 假警）。
        # 正确做法：把本月第一条采样当作基线，offset 取负值抵消。
        st["month"] = month
        st["used_at_month_start"] = raw
        st["offset"] = -raw
        st["last_raw"] = raw
        # 跨月时旧的当日增量/基准都属于上个月，不能参与本月第一天的计算。
        st["day_key"] = datetime.now().strftime("%Y-%m-%d")
        st["day_used"] = 0
        st["prev_used"] = 0
    last_raw = int(st.get("last_raw", 0))
    if raw < last_raw:                      # 服务重启/计数器归零
        st["offset"] = int(st.get("offset", 0)) + last_raw
    used = int(st.get("offset", 0)) + raw
    st["last_raw"] = raw
    st["used"] = used
    # 当天增量：用上次采样的 used 差值，异常（负/跨月）则记 0
    prev_used = st.get("prev_used")
    prev_at = st.get("prev_at")
    today = datetime.now().strftime("%Y-%m-%d")
    if prev_used is not None and prev_at and int(prev_used) <= used:
        day_key = st.get("day_key")
        if day_key != today:
            st["day_key"] = today
            st["day_used"] = 0
        st["day_used"] = int(st.get("day_used", 0)) + (used - int(prev_used))
    else:
        st.setdefault("day_key", today)
        st.setdefault("day_used", 0)
    st["prev_used"] = used
    st["prev_at"] = now_iso()
    st["updated"] = now_iso()
    return st


def check_latency() -> dict:
    """经本机代理打一次 204，测实际可用延迟。"""
    cmd = [
        "curl", "-s", "-o", "/dev/null", "-w", "%{http_code} %{time_total}",
        "-x", PROXY, "-m", "10", LATENCY_URL,
    ]
    rc, out = run(cmd, timeout=20)
    parts = out.strip().split()
    if rc != 0 or len(parts) < 2:
        return {"ok": False, "ms": None, "detail": out.strip()[:120]}
    code, t = parts[0], float(parts[1])
    return {"ok": code == "204", "ms": int(t * 1000), "detail": f"http={code}"}


def current_node() -> str:
    try:
        with open(NODES_FILE, encoding="utf-8") as f:
            return json.load(f).get("active", "?")
    except Exception:  # noqa: BLE001
        return "?"


def speed_sample() -> dict:
    """10MB 下载测速（可选，消耗流量）。"""
    cmd = [
        "curl", "-s", "-o", "/dev/null", "-x", PROXY, "-m", "60",
        "-w", "%{speed_download} %{time_total}",
        "https://speed.cloudflare.com/__down?bytes=10000000",
    ]
    rc, out = run(cmd, timeout=80)
    parts = out.strip().split()
    if rc != 0 or len(parts) < 2:
        return {"ok": False, "mbps": None, "detail": out.strip()[:120]}
    bps, t = float(parts[0]), float(parts[1])
    return {"ok": True, "mbps": round(bps * 8 / 1_000_000, 1),
            "mb_s": round(bps / 1_048_576, 2), "secs": round(t, 1)}

# ----------------------------------------------------------------- 主流程


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--quiet", action="store_true", help="只在有问题时输出/通知")
    ap.add_argument("--json", action="store_true", help="输出 JSON")
    ap.add_argument("--speed", action="store_true", help="附加 10MB 测速")
    ap.add_argument("--set-quota", type=float, metavar="GB", help="设置套餐月流量（GB）")
    ap.add_argument("--set-used", type=float, metavar="GB", help="以面板显示的本月已用流量校准基线（GB）")
    args = ap.parse_args()

    st = load_state()
    if args.set_quota:
        st["quota_gb"] = float(args.set_quota)
        save_state(st)
        print(f"已设置套餐月流量：{args.set_quota:g} GB")
        if args.set_used is None:
            return 0

    if not CONFIGURED:
        print(CONFIG_HINT)
        log("CONFIG " + CONFIG_HINT)
        return 2

    if args.set_used is not None:
        cur = fetch_traffic()
        if cur is None:
            print("读不到服务端 trafficStats，校准失败（检查 SSH / secret）")
            return 1
        raw = int(cur["total"])
        target = int(float(args.set_used) * 1024 ** 3)
        st["offset"] = target - raw          # 让 offset + raw == 面板已用量
        st["last_raw"] = raw
        st["used"] = target
        st["prev_used"] = target             # 避免下一次采样把基线算成「今天新增」
        st["month"] = datetime.now().strftime("%Y-%m")
        save_state(st)
        gb = lambda n: n / 1024 ** 3
        print(f"已按面板校准：本月已用 {args.set_used:g} GB"
              f"（服务端计数器 {gb(raw):.3f} GB + 历史基线 {gb(st['offset']):.3f} GB）")
        print(f"套餐 {float(st.get('quota_gb', DEFAULT_QUOTA_GB)):g} GB，"
              f"剩余 {float(st.get('quota_gb', DEFAULT_QUOTA_GB)) - args.set_used:.2f} GB")
        return 0

    quota_gb = float(st.get("quota_gb", DEFAULT_QUOTA_GB))
    problems: list[str] = []

    # 1) 服务端健康
    svc = check_services()
    if not svc["ssh_ok"]:
        problems.append("SSH 连不上服务端（可能 IP 被墙或机器挂了）")
    else:
        if not svc["hy2"]:
            problems.append("hysteria-server 未运行")
        if not svc["udp_listener"]:
            problems.append("hysteria 没有监听 UDP 端口")
        if not svc["xray"]:
            problems.append("xray（Reality 备份）未运行")
        if not svc["nft_hop"]:
            problems.append("端口跳跃 nftables 表不存在")

    # 2) 流量
    traffic = fetch_traffic() if svc["ssh_ok"] else None
    used_gb = day_gb = None
    if traffic is None:
        if svc["ssh_ok"]:
            problems.append("trafficStats 读不到（服务可能刚重启）")
    else:
        st = account_traffic(traffic, st)
        used_gb = st["used"] / 1024 ** 3
        day_gb = int(st.get("day_used", 0)) / 1024 ** 3
        ratio = used_gb / quota_gb if quota_gb else 0
        if ratio >= CRIT_RATIO:
            problems.append(f"本月已用 {used_gb:.0f}GB / {quota_gb:g}GB（{ratio*100:.0f}%，快超了）")
        elif ratio >= WARN_RATIO:
            problems.append(f"本月已用 {used_gb:.0f}GB / {quota_gb:g}GB（{ratio*100:.0f}%）")
        # 按当前速度外推
        now = datetime.now()
        dim = calendar.monthrange(now.year, now.month)[1]
        if used_gb > 0 and now.day >= 2:
            projected = used_gb / now.day * dim
            if projected > quota_gb:
                problems.append(f"按当前速度预计本月 {projected:.0f}GB，会超套餐 {quota_gb:g}GB")

    # 3) 本机线路
    lat = check_latency()
    if not lat["ok"]:
        problems.append(f"经代理访问 {LATENCY_URL} 失败（{lat['detail']}）")
    elif lat["ms"] and lat["ms"] > LATENCY_WARN_MS:
        problems.append(f"线路延迟偏高 {lat['ms']}ms")

    node = current_node()
    if node not in ("vps-hy2", "vps-reality"):
        problems.append(f"当前出口不是自建节点（{node}），watchdog 应会在下轮切回")

    speed = speed_sample() if args.speed else None
    if speed and not speed["ok"]:
        problems.append(f"测速失败（{speed['detail']}）")

    st["last_check"] = now_iso()
    st["last_problems"] = problems
    save_state(st)

    result = {
        "time": now_iso(),
        "node": node,
        "services": {k: svc.get(k) for k in ("hy2", "xray", "ssh", "udp_listener", "nft_hop")},
        "traffic": {
            "month_used_gb": round(used_gb, 2) if used_gb is not None else None,
            "today_gb": round(day_gb, 3) if day_gb is not None else None,
            "quota_gb": quota_gb,
            "month": st.get("month"),
        },
        "latency_ms": lat.get("ms"),
        "speed": speed,
        "problems": problems,
    }

    if args.json:
        print(json.dumps(result, ensure_ascii=False, indent=2))
    elif problems:
        print(f"⚠️  {now_iso()} 监控发现 {len(problems)} 个问题：")
        for p in problems:
            print(f"   - {p}")
    elif not args.quiet:
        used_txt = f"{used_gb:.1f}/{quota_gb:g}GB" if used_gb is not None else "流量未知"
        spd = f" · 测速 {speed['mbps']}Mbps" if speed and speed.get("ok") else ""
        print(f"✔ {now_iso()} 一切正常 · 出口 {node} · 本月 {used_txt} · 延迟 {lat['ms']}ms{spd}")

    log(("PROBLEM " if problems else "OK ") + json.dumps(
        {"node": node, "used_gb": result["traffic"]["month_used_gb"],
         "today_gb": result["traffic"]["today_gb"], "latency_ms": lat.get("ms"),
         "problems": problems}, ensure_ascii=False))

    if problems:
        notify("VPS 监控告警", "；".join(problems[:3]))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
