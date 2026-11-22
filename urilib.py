#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""分享链接 → sing-box outbound 的解析器（订阅 / 导入共用）。

分享链接解析是 `proxyctl sub update` 与 `proxyctl import` 共用的基础能力，
单独成模块便于测试，也避免主脚本继续膨胀；subcmd.py 直接 import 本模块。
"""
from __future__ import annotations

import base64
import json
import re
import urllib.parse as up


def maybe_b64(text):
    """订阅内容可能是 base64 包着的明文列表，也可能是明文/JSON，自动识别。"""
    s = (text or "").strip()
    if not s or s[0] in "{[":
        return s
    if re.fullmatch(r"[A-Za-z0-9+/=\s]+", s[:200]):
        try:
            return base64.b64decode(s + "==").decode("utf-8", "replace")
        except Exception:  # noqa: BLE001
            return s
    return s


def qs(u):
    return dict(up.parse_qsl(u.query))


def parse_links(links):
    """把 vless/trojan/ss/vmess 链接解析成 (outbounds, meta)。

    meta 与 outbounds 一一对应（tag 相同），给上层做延迟排序与来源标记用。
    单条链接解析失败就跳过——订阅里混着不支持的协议是常态。
    """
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
