#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""proxyctl 订阅子命令实现（被 proxyctl 的 cmd_sub 以 ctx=proxyctl 模块调用）。

设计
  - 拉取：curl 直连，失败自动改走本机代理（有些订阅站需要代理才通）
  - 解析：base64 URI 列表 / 明文 URI 列表 / Clash YAML（有 PyYAML 就用，没有就走内置最小解析器）
  - 实测：临时 sing-box 实例（端口按 pid 派生，见 test_ports()）逐个切 selector 打 204，双次确认
  - 落库：按延迟排序，写成 <订阅名>-01… 节点，source 标记 sub:<name>，便于整组替换
"""
from __future__ import annotations

import json
import math
import os
import re
import socket
import subprocess
import sys
import time
import urllib.parse
from pathlib import Path

SUB_UA = "v2rayN/7.14.5"


def test_ports():
    """临时内核用的端口，按 pid 派生。

    以前写死 11908/11913：同时跑两个 `proxyctl sub update` 会有一个抢不到端口，
    临时内核起不来，实测全部失败，看起来像"订阅节点全挂"。
    """
    # 20000-24000 之间，避开 macOS 临时端口段(49152+)与常用服务端口
    base = 20000 + (os.getpid() % 2000) * 2
    return base, base + 1


def wait_port(port, timeout=8.0):
    """等临时内核的端口真的能连上。

    以前是固定 time.sleep(2.5)：机器忙的时候内核还没 bind，后面的探测全 401/连不上，
    于是好节点被误判成坏节点。
    """
    deadline = time.time() + timeout
    while time.time() < deadline:
        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            s.settimeout(0.3)
            if s.connect_ex(("127.0.0.1", port)) == 0:
                return True
        time.sleep(0.1)
    return False


# --------------------------------------------------------------------------- 存储
def _subs_path(ctx):
    return Path(ctx.ROOT) / "subs.json"


def load_subs(ctx):
    p = _subs_path(ctx)
    if not p.exists():
        return {"subscriptions": []}
    try:
        d = json.loads(p.read_text(encoding="utf-8"))
    except (OSError, ValueError) as e:
        # 以前这里静默返回 {}：下一次 save 就把订阅全量覆盖成空，用户的订阅
        # 与节点来源标记一起消失。损坏时先留档再报错，绝不"看起来正常地清空"。
        bak = p.with_name(f"{p.name}.corrupt-{int(time.time())}")
        try:
            p.replace(bak)
        except OSError:
            bak = p
        ctx.die(f"订阅文件损坏：{p}\n  原因：{e}\n  已留档到：{bak}\n"
                "  修好后重试，或删掉该文件重新 sub add")
    if not isinstance(d, dict):
        ctx.die(f"订阅文件格式不对（顶层不是对象）：{p}")
    d.setdefault("subscriptions", [])
    return d


def save_subs(ctx, d):
    """原子写 + 0600。订阅 URL 里常有 token，不能让它在 0644 下裸奔。"""
    p = _subs_path(ctx)
    tmp = p.with_name(f".{p.name}.{os.getpid()}.tmp")
    text = json.dumps(d, ensure_ascii=False, indent=2) + "\n"
    fd = os.open(str(tmp), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            f.write(text)
            f.flush()
            os.fsync(f.fileno())
        os.replace(tmp, p)
    finally:
        try:
            tmp.unlink()
        except OSError:
            pass


def sub_entry(ctx, name):
    for s in load_subs(ctx)["subscriptions"]:
        if s["name"] == name:
            return s
    return None


# --------------------------------------------------------------------------- 拉取与解析
def _uri_lib(ctx):
    """URI 解析器：与 proxyctl 同目录的 urilib.py。"""
    root = str(Path(__file__).resolve().parent)   # 代码目录，不是数据目录
    if root not in sys.path:
        sys.path.insert(0, root)
    import urilib
    return urilib


def fetch_sub(ctx, url, ua=None, timeout=40):
    ua = ua or SUB_UA
    if not re.match(r"^[a-zA-Z][a-zA-Z0-9+.-]*://", url):
        local = os.path.expanduser(url[7:] if url.startswith("file://") else url)
        if os.path.exists(local):
            return Path(local).read_text(encoding="utf-8", errors="replace")
    attempts = [["curl", "-sSL", "--compressed", "-m", str(timeout), "-A", ua, url]]
    try:
        attempts.append(["curl", "-sSL", "--compressed", "-m", str(timeout), "-A", ua,
                         "-x", f"http://127.0.0.1:{ctx.eff_port()}", url])
    except Exception:  # noqa: BLE001
        pass
    err = ""
    for cmd in attempts:
        rc, o = ctx.sh(cmd, timeout=timeout + 10)
        body = (o or "").strip()
        if rc == 0 and body and not body.startswith("{") and not body.startswith("<!"):
            return o
        err = body
    ctx.die(f"订阅拉取失败：{err[:300]}")


def _yaml_scalar(s):
    """把 YAML 标量文本转成 Python 值（够 Clash 订阅用就行）。"""
    s = s.strip()
    if not s:
        return ""
    # 去掉行尾注释：只在引号外且前面有空格时才算注释
    if s[0] in "\"'":
        q = s[0]
        end = s.rfind(q)
        if end > 0:
            inner = s[1:end]
            if q == '"':
                inner = inner.replace('\\"', '"').replace("\\n", "\n").replace("\\\\", "\\")
            return inner
    if s in ("null", "~", "Null", "NULL"):
        return None
    if s in ("true", "True", "TRUE", "yes", "Yes", "on", "On"):
        return True
    if s in ("false", "False", "FALSE", "no", "No", "off", "Off"):
        return False
    if s.startswith("[") and s.endswith("]"):
        inner = s[1:-1].strip()
        return [_yaml_scalar(x) for x in inner.split(",")] if inner else []
    if s.startswith("{") and s.endswith("}"):
        inner = s[1:-1].strip()
        out = {}
        for part in inner.split(","):
            if ":" in part:
                k, v = part.split(":", 1)
                out[_yaml_scalar(k)] = _yaml_scalar(v)
        return out
    try:
        return int(s)
    except ValueError:
        pass
    try:
        return float(s)
    except ValueError:
        pass
    return s


def _strip_yaml_comment(line):
    """去掉 YAML 行尾注释，但保留引号里的 #。"""
    in_s = in_d = False
    for i, ch in enumerate(line):
        if ch == "'" and not in_d:
            in_s = not in_s
        elif ch == '"' and not in_s:
            in_d = not in_d
        elif ch == "#" and not in_s and not in_d:
            if i == 0 or line[i - 1] in " \t":
                return line[:i]
    return line


def mini_yaml_load(text):
    """一个够用的 YAML 子集解析器（PyYAML 缺失时的兜底）。

    支持：嵌套映射、`- ` 列表、列表项是映射、引号标量、布尔/整数/浮点、
    `[a, b]` 与 `{k: v}` 行内集合、`#` 注释。不支持锚点/多行标量/多文档，
    Clash 订阅里基本用不到这些。
    """
    lines = []
    for raw in text.splitlines():
        line = _strip_yaml_comment(raw.replace("\t", "  ")).rstrip()
        if not line.strip():
            continue
        lines.append((len(line) - len(line.lstrip(" ")), line.strip()))
    pos = 0

    def parse_block(indent):
        nonlocal pos
        # 判断这一层是列表还是映射
        if pos >= len(lines):
            return None
        is_list = lines[pos][1].startswith("- ") or lines[pos][1] == "-"
        container = [] if is_list else {}
        while pos < len(lines):
            ind, content = lines[pos]
            if ind < indent:
                break
            if ind > indent:
                # 缩进比预期深：交给上一层递归处理（理论上不该到这）
                break
            if is_list:
                if not (content.startswith("- ") or content == "-"):
                    break
                rest = content[1:].strip()
                pos += 1
                if not rest:
                    # `-` 后面换行接嵌套块
                    child = parse_block(lines[pos][0]) if pos < len(lines) and lines[pos][0] > ind else None
                    container.append(child)
                    continue
                if ":" in rest and not rest.startswith(("'", '"', "[", "{")):
                    # 列表项本身是个映射：`- name: x`
                    key, _, val = rest.partition(":")
                    item = {}
                    item[_yaml_scalar(key)] = _yaml_scalar(val)
                    # 后续同缩进的键值属于同一个列表项
                    child_indent = lines[pos][0] if pos < len(lines) and lines[pos][0] > ind else None
                    if child_indent is not None:
                        sub = parse_block(child_indent)
                        if isinstance(sub, dict):
                            item.update(sub)
                    container.append(item)
                else:
                    container.append(_yaml_scalar(rest))
            else:
                if ":" not in content:
                    pos += 1
                    continue
                key, _, val = content.partition(":")
                k = _yaml_scalar(key)
                val = val.strip()
                pos += 1
                if val:
                    container[k] = _yaml_scalar(val)
                else:
                    # 值在下一行（更深缩进）或为空
                    if pos < len(lines) and lines[pos][0] > ind:
                        container[k] = parse_block(lines[pos][0])
                    else:
                        container[k] = None
        return container

    if not lines:
        return {}
    return parse_block(lines[0][0])


def clash_to_outbounds(ctx, text):
    try:
        import yaml
        doc = yaml.safe_load(text) or {}
    except ImportError:
        # 没装 PyYAML 也不 die：走内置最小解析器（README 承诺零第三方依赖）
        try:
            doc = mini_yaml_load(text) or {}
        except Exception as e:  # noqa: BLE001
            ctx.die(f"解析 Clash YAML 失败：{e}（可 pip3 install pyyaml 用更完整的解析器）")
    except Exception as e:  # noqa: BLE001
        ctx.die(f"Clash YAML 语法错误：{e}")
    proxies = doc.get("proxies") or []
    out, meta = [], []

    def add(o, m):
        o["tag"] = f"t{len(out)}"
        out.append(o)
        meta.append(dict(m, tag=o["tag"]))

    for p in proxies:
        try:
            t = str(p.get("type", "")).lower()
            host, port = p.get("server"), int(p.get("port", 0) or 0)
            if not host or not port:
                continue
            sni = p.get("servername") or p.get("sni") or ""
            ws = p.get("ws-opts") or {}
            grpc = p.get("grpc-opts") or {}
            insecure = bool(p.get("skip-cert-verify"))
            if t == "ss":
                o = {"type": "shadowsocks", "server": host, "server_port": port,
                     "method": p.get("cipher"), "password": str(p.get("password", ""))}
            elif t == "vmess":
                o = {"type": "vmess", "server": host, "server_port": port,
                     "uuid": p.get("uuid"), "security": p.get("cipher", "auto"),
                     "alter_id": int(p.get("alterId", 0) or 0)}
                if p.get("tls"):
                    o["tls"] = {"enabled": True, "server_name": sni or host,
                                "insecure": insecure}
                if p.get("network") == "ws":
                    hdr = (ws.get("headers") or {}).get("Host")
                    o["transport"] = {"type": "ws", "path": ws.get("path", "/"),
                                      "headers": {"Host": hdr} if hdr else {}}
            elif t == "vless":
                o = {"type": "vless", "server": host, "server_port": port,
                     "uuid": p.get("uuid")}
                if p.get("flow") == "xtls-rprx-vision":
                    o["flow"] = "xtls-rprx-vision"
                ro = p.get("reality-opts") or {}
                tls = {"enabled": True, "server_name": sni or host}
                if p.get("client-fingerprint"):
                    tls["utls"] = {"enabled": True, "fingerprint": p["client-fingerprint"]}
                if ro.get("public-key"):
                    tls["reality"] = {"enabled": True,
                                      "public_key": str(ro.get("public-key", "")),
                                      "short_id": str(ro.get("short-id", ""))}
                if insecure:
                    tls["insecure"] = True
                o["tls"] = tls
                if p.get("network") == "ws":
                    o["transport"] = {"type": "ws", "path": ws.get("path", "/")}
                elif p.get("network") == "grpc":
                    o["transport"] = {"type": "grpc",
                                      "service_name": grpc.get("grpc-service-name", "")}
            elif t == "trojan":
                o = {"type": "trojan", "server": host, "server_port": port,
                     "password": str(p.get("password", "")),
                     "tls": {"enabled": True, "server_name": sni or host,
                             "insecure": insecure}}
                if ws.get("path"):
                    o["transport"] = {"type": "ws", "path": ws.get("path", "/")}
            elif t in ("hysteria2", "hy2"):
                o = {"type": "hysteria2", "server": host, "server_port": port,
                     "password": str(p.get("password") or p.get("auth") or ""),
                     "tls": {"enabled": True, "server_name": sni or host,
                             "insecure": insecure}}
                if p.get("obfs") and p.get("obfs-password"):
                    o["obfs"] = {"type": p["obfs"], "password": p["obfs-password"]}
            elif t == "tuic":
                o = {"type": "tuic", "server": host, "server_port": port,
                     "uuid": p.get("uuid"), "password": str(p.get("password", "")),
                     "tls": {"enabled": True, "server_name": sni or host,
                             "insecure": insecure}}
            else:
                continue
            add(o, {"proto": t, "link": "", "host": host, "port": port, "sni": sni,
                    "name": p.get("name", "")})
        except Exception:  # noqa: BLE001
            continue
    return out, meta


def sub_parse(ctx, text):
    lib = _uri_lib(ctx)
    txt = lib.maybe_b64(text)
    if re.search(r"(?m)^\s*proxies\s*:", txt):
        return clash_to_outbounds(ctx, txt)
    pat = r"(?:vless|vmess|trojan|ss|hysteria2|hy2|tuic)://[^\s\"'<>\\，,]+"
    links = list(dict.fromkeys(re.findall(pat, txt)))
    if not links:
        return [], []
    extra = [l for l in links if l.split("://", 1)[0].lower() in ("hysteria2", "hy2", "tuic")]
    rest = [l for l in links if l not in extra]
    out, meta = lib.parse_links(rest) if rest else ([], [])
    o2, m2 = parse_extra_uri(extra, start_tag=len(out))
    return out + o2, meta + m2


def dedupe_nodes(out, meta):
    seen, ro, rm = set(), [], []
    for o, m in zip(out, meta):
        key = json.dumps({k: v for k, v in o.items() if k != "tag"}, sort_keys=True)
        if key in seen:
            continue
        seen.add(key)
        ro.append(o)
        rm.append(m)
    return ro, rm


# --------------------------------------------------------------------------- 实测
def to_flat_node(o):
    """把 sing-box 风格的 outbound 压成 nodes.json 的扁平 schema。"""
    t = o.get("type")
    port = int(o.get("server_port") or o.get("port") or 0)
    n = {"type": t, "server": o.get("server"), "port": port}
    tls = o.get("tls") or {}
    tr = o.get("transport") or {}
    if t == "shadowsocks":
        n["method"] = o.get("method")
        n["password"] = o.get("password", "")
    elif t == "vless":
        n["uuid"] = o.get("uuid")
        if o.get("flow"):
            n["flow"] = o["flow"]
        if tls.get("server_name"):
            n["sni"] = tls["server_name"]
        if tls.get("insecure"):
            n["insecure"] = True
        fp = (tls.get("utls") or {}).get("fingerprint")
        if fp:
            n["fingerprint"] = fp
        rl = tls.get("reality") or {}
        if rl.get("public_key"):
            n["public_key"] = rl["public_key"]
            n["short_id"] = rl.get("short_id", "")
        if tr.get("type") == "ws":
            n["transport"] = "ws"
            n["path"] = tr.get("path") or "/"
            host = (tr.get("headers") or {}).get("Host")
            if host:
                n["sni"] = host
        elif tr.get("type") == "grpc":
            n["transport"] = "grpc"
            n["path"] = tr.get("service_name") or ""
    elif t == "vmess":
        n["uuid"] = o.get("uuid")
        n["security"] = o.get("security", "auto")
        n["alter_id"] = int(o.get("alter_id") or 0)
        if tls.get("enabled"):
            n["tls"] = True
        if tls.get("server_name"):
            n["sni"] = tls["server_name"]
        if tls.get("insecure"):
            n["insecure"] = True
        if tr.get("type") == "ws":
            n["transport"] = "ws"
            n["path"] = tr.get("path") or "/"
    elif t == "trojan":
        n["password"] = o.get("password", "")
        if tls.get("server_name"):
            n["sni"] = tls["server_name"]
        if tls.get("insecure"):
            n["insecure"] = True
        if tr.get("type") == "ws":
            n["transport"] = "ws"
            n["path"] = tr.get("path") or "/"
    elif t == "hysteria2":
        n["password"] = o.get("password", "")
        if tls.get("server_name"):
            n["sni"] = tls["server_name"]
        if tls.get("insecure"):
            n["insecure"] = True
        ob = o.get("obfs")
        if isinstance(ob, dict) and ob.get("type"):
            n["obfs"] = ob["type"]
            n["obfs_password"] = ob.get("password", "")
    elif t == "tuic":
        n["uuid"] = o.get("uuid")
        n["password"] = o.get("password", "")
        if tls.get("server_name"):
            n["sni"] = tls["server_name"]
        if tls.get("insecure"):
            n["insecure"] = True
    return n


def parse_extra_uri(links, start_tag=0):
    """hysteria2 / tuic 的 URI 解析（urilib.parse_links 之外的两种）。"""
    out, meta = [], []
    for link in links:
        try:
            proto = link.split("://", 1)[0].lower()
            u = urllib.parse.urlsplit(link)
            q = dict(urllib.parse.parse_qsl(u.query))
            if proto in ("hysteria2", "hy2"):
                auth = urllib.parse.unquote(u.username or "")
                if u.password:
                    auth = f"{auth}:{urllib.parse.unquote(u.password)}"
                o = {"type": "hysteria2", "server": u.hostname,
                     "server_port": u.port or 443, "password": auth,
                     "tls": {"enabled": True,
                             "server_name": q.get("sni") or q.get("peer") or u.hostname,
                             "insecure": str(q.get("insecure", "0")) in ("1", "true", "True")}}
                if q.get("obfs"):
                    o["obfs"] = {"type": q["obfs"],
                                 "password": q.get("obfs-password", "")}
            elif proto == "tuic":
                o = {"type": "tuic", "server": u.hostname, "server_port": u.port or 443,
                     "uuid": urllib.parse.unquote(u.username or ""),
                     "password": urllib.parse.unquote(u.password or ""),
                     "tls": {"enabled": True,
                             "server_name": q.get("sni") or u.hostname,
                             "insecure": str(q.get("insecure", "0")) in ("1", "true", "True"),
                             "alpn": (q.get("alpn") or "h3").split(",")}}
            else:
                continue
            o["tag"] = f"t{start_tag + len(out)}"
            out.append(o)
            meta.append({"tag": o["tag"], "proto": o["type"], "link": link,
                         "host": u.hostname, "port": o["server_port"],
                         "sni": q.get("sni", "")})
        except Exception:  # noqa: BLE001
            continue
    return out, meta


def tcp_ok(host, port, timeout=2.0):
    try:
        socket.create_connection((host, int(port)), timeout=timeout).close()
        return True
    except Exception:  # noqa: BLE001
        return False


def probe_once(ctx, port, timeout=8):
    rc, o = ctx.sh(["curl", "-s", "-o", "/dev/null", "-m", str(timeout),
                    "-x", f"http://127.0.0.1:{port}", "-w", "%{http_code} %{time_total}",
                    "https://www.gstatic.com/generate_204"], timeout=timeout + 4)
    if rc != 0:
        return False, 0.0
    parts = (o or "").strip().split()
    if len(parts) == 2 and parts[0] == "204":
        try:
            return True, float(parts[1])
        except ValueError:
            return True, 0.0
    return False, 0.0


def probe_outbounds(ctx, out, meta, limit=None, timeout=8):
    by_tag = {o["tag"]: o for o in out}
    cand = [(o, m) for o, m in zip(out, meta)
            if tcp_ok(o["server"], o["server_port"])]
    reached = len(cand)
    if limit:
        cand = cand[:limit]
    if not cand:
        return [], 0
    tags = [m["tag"] for _o, m in cand]
    test_port, test_api = test_ports()
    # 临时实例的 clash api 必须带 secret：主配置已经设了 secret，
    # ctx.api_put() 默认会读同一个 secret 文件加 Authorization 头，这里保持一致。
    secret = ctx.api_secret()
    cfg = {
        "log": {"level": "error"},
        "dns": {"servers": [{"type": "local", "tag": "local"}]},
        "inbounds": [{"type": "mixed", "listen": "127.0.0.1", "listen_port": test_port}],
        "outbounds": ([{"type": "selector", "tag": "proxy", "outbounds": tags,
                        "default": tags[0]}]
                      + [by_tag[t] for t in tags]
                      + [{"type": "direct", "tag": "direct"}]),
        "route": {"final": "proxy", "default_domain_resolver": {"server": "local"}},
        "experimental": {"clash_api": {"external_controller": f"127.0.0.1:{test_api}",
                                       "secret": secret}},
    }
    tmp = Path(ctx.RUNTIME) / "sub-test.json"
    ctx.secure_write(tmp, json.dumps(cfg, ensure_ascii=False), 0o600)  # 含节点凭据
    proc = subprocess.Popen([str(ctx.core_path()), "run", "-c", str(tmp)],
                            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    if not wait_port(test_port):
        proc.kill()
        try:
            tmp.unlink()
        except OSError:
            pass
        ctx.warn(f"临时内核没起来（端口 {test_port} 无响应），本次跳过实测")
        return [], reached
    results = []
    try:
        for o, m in cand:
            try:
                ctx.api_put("/proxies/proxy", {"name": m["tag"]},
                            api_port=test_api, timeout=5)
            except Exception:  # noqa: BLE001
                continue
            good, t1 = probe_once(ctx, test_port, timeout)
            if not good:
                continue
            good2, t2 = probe_once(ctx, test_port, timeout)
            if not good2:
                continue
            results.append((m, o, max(1, int(math.floor(min(t1, t2) * 1000)))))
    finally:
        proc.kill()
        try:
            tmp.unlink()
        except OSError:
            pass
    results.sort(key=lambda x: x[2])
    return results, reached


# --------------------------------------------------------------------------- 落库
def apply_sub_nodes(ctx, cfg, name, results, limit):
    prefix = f"sub:{name}"
    cfg["nodes"] = [n for n in cfg["nodes"] if n.get("source") != prefix]
    used = {n["name"] for n in cfg["nodes"]}
    new = []
    for i, (m, o, ms) in enumerate(results[:limit], 1):
        node = to_flat_node(o)
        base = f"{name}-{i:02d}"
        nm, j = base, 1
        while nm in used:
            j += 1
            nm = f"{base}x{j}"
        used.add(nm)
        node["name"] = nm
        node["remark"] = f"{m['proto']} {m['host']}:{m['port']}  {ms}ms"
        node["source"] = prefix
        node["latency"] = ms
        if m.get("link"):
            node["link"] = m["link"]
        new.append(node)
    cfg["nodes"].extend(new)
    return new


def _restart_now(ctx, active=None):
    # TUN 模式下内核是 root 起的，普通用户 stop_core 必失败并 die。
    # 但配置此时已写进 nodes.json：硬重启只会让调用方误判失败。返回 False 表示"下次 sudo 生效"。
    cfg = ctx.load_cfg()
    if ctx.tun_configured(cfg) and os.geteuid() != 0:
        return False
    ctx.stop_core(quiet=True)
    ctx.sysproxy_off(quiet=True)
    time.sleep(0.4)
    import argparse
    ns = argparse.Namespace(port=None, api_port=None, node=active, tun=False,
                            sysproxy=False, no_sysproxy=False, no_test=True)
    ctx.cmd_up(ns)
    return True


# --------------------------------------------------------------------------- 入口
def main(args, ctx):
    act = getattr(args, "sub_cmd", None)
    if act == "add":
        return _add(args, ctx)
    if act == "list":
        return _list(ctx)
    if act == "show":
        return _show(args, ctx)
    if act == "rm":
        return _rm(args, ctx)
    if act == "update":
        return _update(args, ctx)
    ctx.die("未知的 sub 动作")


def _add(args, ctx):
    d = load_subs(ctx)
    url = args.url
    name = args.name
    if not name:
        if re.match(r"^https?://", url):
            name = urllib.parse.urlsplit(url).hostname or "sub"
        else:
            name = Path(url).stem or "sub"
    name = re.sub(r"[^0-9A-Za-z._-]+", "-", name).strip("-")[:24] or "sub"
    if any(s["name"] == name for s in d["subscriptions"]):
        ctx.die(f"订阅名已存在：{name}（用 --name 换个名字）")
    d["subscriptions"].append({
        "name": name, "url": url, "ua": args.ua or SUB_UA,
        "interval_hours": max(1, int(args.interval)),
        "added_at": time.strftime("%Y-%m-%d %H:%M"),
        "last_update": 0, "last_ok": 0, "last_total": 0,
    })
    save_subs(ctx, d)
    ctx.ok(f"已添加订阅：{name}")
    ctx.out(f"  {ctx.C_DIM}{url}{ctx.C_R}")
    if args.no_update:
        ctx.out(f"  跳过首次更新；之后跑：proxyctl sub update {name}")
        return
    ns = type(args)(url=url, name=name, sub_cmd="update", all=False,
                    limit=max(1, int(getattr(args, "limit", 12) or 12)),
                    no_restart=False, quiet=False)
    return _update(ns, ctx)


def _list(ctx):
    subs = load_subs(ctx)["subscriptions"]
    if not subs:
        ctx.out("还没有订阅。添加：proxyctl sub add <订阅URL> --name 机场名")
        return
    ctx.out(f"订阅（{len(subs)} 个）：")
    for s in subs:
        last = (time.strftime("%m-%d %H:%M", time.localtime(s["last_update"]))
                if s.get("last_update") else "从未")
        ctx.out(f"  {ctx.C_OK}{s['name']:<14}{ctx.C_R} 每 {s.get('interval_hours', 24)}h  "
                f"上次 {last}  可用 {s.get('last_ok', 0)}/{s.get('last_total', 0)}")
        ctx.out(f"    {ctx.C_DIM}{s['url']}{ctx.C_R}")


def _show(args, ctx):
    cfg = ctx.load_cfg()
    nodes = [n for n in cfg["nodes"] if n.get("source") == f"sub:{args.name}"]
    if not nodes:
        ctx.out(f"订阅 {args.name} 还没有节点（proxyctl sub update {args.name}）")
        return
    ctx.out(f"订阅 {args.name} 的节点（{len(nodes)} 个，按延迟排序）：")
    for n in nodes:
        mark = "▶" if cfg.get("active") == n["name"] else " "
        ctx.out(f" {mark} {n['name']:<16}{str(n.get('latency', '-')):>5}ms  {n.get('remark', '')}")


def _rm(args, ctx):
    d = load_subs(ctx)
    if not any(s["name"] == args.name for s in d["subscriptions"]):
        ctx.die(f"没有订阅 {args.name}")
    if not args.yes:
        ctx.die(f"确认删除订阅 {args.name} 及其节点？加 --yes")
    d["subscriptions"] = [s for s in d["subscriptions"] if s["name"] != args.name]
    save_subs(ctx, d)
    cfg = ctx.load_cfg()
    cfg["nodes"] = [n for n in cfg["nodes"] if n.get("source") != f"sub:{args.name}"]
    if cfg.get("active") and not ctx.node_by_name(cfg, cfg["active"]):
        left = ctx.enabled_nodes(cfg)
        cfg["active"] = left[0]["name"] if left else ""
    ctx.save_cfg(cfg)
    ctx.ok(f"已删除订阅 {args.name}（节点已移除）")
    if ctx.running_pid() and cfg.get("active"):
        if _restart_now(ctx, cfg["active"]):
            ctx.ok(f"已重启，当前节点 {cfg['active']}")
        else:
            ctx.warn("TUN 模式无法热重启：配置已保存，下次 sudo proxyctl up --tun 生效")


def _update(args, ctx):
    d = load_subs(ctx)
    if getattr(args, "all", False):
        targets = list(d["subscriptions"])
    elif getattr(args, "name", None):
        targets = [s for s in d["subscriptions"] if s["name"] == args.name]
    else:
        ctx.die("指定订阅名，或用 --all")
    if not targets:
        ctx.die("订阅不存在（proxyctl sub list）")
    quiet = getattr(args, "quiet", False)
    cfg = ctx.load_cfg()
    limit = getattr(args, "limit", None) or 12
    fastest, changed = None, False

    for s in targets:
        if not quiet:
            ctx.out(f"\n▶ 更新订阅 {s['name']} …")
        raw = fetch_sub(ctx, s["url"], s.get("ua"))
        outb, meta = sub_parse(ctx, raw)
        outb, meta = dedupe_nodes(outb, meta)
        if not outb:
            ctx.warn(f"  {s['name']}: 解析出 0 个节点（格式不支持？）")
            s["last_update"] = int(time.time())
            save_subs(ctx, d)
            continue
        if not quiet:
            ctx.out(f"  解析 {len(outb)} 个节点 → TCP 快筛 + 真实探测（约 {min(len(outb), limit * 2)} 个）…")
        results, reached = probe_outbounds(ctx, outb, meta, limit=limit)
        s["last_update"] = int(time.time())
        s["last_total"] = len(outb)
        s["last_ok"] = len(results)
        save_subs(ctx, d)
        if not results:
            ctx.warn(f"  {s['name']}: 0 可用（TCP 可达 {reached} 个，均未通过探测）")
            continue
        new = apply_sub_nodes(ctx, cfg, s["name"], results, limit)
        changed = True
        if fastest is None:
            fastest = new[0]["name"]
        if not quiet:
            ctx.ok(f"  {s['name']}: 可用 {len(results)}/{len(outb)}，写入 {len(new)} 个")
            for n in new[:5]:
                ctx.out(f"    {n['name']:<16}{n['latency']:>5}ms  {n['remark']}")
            if len(new) > 5:
                ctx.out(f"    {ctx.C_DIM}… 其余 {len(new) - 5} 个：proxyctl sub show {s['name']}{ctx.C_R}")

    if not changed:
        save_subs(ctx, d)
        ctx.warn("本次没有可用节点写入，nodes.json 未改动")
        return

    enabled = {n["name"] for n in cfg["nodes"] if not n.get("disabled")}
    if cfg.get("active") not in enabled:
        cfg["active"] = fastest or (next(iter(enabled)) if enabled else "")
        if not quiet:
            ctx.warn(f"原节点已不在可用列表 → 切到 {cfg['active']}")
    ctx.save_cfg(cfg)
    ctx.write_config(cfg)
    rc, o = ctx.check_config(cfg)
    if not rc:
        ctx.die(f"配置校验失败：\n{o}")
    if not quiet:
        ctx.ok("配置已生成并通过 sing-box check")
    if getattr(args, "no_restart", False):
        ctx.warn("nodes.json 已更新；重启后生效（proxyctl restart）")
        return
    if not ctx.running_pid():
        ctx.warn("内核未运行：proxyctl up 后新节点生效")
        return
    if not _restart_now(ctx, cfg["active"]):
        ctx.warn("TUN 模式内核由 root 运行，无法热重启：配置已保存，下次 sudo proxyctl up --tun 生效")
        return
    dsel = ctx.delay_test(cfg["active"])
    if dsel:
        ctx.ok(f"已重启，当前节点 {cfg['active']} 延迟 {dsel} ms")
    else:
        ctx.warn(f"已重启，但 {cfg['active']} 延迟测试失败（看 proxyctl log）")
