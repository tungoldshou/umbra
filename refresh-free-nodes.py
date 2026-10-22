#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""重新抓取免费节点 → 实测 → 写回 proxyctl/nodes.json 与 free-nodes/

用法：
    python3 refresh-free-nodes.py            # 抓 + 测 + 写回
    python3 refresh-free-nodes.py --dry-run  # 只抓和测，不写回
    python3 refresh-free-nodes.py --limit 80 # 只测前 80 个候选（默认全测）

设计要点：
- GitHub only：raw.githubusercontent.com 在本机被墙，api.github.com 直连可用。
- 实测用临时 sing-box 实例（127.0.0.1:11908 / 11913），不碰生产实例。
- 测速目标 https://www.gstatic.com/generate_204，成功后再补测 google/generate_204。
- 写回时只增删 name 以 "free-" 开头的节点，保留手动加的节点（iproyal 等）。
"""
import argparse
import base64
import json
import os
import re
import socket
import subprocess
import sys
import time
import urllib.parse as up
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
SB = os.path.join(HERE, "bin", "sing-box")
NODES = os.path.join(HERE, "nodes.json")
FREE_DIR = os.path.join(HERE, "free-nodes")
RUNTIME = os.path.join(HERE, "runtime")
API_SECRET_PATH = os.path.join(RUNTIME, "api_secret")


def test_ports():
    """临时内核端口按 pid 派生：写死 11908/11913 会和 subcmd.py 抢同一对端口。

    两个脚本同时跑（launchd 的 refresh 撞上手动 proxyctl sub update）时，
    后起的那个临时内核 bind 失败直接退出，实测全部失败 → 看起来像"免费节点全挂"。
    """
    # 20000-24000 之间，避开 macOS 临时端口段(49152+)与常用服务端口
    base = 20000 + (os.getpid() % 2000) * 2
    return base, base + 1


def wait_port(port, timeout=8.0):
    """等临时内核端口真的能连上（替代固定 sleep 2.5）。"""
    deadline = time.time() + timeout
    while time.time() < deadline:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            s.settimeout(0.3)
            if s.connect_ex(("127.0.0.1", port)) == 0:
                return True
        time.sleep(0.1)
    return False

REPOS = [
    ("ripaojiedian/freenode", "sub"),
    ("Pawdroid/Free-servers", "sub"),
    ("freefq/free", "v2"),
    ("free-nodes/v2rayfree", "v2"),
    ("aiboboxx/v2rayfree", "v2"),
]


def log(*a):
    print(*a, flush=True)


def api_secret():
    """与 proxyctl 共用同一个 secret（runtime/api_secret）；没有就生成一个。"""
    try:
        s = open(API_SECRET_PATH).read().strip()
        if s:
            return s
    except OSError:
        pass
    import secrets as _secrets
    s = _secrets.token_urlsafe(24)
    os.makedirs(RUNTIME, exist_ok=True)
    fd = os.open(API_SECRET_PATH, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        os.write(fd, s.encode())
    finally:
        os.close(fd)
    return s


# --------------------------------------------------------------------------- 抓取
def fetch_api(repo, path, tries=2):
    url = f"https://api.github.com/repos/{repo}/contents/{path}"
    err = None
    for _ in range(tries):
        try:
            req = urllib.request.Request(
                url, headers={"Accept": "application/vnd.github.raw", "User-Agent": "curl/8"})
            with urllib.request.urlopen(req, timeout=40) as r:
                return r.read().decode("utf-8", "replace")
        except Exception as e:  # noqa: BLE001
            err = e
            time.sleep(1.5)
    raise err


def maybe_b64(text):
    s = text.strip()
    if not s or s[0] in "{[":
        return s
    if re.fullmatch(r"[A-Za-z0-9+/=\s]+", s[:200]):
        try:
            return base64.b64decode(s + "==").decode("utf-8", "replace")
        except Exception:  # noqa: BLE001
            return s
    return s


def grab():
    links, seen = [], set()
    for repo, path in REPOS:
        try:
            raw = fetch_api(repo, path)
        except Exception as e:  # noqa: BLE001
            log(f"  ✗ {repo}/{path}: {type(e).__name__} {str(e)[:60]}")
            continue
        txt = maybe_b64(raw)
        got = re.findall(r"(?:vless|trojan|ss|vmess|hysteria2|hy2)://[^\s\"'<>\\，,]+", txt)
        log(f"  ✔ {repo}/{path}: {len(got)} 条")
        for l in got:
            if l not in seen:
                seen.add(l)
                links.append(l)
    return links


# --------------------------------------------------------------------------- 解析成 sing-box outbound
def qs(u):
    return dict(up.parse_qsl(u.query))


def parse_links(links):
    out, meta = [], []

    def add(o, m):
        o["tag"] = f"t{len(out)}"
        out.append(o)
        meta.append({"tag": o["tag"], **m})

    for link in links:
        try:
            proto = link.split("://")[0]
            if proto == "vless":
                u = up.urlsplit(link)
                q = qs(u)
                sec, net = q.get("security", "none"), q.get("type", "tcp")
                o = {"type": "vless", "server": u.hostname, "server_port": u.port or 443,
                     "uuid": up.unquote(u.username or "")}
                if q.get("flow") == "xtls-rprx-vision":
                    o["flow"] = "xtls-rprx-vision"
                tls = {"enabled": sec in ("tls", "reality"),
                       "server_name": q.get("sni") or q.get("host") or u.hostname}
                if q.get("fp"):
                    tls["utls"] = {"enabled": True, "fingerprint": q["fp"]}
                if sec == "reality":
                    tls["reality"] = {"enabled": True, "public_key": q.get("pbk", ""),
                                      "short_id": q.get("sid", "")}
                if q.get("allowInsecure") == "1":
                    tls["insecure"] = True
                if tls["enabled"]:
                    o["tls"] = tls
                if net == "ws":
                    o["transport"] = {"type": "ws", "path": q.get("path", "/"),
                                      "headers": {"Host": q["host"]} if q.get("host") else {}}
                elif net == "grpc":
                    o["transport"] = {"type": "grpc", "service_name": q.get("serviceName", "")}
                add(o, {"proto": "vless", "link": link, "host": u.hostname,
                        "port": o["server_port"], "sni": q.get("sni", "")})
            elif proto == "trojan":
                u = up.urlsplit(link)
                q = qs(u)
                o = {"type": "trojan", "server": u.hostname, "server_port": u.port or 443,
                     "password": up.unquote(u.username or ""),
                     "tls": {"enabled": True, "server_name": q.get("sni") or u.hostname,
                             "insecure": q.get("allowInsecure", "0") in ("1", "true")}}
                add(o, {"proto": "trojan", "link": link, "host": u.hostname,
                        "port": o["server_port"], "sni": q.get("sni", "")})
            elif proto == "ss":
                u = up.urlsplit(link)
                if u.hostname is None and "@" not in link[5:]:
                    continue
                user = u.username or ""
                try:
                    dec = base64.b64decode(user + "==").decode()
                except Exception:  # noqa: BLE001
                    dec = up.unquote(user)
                if ":" not in dec:
                    continue
                method, pw = dec.split(":", 1)
                o = {"type": "shadowsocks", "server": u.hostname, "server_port": u.port,
                     "method": method, "password": pw}
                add(o, {"proto": "ss", "link": link, "host": u.hostname,
                        "port": u.port, "sni": ""})
            elif proto == "vmess":
                d = json.loads(base64.b64decode(link.split("://")[1] + "==").decode())
                admitted = str(d.get("add", "")).strip()
                if not admitted or not str(d.get("port", "")).strip().isdigit():
                    continue
                net = d.get("net", "tcp")
                o = {"type": "vmess", "server": admitted, "server_port": int(d["port"]),
                     "uuid": d["id"], "security": "auto",
                     "alter_id": int(d.get("aid", 0) or 0)}
                if str(d.get("tls", "")).lower() == "tls":
                    o["tls"] = {"enabled": True,
                                "server_name": d.get("sni") or d.get("host") or admitted,
                                "insecure": True}
                if net == "ws":
                    o["transport"] = {"type": "ws", "path": d.get("path", "/"),
                                      "headers": {"Host": d["host"]} if d.get("host") else {}}
                add(o, {"proto": "vmess", "link": link, "host": admitted,
                        "port": int(d["port"]), "sni": d.get("sni", "")})
        except Exception:  # noqa: BLE001
            continue
    return out, meta


# --------------------------------------------------------------------------- 实测
def tcp_ok(host, port, timeout=2.0):
    try:
        socket.create_connection((host, port), timeout=timeout).close()
        return True
    except Exception:  # noqa: BLE001
        return False


def probe(port, timeout=6):
    r = subprocess.run(
        ["curl", "-s", "-o", "/dev/null", "-m", str(timeout), "-x", f"http://127.0.0.1:{port}",
         "-w", "%{http_code}", "https://www.gstatic.com/generate_204"],
        capture_output=True, text=True)
    return r.stdout.strip()


def run_tests(out, meta, limit=None):
    meta_by_tag = {m["tag"]: m for m in meta}
    cand = [o for o in out if tcp_ok(o["server"], o["server_port"])]
    log(f"  TCP 可达 {len(cand)}/{len(out)}")
    if limit:
        cand = cand[:limit]
    if not cand:
        return []
    tags = [o["tag"] for o in cand]
    by_tag = {o["tag"]: o for o in cand}
    test_port, test_api = test_ports()
    secret = api_secret()
    cfg = {
        "log": {"level": "error"},
        "dns": {"servers": [{"type": "local", "tag": "local"}]},
        "inbounds": [{"type": "mixed", "listen": "127.0.0.1", "listen_port": test_port}],
        "outbounds": ([{"type": "selector", "tag": "proxy", "outbounds": tags, "default": tags[0]}]
                      + [by_tag[t] for t in tags] + [{"type": "direct", "tag": "direct"}]),
        "route": {"final": "proxy", "default_domain_resolver": {"server": "local"}},
        "experimental": {"clash_api": {"external_controller": f"127.0.0.1:{test_api}",
                                       "secret": secret}},
    }
    tmp = "/tmp/refresh-free-nodes.json"
    # 临时配置里有节点密码/uuid 明文：0600 写入，用完删掉
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        os.write(fd, json.dumps(cfg, ensure_ascii=False).encode())
    finally:
        os.close(fd)
    proc = subprocess.Popen([SB, "run", "-c", tmp], stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL)
    if not wait_port(test_port):
        proc.kill()
        try:
            os.unlink(tmp)
        except OSError:
            pass
        log(f"  临时内核没起来（端口 {test_port} 无响应），本轮跳过实测")
        return []
    ok = []

    def select(tag):
        req = urllib.request.Request(
            f"http://127.0.0.1:{test_api}/proxies/proxy",
            data=json.dumps({"name": tag}).encode(),
            headers={"Content-Type": "application/json",
                     "Authorization": f"Bearer {secret}"}, method="PUT")
        try:
            urllib.request.urlopen(req, timeout=4).read()
            return True
        except Exception:  # noqa: BLE001
            return False

    try:
        for i, tag in enumerate(tags):
            if not select(tag):
                continue
            if probe(test_port) != "204":
                continue
            if probe(test_port) != "204":  # 二次确认，过滤偶发
                continue
            g = subprocess.run(
                ["curl", "-s", "-o", "/dev/null", "-m", "8", "-x", f"http://127.0.0.1:{test_port}",
                 "-w", "%{http_code}", "https://www.google.com/generate_204"],
                capture_output=True, text=True).stdout.strip()
            m = meta_by_tag[tag]
            log(f"  ✅ {tag} {m['proto']:8s} {m['host']}:{m['port']} google={g}")
            ok.append(meta_by_tag[tag])
    finally:
        proc.kill()
        try:
            os.unlink(tmp)      # 里面是节点凭据，别留在 /tmp
        except OSError:
            pass
    return ok


# --------------------------------------------------------------------------- 写回
def build_nodes(works, d):
    """把可用节点转成 nodes.json 格式，返回替换后的免费节点列表。"""
    make = []
    for i, m in enumerate(works):
        link = m["link"]
        proto = m["proto"]
        name = f"free-{proto}-{i+1}"
        entry = {"name": name, "type": None, "server": m["host"], "port": m["port"],
                 "remark": f"免费节点刷新 @ {time.strftime('%Y-%m-%d %H:%M')}"}
        u = up.urlsplit(link)
        if proto == "ss":
            user = u.username or ""
            try:
                dec = base64.b64decode(user + "==").decode()
            except Exception:  # noqa: BLE001
                dec = up.unquote(user)
            method, pw = dec.split(":", 1)
            entry.update(type="shadowsocks", method=method, password=pw)
        elif proto == "vless":
            q = qs(u)
            entry.update(type="vless", uuid=up.unquote(u.username or ""))
            if q.get("flow") == "xtls-rprx-vision":
                entry["flow"] = "xtls-rprx-vision"
            if q.get("security") == "reality":
                entry.update(fingerprint=q.get("fp", "chrome"),
                             public_key=q.get("pbk", ""), short_id=q.get("sid", ""),
                             sni=q.get("sni", ""), insecure=False)
            else:
                entry.update(sni=q.get("sni", ""), insecure=True)
            if q.get("type") == "ws":
                entry["transport"] = "ws"
                entry["path"] = q.get("path", "/")
        elif proto == "trojan":
            entry.update(type="trojan", password=up.unquote(u.username or ""),
                         sni=qs(u).get("sni", ""), insecure=True)
        elif proto == "vmess":
            d2 = json.loads(base64.b64decode(link.split("://")[1] + "==").decode())
            entry.update(type="vmess", uuid=d2["id"], security="auto",
                         alter_id=int(d2.get("aid", 0) or 0),
                         sni=d2.get("sni", ""),
                         insecure=str(d2.get("tls", "")).lower() == "tls")
            if d2.get("net") == "tcp":
                entry["tls"] = bool(entry.pop("insecure"))
                entry["insecure"] = True
        else:
            continue
        make.append(entry)
    keep = [n for n in d["nodes"] if not n["name"].startswith("free-")]
    d["nodes"] = keep + make
    if make and not any(n["name"] == d.get("active") for n in d["nodes"]):
        d["active"] = make[0]["name"]
    return make


def write_free_files(works):
    os.makedirs(FREE_DIR, exist_ok=True)
    links = [m["link"] for m in works]
    open(os.path.join(FREE_DIR, "nodes.txt"), "w").write("\n".join(links) + "\n")
    b64 = base64.b64encode(("\n".join(links) + "\n").encode()).decode()
    open(os.path.join(FREE_DIR, "subscription.txt"), "w").write(b64 + "\n")
    subprocess.run(["pbcopy"], input=b64.encode(), check=False)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--limit", type=int, default=None)
    ap.add_argument("--no-restart", action="store_true")
    a = ap.parse_args()

    log("[1/4] 抓取免费节点列表（GitHub API）")
    links = grab()
    log(f"     合计去重 {len(links)} 条")
    log("[2/4] 解析为 sing-box 配置")
    out, meta = parse_links(links)
    log(f"     可解析 {len(out)} 条")
    log("[3/4] 实测（TCP 快筛 → 204 + Google 双重确认）")
    works = run_tests(out, meta, a.limit)
    log(f"     ✅ 可用 {len(works)} 个")
    if not works:
        log("没有可用节点，保持现状不动。")
        return 1
    write_free_files(works)
    log(f"     已写 {FREE_DIR}/nodes.txt 与 subscription.txt（内容已放剪贴板）")
    if a.dry_run:
        for w in works:
            log(f"       {w['proto']:8s} {w['host']}:{w['port']}")
        return 0
    log("[4/4] 写回 nodes.json")
    d = json.load(open(NODES))
    old_active = d.get("active")
    make = build_nodes(works, d)
    json.dump(d, open(NODES, "w"), ensure_ascii=False, indent=1)
    log(f"     写入 {len(make)} 个 free-* 节点，active={d['active']}（原 {old_active}）")
    if not a.no_restart:
        log("     重启 proxyctl ……")
        subprocess.run([os.path.join(HERE, "proxyctl"), "restart"], check=False)
    return 0


if __name__ == "__main__":
    sys.exit(main())
