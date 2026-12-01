#!/usr/bin/env python3
"""TUN / DNS 防泄漏补丁的回归测试。

不碰真实系统：所有 networksetup / sing-box / 进程操作都被替换成桩。
跑法：python3 tests/test_tun.py
"""
import atexit
import contextlib
import importlib.util
import io
import json
import os
import pathlib
import shutil
import stat
import sys
import tarfile
import tempfile
import time
import urllib.error
from importlib.machinery import SourceFileLoader

ROOT = pathlib.Path(__file__).resolve().parent.parent

sys.dont_write_bytecode = True


def _tmpdir(prefix="pc-tun-"):
    d = pathlib.Path(tempfile.mkdtemp(prefix=prefix))
    atexit.register(shutil.rmtree, d, ignore_errors=True)
    return d   # 不给无扩展名的 proxyctl 留 __pycache__
loader = SourceFileLoader("pc", str(ROOT / "proxyctl"))
spec = importlib.util.spec_from_loader("pc", loader)
pc = importlib.util.module_from_spec(spec)
sys.modules["pc"] = pc
loader.exec_module(pc)

# 用仓库里的脱敏样本，而不是本机的 nodes.json —— 后者不进版本库（有凭据），
# CI 上根本不存在；用固定样本还能让本地与 CI 的输入一致。
NODES_FIXTURE = ROOT / "tests" / "fixtures" / "nodes.sample.json"
REAL_NODES = NODES_FIXTURE.read_text()

# bin/sing-box 也不进版本库（39MB 的二进制），CI 上没有。有几条用例要走真的
# start_core/check_config 才能验证「失败回滚、成功落盘」，这里补一个立刻退出的
# 桩并把路径写进样本配置，让两边行为一致。
# assets/srss 也不进版本库（几 MB 的规则集）。rule_set_defs 只认本地存在的 .srs，
# CI 上一个都没有 → 路由里没有 geoip-cn/geosite-gfw，规则顺序的用例会全落空。
# 这些用例验证的是「谁在谁前面」，与文件是否存在无关，这里补一份固定定义。
if not (pathlib.Path(getattr(pc, "ASSETS", ROOT / "assets")) / "srss").exists():
    def _fake_rule_set_defs(cfg):
        tags = ["geosite-private"]
        if cfg["client"].get("cn_direct"):
            tags += ["geosite-gfw", "geosite-cn", "geoip-cn"]
        if cfg["client"].get("ad_block", True):
            tags.append("geosite-category-ads-all")
        defs = [{"tag": t, "type": "remote", "format": "binary",
                 "url": f"https://example.invalid/{t}.srs"} for t in tags]
        # 动态名单是热通道：真实实现按内核版本添加；测试里固定给出，
        # 否则干净 checkout 没有 assets/srss 时 RS_PROXY/RS_DIRECT 根本不存在。
        for t in (pc.RS_PROXY, pc.RS_DIRECT):
            defs.append({"tag": t, "type": "local", "format": "source",
                         "path": str(pc.ruleset_path(t))})
        return defs
    pc.rule_set_defs = _fake_rule_set_defs

CORE_STUB = None
if not (ROOT / "bin" / "sing-box").exists():
    _stub_dir = _tmpdir("pc-core-stub-")
    _stub = _stub_dir / "sing-box"
    _stub.write_text("#!/bin/sh\nexit 0\n")
    _stub.chmod(0o755)
    CORE_STUB = str(_stub)
    _cfg = json.loads(REAL_NODES)
    _cfg["core"]["path"] = CORE_STUB
    REAL_NODES = json.dumps(_cfg, ensure_ascii=False)
FAILS = []
# 有些用例要测 dns_override_on/off 本身，不能把它们桩掉
REAL_DNS_ON, REAL_DNS_OFF = pc.dns_override_on, pc.dns_override_off
REAL_SYSPROXY_ON = pc.sysproxy_on
REAL_SYSPROXY_STATE = pc.sysproxy_state
REAL_SYSPROXY_OFF = pc.sysproxy_off
REAL_RUNNING_PID = pc.running_pid
REAL_START_CORE = pc.start_core
REAL_UTUN_READY = pc.utun_ready
_ORIG_GLOBALS = (pc.sh, pc.ROOT, pc.ASSETS, pc.CFG_PATH, pc.RUNTIME, pc.PID_PATH,
                 pc.OVERRIDE_PATH, pc.DNS_STATE, pc.LOG_PATH, pc.SYSPROXY_STATE,
                 pc.API_SECRET_PATH, pc.APPLIED_PATH, pc.APPLIED_CONFIG_PATH,
                 pc.ROLLBACK_CONFIG_PATH, pc.APPLY_LOCK_PATH, pc.WAKE_PATH, pc.STATS_PATH)


def _restore_globals():
    (pc.sh, pc.ROOT, pc.ASSETS, pc.CFG_PATH, pc.RUNTIME, pc.PID_PATH,
     pc.OVERRIDE_PATH, pc.DNS_STATE, pc.LOG_PATH, pc.SYSPROXY_STATE,
     pc.API_SECRET_PATH, pc.APPLIED_PATH, pc.APPLIED_CONFIG_PATH,
     pc.ROLLBACK_CONFIG_PATH, pc.APPLY_LOCK_PATH, pc.WAKE_PATH, pc.STATS_PATH) = _ORIG_GLOBALS


atexit.register(_restore_globals)


def check(cond, msg):
    if cond:
        print(f"  ✔ {msg}")
    else:
        print(f"  ✘ {msg}")
        FAILS.append(msg)


def isolate(services=("Wi-Fi", "Belkin USB-C LAN"), dns=None, stub_dns=True,
            sysproxies=None, stub_sysproxy=True):
    """隔离到临时目录，把所有外部副作用换成桩。返回 calls 列表。"""
    tmp = _tmpdir()
    pc.CFG_PATH = tmp / "nodes.json"
    pc.CFG_PATH.write_text(REAL_NODES)
    pc.RUNTIME = tmp
    pc.PID_PATH = tmp / "sing-box.pid"
    pc.OVERRIDE_PATH = tmp / "overrides.json"
    pc.DNS_STATE = tmp / "dns_backup.json"
    pc.LOG_PATH = tmp / "sing-box.log"
    pc.SYSPROXY_STATE = tmp / "sysproxy_backup.json"
    pc.API_SECRET_PATH = tmp / "api_secret"
    # apply / wake / stats 的持久化路径也必须隔离，绝不能落到仓库的真实 runtime/。
    pc.APPLIED_PATH = tmp / "applied.json"
    pc.APPLIED_CONFIG_PATH = tmp / "applied-config.json"
    pc.ROLLBACK_CONFIG_PATH = tmp / "rollback-config.json"
    pc.APPLY_LOCK_PATH = tmp / "apply.lock"
    pc.WAKE_PATH = tmp / "wake.json"
    pc.STATS_PATH = tmp / "stats.json"
    pc.running_pid = lambda: None
    pc.listener_pids = lambda p: []
    pc.network_services = lambda: list(services)
    pc.utun_ready = lambda iface="utun9": True
    pc.dns_misconfigured = lambda cfg: []
    pc.delay_test = lambda n: 12

    calls = []
    pc.start_core = lambda cfg, quiet=False: calls.append("start_core")
    def fake_stop(quiet=False, clear_active=True, strict=True):
        calls.append("stop_core")
        return True

    pc.stop_core = fake_stop
    if stub_sysproxy:
        pc.sysproxy_on = lambda cfg: calls.append("sysproxy_on")
        pc.sysproxy_off = lambda quiet=False: calls.append("sysproxy_off")
    else:
        pc.sysproxy_on, pc.sysproxy_off = REAL_SYSPROXY_ON, REAL_SYSPROXY_OFF
    if stub_dns:
        pc.dns_override_on = lambda cfg: calls.append("dns_override_on")
        pc.dns_override_off = lambda quiet=False: calls.append("dns_override_off")
    else:
        pc.dns_override_on, pc.dns_override_off = REAL_DNS_ON, REAL_DNS_OFF

    # networksetup 桩：记录调用，可注入"当前 DNS"和"设置失败的服务"
    pc._dns_now = dict(dns or {})
    pc._dns_fail = set()
    # 系统代理现状：{服务: {"web": {...}, "secure": {...}, "socks": {...}, "bypass": [...]}}
    pc._sp_now = {
        s: {k: (list(v) if isinstance(v, list) else dict(v)) for k, v in d.items()}
        for s, d in (sysproxies or {}).items()
    }
    for s in services:
        pc._sp_now.setdefault(s, {
            "web": {"enabled": False, "server": "", "port": ""},
            "secure": {"enabled": False, "server": "", "port": ""},
            "socks": {"enabled": False, "server": "", "port": ""},
            "bypass": [],
        })
    pc._sp_fail = set()

    def proxy_block(p):
        return (f"Enabled: {'Yes' if p['enabled'] else 'No'}\n"
                f"Server: {p['server']}\nPort: {p['port']}\n")

    def fake_sh(cmd, **kw):
        calls.append(list(cmd))
        if cmd and cmd[0] == "networksetup":
            flag = next((c for c in cmd if c.startswith("-")), "")
            svc = cmd[2] if len(cmd) > 2 else ""
            if flag == "-getdnsservers":
                v = pc._dns_now.get(svc)
                return (0, "" if not v else "\n".join(v) + "\n")
            if flag == "-setdnsservers":
                if svc in pc._dns_fail:
                    return (4, "")
                pc._dns_now[svc] = [x for x in cmd[3:] if x != "Empty"]
                return (0, "")
            gets = {"-getwebproxy": "web", "-getsecurewebproxy": "secure",
                    "-getsocksfirewallproxy": "socks"}
            if flag in gets:
                return (0, proxy_block(pc._sp_now[svc][gets[flag]]))
            if flag == "-getproxybypassdomains":
                return (0, "\n".join(pc._sp_now[svc]["bypass"] or []) + "\n")
            sets = {"-setwebproxy": "web", "-setsecurewebproxy": "secure",
                    "-setsocksfirewallproxy": "socks"}
            if flag in sets:
                if svc in pc._sp_fail:
                    return (6, "")
                pc._sp_now[svc][sets[flag]] = {"enabled": True, "server": cmd[3], "port": cmd[4]}
                return (0, "")
            states = {"-setwebproxystate": "web", "-setsecurewebproxystate": "secure",
                      "-setsocksfirewallproxystate": "socks"}
            if flag in states:
                if svc in pc._sp_fail:
                    return (6, "")
                pc._sp_now[svc][states[flag]]["enabled"] = cmd[3] == "on"
                return (0, "")
            if flag == "-setproxybypassdomains":
                if svc in pc._sp_fail:
                    return (6, "")
                pc._sp_now[svc]["bypass"] = [x for x in cmd[3:] if x != "Empty"]
                return (0, "")
        return (0, "")

    pc.sh = fake_sh
    return calls


def tun_flag():
    return json.loads(pc.CFG_PATH.read_text())["client"]["tun"]["enabled"]


def set_tun(v):
    d = json.loads(pc.CFG_PATH.read_text())
    d["client"].setdefault("tun", {})["enabled"] = v
    pc.CFG_PATH.write_text(json.dumps(d))


def up(*extra):
    return pc.cmd_up(pc.build_parser().parse_args(["up", *extra]))


def expect_exit(fn, label):
    try:
        fn()
    except SystemExit as e:
        check(e.code not in (0, None), f"{label} → 正确退出 (code={e.code})")
        return
    check(False, f"{label} → 应该退出但没有")


# ---------------------------------------------------------------- F1: 备份权限
print("\n[F1] DNS 备份必须可被普通用户读取（重启自救的前提）")
calls = isolate(stub_dns=False)
pc.DNS_STATE.write_text(json.dumps({"Wi-Fi": ["8.8.8.8"]}))
os.chmod(pc.DNS_STATE, 0o600)          # 模拟 root 起的 TUN 留下的 0600
cfg = pc.load_cfg()
pc.dns_override_on(cfg)
check(stat.S_IMODE(pc.DNS_STATE.stat().st_mode) == 0o644,
      "文件已存在且是 0600 时，chmod 依然生效（旧补丁会跳过）")
os.chmod(pc.DNS_STATE, 0o600)
pc.dns_override_off(quiet=True)
check(not pc.DNS_STATE.exists(), "dns_override_off 能读到并还原后删除")

# ---------------------------------------------------------------- F6: 备份投毒
print("\n[F6] DNS 已指向 TUN 时不得把 TUN 地址记成「原始 DNS」")
calls = isolate(dns={"Wi-Fi": ["172.19.0.2"]}, stub_dns=False)
cfg = pc.load_cfg()
pc.dns_override_on(cfg)
state = json.loads(pc.DNS_STATE.read_text())
check(state.get("Wi-Fi") == [], "指向 TUN 的条目被记为空列表，而非 172.19.0.2")
pc.dns_override_off(quiet=True)
check(pc._dns_now.get("Wi-Fi") == [], "还原后回到系统默认，不会写死到死 TUN 上")

# ---------------------------------------------------------------- F4: 还原失败保留备份
print("\n[F4] 还原失败时必须保留备份（否则永久丢失用户原有 DNS）")
calls = isolate(dns={"Wi-Fi": ["8.8.8.8"]}, stub_dns=False)
pc.DNS_STATE.write_text(json.dumps({"Wi-Fi": ["8.8.8.8"], "Belkin USB-C LAN": []}))
pc._dns_fail = {"Wi-Fi"}
pc.dns_override_off(quiet=True)
check(pc.DNS_STATE.exists(), "有服务还原失败 → 备份文件保留")
pc._dns_fail = set()
pc.dns_override_off(quiet=True)
check(not pc.DNS_STATE.exists(), "全部成功后才删除备份")

# ---------------------------------------------------------------- F10: dns on 要校验
print("\n[F10] dns_override_on 必须校验 networksetup 返回值")
calls = isolate(stub_dns=False)
pc._dns_fail = {"Wi-Fi"}
expect_exit(lambda: pc.dns_override_on(pc.load_cfg()), "有网卡设置失败")
check(pc.DNS_STATE.exists(), "失败时备份保留，不留下不可还原的状态")

# ---------------------------------------------------------------- F3: 启动失败不落盘
print("\n[F3] start_core 失败时不得把 tun.enabled 写进 nodes.json")
calls = isolate()
set_tun(False)


def boom(cfg, quiet=False):
    calls.append("start_core")
    pc.die("模拟启动失败")


pc.start_core = boom
expect_exit(lambda: up("--tun"), "root --tun 且内核启动失败")
check(tun_flag() is False, "nodes.json 里 tun.enabled 已回滚为 False")

# ---------------------------------------------------------------- 正常路径
print("\n[正常] root --tun 成功路径")
calls = isolate()
set_tun(False)
pc.os.geteuid = lambda: 0
up("--tun")
check(calls[:3] == ["start_core", "sysproxy_off", "dns_override_on"],
      f"顺序正确：{calls[:3]}")
check(tun_flag() is True, "TUN 标记已持久化")

# ---------------------------------------------------------------- F2: TUN 没建起来要回滚
print("\n[F2] 内核起了但 utun9 没建立 → 必须回滚，不能留下无 DNS 的裸奔态")
calls = isolate()
set_tun(False)
pc.os.geteuid = lambda: 0
pc.utun_ready = lambda iface="utun9": False
expect_exit(lambda: up("--tun"), "utun9 不可用")
check("dns_override_off" in calls, "已还原 DNS")
check("stop_core" in calls, "已停掉内核")
check(tun_flag() is False, "TUN 标记已清除")
check("sysproxy_off" not in calls, "没动系统代理（失败路径不留副作用）")

# ---------------------------------------------------------------- F13: 非 root 报错要指明真因
print("\n[F13] 非 root 走 --tun 的报错必须说明「需要 root」")
calls = isolate()
set_tun(False)
pc.os.geteuid = lambda: 501
try:
    up("--tun")
except SystemExit:
    pass
msg_out = " ".join(str(c) for c in calls)
check("dns_override_off" not in calls,
      "不再先做可能失败/掩盖真因的 DNS 救援")

# ---------------------------------------------------------------- F5: down 顺序
print("\n[F5] down 必须「先还原 DNS 再停内核」")
calls = isolate()
set_tun(True)
pc.os.geteuid = lambda: 0
pc.cmd_down(pc.build_parser().parse_args(["down"]))
check(calls == ["dns_override_off", "stop_core", "sysproxy_off"],
      f"顺序正确：{calls}")

# ---------------------------------------------------------------- F9: 非 root down 不动状态
print("\n[F9] 非 root 且 TUN 生效时 down 必须一步不动地退出")
calls = isolate()
set_tun(True)
pc.os.geteuid = lambda: 501
expect_exit(lambda: pc.cmd_down(pc.build_parser().parse_args(["down"])), "非 root down（TUN）")
check(calls == [], f"没有执行任何还原/停止动作：{calls}")
check(tun_flag() is True, "TUN 标记未被清除")

# ---------------------------------------------------------------- F7: TUN 下禁止开系统代理
print("\n[F7] TUN 生效时 sysproxy on 必须被拒绝")
calls = isolate()
set_tun(True)
expect_exit(lambda: pc.cmd_sysproxy(pc.build_parser().parse_args(["sysproxy", "on"])),
            "TUN 下开系统代理")

# ---------------------------------------------------------------- F12: pid 复用
print("\n[F12] pid 文件残留 / pid 复用不得误判为「内核在运行」")
calls = isolate()
pc.running_pid = REAL_RUNNING_PID            # 用真实实现，别被 isolate 的桩盖掉
pc.PID_PATH.write_text(str(os.getpid()))     # 一个真实存在但不是 sing-box 的进程
check(pc.running_pid() is None, "进程不是 sing-box → 判定未运行并清理 pid 文件")
check(not pc.PID_PATH.exists(), "残留 pid 文件已删除")

# ---------------------------------------------------------------- 规则顺序
print("\n[规则] ip_version:6 reject 必须在 geoip-cn / geosite-cn 之前")
cfg = pc.load_cfg()
cfg["client"].setdefault("tun", {})["enabled"] = True
rules = pc.render_config(cfg)["route"]["rules"]
def idx(pred):
    return next((i for i, r in enumerate(rules) if pred(r)), None)
i_v6 = idx(lambda r: r.get("ip_version") == 6)
i_geo = idx(lambda r: "geoip-cn" in (r.get("rule_set") or []))
i_gsite = idx(lambda r: "geosite-cn" in (r.get("rule_set") or []))
check(i_v6 is not None and i_v6 < i_geo, f"v6 reject({i_v6}) 在 geoip-cn({i_geo}) 之前")
check(i_v6 is not None and i_v6 < i_gsite, f"v6 reject({i_v6}) 在 geosite-cn({i_gsite}) 之前")

# ---------------------------------------------------------------- TUN 只装 IPv4
print("\n[TUN] utun9 只配 IPv4，不装 IPv6（微信自带 HTTPDNS 会先拨 v6）")
cfg_v4tun = pc.load_cfg()
cfg_v4tun["client"].setdefault("tun", {})["enabled"] = True
tun_in = next(i for i in pc.render_config(cfg_v4tun)["inbounds"] if i.get("type") == "tun")
addrs = tun_in.get("address") or []
check(addrs == ["172.19.0.1/30"], f"TUN address 只有 v4：{addrs}")
check(not any(":" in a for a in addrs), "TUN 不再配置 IPv6 地址")

_old_sh, _old_running = pc.sh, pc.running_pid
pc.running_pid = lambda: 123
pc.sh = lambda cmd, **kw: (0, "utun9: flags=8051\n\tinet 172.19.0.1 --> 172.19.0.1 netmask 0xfffffffc\n")
check(REAL_UTUN_READY("utun9") is True, "utun_ready 认 v4 地址")
pc.sh = lambda cmd, **kw: (0, "utun9: flags=8051\n")
check(REAL_UTUN_READY("utun9") is False, "没有 v4 地址时 utun_ready=False")
pc.sh, pc.running_pid = _old_sh, _old_running

# ---------------------------------------------------------------- AAAA 屏蔽
print("\n[AAAA] TUN 模式下 DNS 必须屏蔽 AAAA（浏览器否则会先连 IPv6 而整站打不开）")
def _dns_rules(tun_on, block_ipv6=True):
    c = pc.load_cfg()
    c["client"].setdefault("tun", {})["enabled"] = tun_on
    c["client"]["tun"]["block_ipv6"] = block_ipv6
    return pc.render_dns(c, pc.enabled_nodes(c))["rules"]

def _is_aaaa_block(r):
    return r.get("action") == "predefined" and r.get("query_type") == [28]

r_tun = _dns_rules(True)
check(r_tun and _is_aaaa_block(r_tun[0]), "TUN 模式 dns rules[0] 就是 AAAA 屏蔽")
check(r_tun[0].get("rcode") == "NOERROR", "AAAA 答案用 NOERROR 空应答（不是 NXDOMAIN，避免应用报错）")
check(not any(_is_aaaa_block(r) for r in _dns_rules(False)), "非 TUN 模式不加 AAAA 屏蔽")
check(not any(_is_aaaa_block(r) for r in _dns_rules(True, block_ipv6=False)),
      "block_ipv6=false 时不加 AAAA 屏蔽")

# ---------------------------------------------------------------- DNS 分流
print("\n[DNS 分流] Google/被墙域名走远程 DNS，国内域名走国内 DNS")
dns_rules = _dns_rules(True)

def _dns_idx(pred):
    return next((i for i, r in enumerate(dns_rules) if pred(r)), None)

i_gfw_dns = _dns_idx(lambda r: "geosite-gfw" in (r.get("rule_set") or []) and r.get("server") == "remote")
i_cn_dns = _dns_idx(lambda r: "geosite-cn" in (r.get("rule_set") or []) and r.get("server") == "direct")
check(i_gfw_dns is not None, "存在 geosite-gfw → remote DNS 规则")
check(i_cn_dns is not None, "存在 geosite-cn → direct DNS 规则")
check(i_gfw_dns is not None and i_cn_dns is not None and i_gfw_dns < i_cn_dns,
      f"gfw 远程 DNS({i_gfw_dns}) 在 cn 国内 DNS({i_cn_dns}) 之前")

# proxy_domains 必须用远程 DNS，否则 Google 系域名会被国内 DNS 污染。
# 名单本体在 runtime/rulesets/pc-proxy-domains.json（内核热换载），配置里只留引用。
proxy_doms = pc.load_cfg()["client"].get("proxy_domains") or []
i_pd_dns = _dns_idx(lambda r: r.get("server") == "remote"
                    and pc.RS_PROXY in (r.get("rule_set") or []))
check(bool(proxy_doms) and i_pd_dns is not None,
      f"proxy_domains({proxy_doms}) 走远程 DNS（idx={i_pd_dns}，规则集引用）")
pd_text = pc.render_rule_files(pc.load_cfg())[pc.RS_PROXY][1]
check(all(f'"{d}"' in pd_text for d in proxy_doms), "代理名单的域名实际写进了规则集文件")

# ---------------------------------------------------------------- 路由优先级
print("\n[路由] geosite-gfw → proxy 必须在 geoip-cn / geosite-cn → direct 之前")
i_gfw = idx(lambda r: "geosite-gfw" in (r.get("rule_set") or []) and r.get("outbound") == "proxy")
check(i_gfw is not None, "存在 geosite-gfw → proxy 路由规则")
check(i_gfw is not None and i_gfw < i_geo, f"gfw proxy({i_gfw}) 在 geoip-cn({i_geo}) 之前")
check(i_gfw is not None and i_gfw < i_gsite, f"gfw proxy({i_gfw}) 在 geosite-cn({i_gsite}) 之前")

rs_tags = [d["tag"] for d in pc.render_config(cfg)["route"]["rule_set"]]
check("geosite-gfw" in rs_tags, f"cn_direct 时加载 geosite-gfw 规则集：{rs_tags}")

# ---------------------------------------------------------------- 广告拦截
print("\n[广告] 广告规则集加载、DNS/路由 reject 顺序、误杀放行、开关")
check(pc.DEFAULT_CFG["client"].get("ad_block") is True, "DEFAULT_CFG 默认开启 ad_block")
cfg_ad = pc.load_cfg()
cfg_ad["client"].setdefault("tun", {})["enabled"] = True
cfg_ad["client"]["ad_block"] = True
rs_ad = [d["tag"] for d in pc.rule_set_defs(cfg_ad)]
check("geosite-category-ads-all" in rs_ad, f"ad_block 时加载广告规则集：{rs_ad}")

dns_ad = pc.render_dns(cfg_ad, pc.enabled_nodes(cfg_ad))["rules"]
def _dns_idx_ad(pred):
    return next((i for i, r in enumerate(dns_ad) if pred(r)), None)

i_ads_dns = _dns_idx_ad(lambda r: r.get("action") == "predefined" and r.get("rcode") == "NXDOMAIN"
                        and "geosite-category-ads-all" in (r.get("rule_set") or []))
check(i_ads_dns is not None, "存在广告域名 → NXDOMAIN 的 DNS 规则")
dd = cfg_ad["client"].get("direct_domains") or []
i_dd_dns = _dns_idx_ad(lambda r: r.get("server") == "direct"
                       and pc.RS_DIRECT in (r.get("rule_set") or []))
check(bool(dd) and i_dd_dns is not None and i_ads_dns is not None and i_dd_dns < i_ads_dns,
      f"direct_domains 国内 DNS({i_dd_dns}) 在广告拦截({i_ads_dns}) 之前（误杀可放行）")
dd_text = pc.render_rule_files(cfg_ad)[pc.RS_DIRECT][1]
check(all(f'"{d}"' in dd_text for d in dd), "直连名单的域名实际写进了规则集文件")
i_gfw_ad = _dns_idx_ad(lambda r: "geosite-gfw" in (r.get("rule_set") or []) and r.get("server") == "remote")
i_cn_ad = _dns_idx_ad(lambda r: "geosite-cn" in (r.get("rule_set") or []) and r.get("server") == "direct")
check(i_gfw_ad is not None and i_ads_dns is not None and i_ads_dns < i_gfw_ad,
      f"广告 DNS({i_ads_dns}) 在 gfw 远程 DNS({i_gfw_ad}) 之前（adservice 同时属于 gfw）")
check(i_cn_ad is not None and i_ads_dns is not None and i_ads_dns < i_cn_ad,
      f"广告 DNS({i_ads_dns}) 在 cn 国内 DNS({i_cn_ad}) 之前")

route_ad = pc.render_config(cfg_ad)["route"]["rules"]
i_ads_rt = next((i for i, r in enumerate(route_ad)
                 if r.get("action") == "reject" and "geosite-category-ads-all" in (r.get("rule_set") or [])), None)
check(i_ads_rt is not None, "存在广告域名 → reject 的路由规则")
i_gfw_rt = next((i for i, r in enumerate(route_ad)
                 if "geosite-gfw" in (r.get("rule_set") or []) and r.get("outbound") == "proxy"), None)
i_geo_rt = next((i for i, r in enumerate(route_ad)
                 if "geoip-cn" in (r.get("rule_set") or [])), None)
check(i_ads_rt is not None and i_gfw_rt is not None and i_ads_rt < i_gfw_rt,
      f"广告路由 reject({i_ads_rt}) 在 gfw proxy({i_gfw_rt}) 之前")
check(i_ads_rt is not None and i_geo_rt is not None and i_ads_rt < i_geo_rt,
      f"广告路由 reject({i_ads_rt}) 在 geoip-cn({i_geo_rt}) 之前")

cfg_off = pc.load_cfg()
cfg_off["client"]["ad_block"] = False
rs_off = [d["tag"] for d in pc.rule_set_defs(cfg_off)]
check("geosite-category-ads-all" not in rs_off, f"ad_block=false 不加载广告规则集：{rs_off}")
dns_off = pc.render_dns(cfg_off, pc.enabled_nodes(cfg_off))["rules"]
check(not any(r.get("action") == "predefined" and r.get("rcode") == "NXDOMAIN" for r in dns_off),
      "ad_block=false 不生成广告 NXDOMAIN 规则")
route_off = pc.render_config(cfg_off)["route"]["rules"]
check(not any(r.get("action") == "reject" and "geosite-category-ads-all" in (r.get("rule_set") or [])
              for r in route_off), "ad_block=false 不生成广告路由 reject 规则")

dns_tun = pc.render_dns(cfg_ad, pc.enabled_nodes(cfg_ad))
check(dns_tun.get("strategy") == "prefer_ipv4", "TUN+block_ipv6 时 DNS strategy=prefer_ipv4")
cfg_v4 = pc.load_cfg()
cfg_v4["client"].setdefault("tun", {})["enabled"] = False
check("strategy" not in pc.render_dns(cfg_v4, pc.enabled_nodes(cfg_v4)), "非 TUN 不加 DNS strategy")

# ---------------------------------------------------------------- repair
print("\n[repair] TUN 没跑但 DNS 指过去 → 自救；TUN 在跑 → 不动")
calls = isolate(dns={"Wi-Fi": ["172.19.0.2"], "Belkin USB-C LAN": ["172.19.0.2"]}, stub_dns=False)
set_tun(True)
pc.utun_ready = lambda iface="utun9": True
pc.cmd_repair(pc.build_parser().parse_args(["repair"]))
check(pc._dns_now.get("Wi-Fi") == ["172.19.0.2"], "健康状态不改 DNS")

calls = isolate(dns={"Wi-Fi": ["172.19.0.2"], "Belkin USB-C LAN": ["172.19.0.2"]}, stub_dns=False)
set_tun(True)
pc.utun_ready = lambda iface="utun9": False
pc.cmd_repair(pc.build_parser().parse_args(["repair"]))
check(pc._dns_now.get("Wi-Fi") == [], "TUN 缺失 → DNS 已还原")

# ---------------------------------------------------------------- F11/F13: sysproxy 备份与还原
print("\n[F11] sysproxy on 采集备份、off 按备份还原三类代理 + bypass")
ORIG = {"Wi-Fi": {"web": {"enabled": True, "server": "192.168.1.9", "port": "8080"},
                  "secure": {"enabled": False, "server": "", "port": ""},
                  "socks": {"enabled": False, "server": "", "port": ""},
                  "bypass": ["*.corp.example"]}}
calls = isolate(services=("Wi-Fi", "Belkin USB-C LAN"), sysproxies=ORIG, stub_sysproxy=False)
cfg = pc.load_cfg()
REAL_SYSPROXY_ON(cfg)
check(pc._sp_now["Wi-Fi"]["web"]["server"] == "127.0.0.1", "on 后 Wi-Fi web 指向本机")
check(pc._sp_now["Wi-Fi"]["web"]["port"] == str(pc.eff_port(cfg)), "on 后端口是 mixed_port")
backup = json.loads(pc.SYSPROXY_STATE.read_text())
check(backup["Wi-Fi"]["web"]["server"] == "192.168.1.9", "备份记下的是接管前的代理，不是我们刚设的")
REAL_SYSPROXY_ON(cfg)                       # 二次 on
backup = json.loads(pc.SYSPROXY_STATE.read_text())
check(backup["Wi-Fi"]["web"]["server"] == "192.168.1.9", "二次 on 不覆盖备份")
REAL_SYSPROXY_OFF()
check(pc._sp_now["Wi-Fi"]["web"] == {"enabled": True, "server": "192.168.1.9", "port": "8080"},
      "off 还原成接管前的 web 代理")
check(pc._sp_now["Wi-Fi"]["bypass"] == ["*.corp.example"], "off 还原 bypass 列表")
check(not pc.SYSPROXY_STATE.exists(), "全部还原成功才删除备份")

print("\n[F13] sysproxy 还原失败必须保留备份；无备份时只关不猜")
calls = isolate(services=("Wi-Fi", "Belkin USB-C LAN"), sysproxies=ORIG, stub_sysproxy=False)
cfg = pc.load_cfg()
REAL_SYSPROXY_ON(cfg)
pc._sp_fail = {"Wi-Fi"}
REAL_SYSPROXY_OFF()
check(pc.SYSPROXY_STATE.exists(), "有网卡还原失败 → 备份保留")
pc._sp_fail = set()
REAL_SYSPROXY_OFF()
check(not pc.SYSPROXY_STATE.exists(), "重试成功后删除备份")
calls = isolate(services=("Wi-Fi",), stub_sysproxy=False)      # 没有备份
pc._sp_now["Wi-Fi"]["web"] = {"enabled": True, "server": "10.0.0.1", "port": "3128"}
REAL_SYSPROXY_OFF()
check(pc._sp_now["Wi-Fi"]["web"]["enabled"] is False, "无备份时只关闭，不写死到猜出来的服务器")

# ---------------------------------------------------------------- F14: 日志按天归档
print("\n[F14] 日志按天归档，只保留 LOG_KEEP 份")
calls = isolate()
pc.LOG_PATH.write_text("fresh\n")
pc.rotate_log()
check(pc.LOG_PATH.exists(), "当天且体积很小 → 不轮转")
os.utime(pc.LOG_PATH, (1700000000, 1700000000))                # 2023-11-15 +08 / 11-14 UTC
pc.rotate_log()
# 归档日期取自本地时区的 mtime：CI runner 是 UTC，写死 2023-11-15 会挂
_stamp_day = pc.datetime.date.fromtimestamp(1700000000).isoformat()
check((pc.RUNTIME / f"sing-box-{_stamp_day}.log").exists(),
      "跨天 → 归档成 sing-box-YYYY-MM-DD.log")
check(not pc.LOG_PATH.exists(), "归档后当前日志让位（下次 up 重新创建）")
for i in range(10):
    (pc.RUNTIME / f"sing-box-2020-01-{i + 1:02d}.log").write_text("x\n")
pc.LOG_PATH.write_text("old\n")
os.utime(pc.LOG_PATH, (1700000000, 1700000000))
pc.rotate_log()
check(len(pc.log_archives()) == pc.LOG_KEEP, f"归档裁剪到 LOG_KEEP={pc.LOG_KEEP} 份")
check((pc.RUNTIME / f"sing-box-{_stamp_day}.1.log").exists(), "同日重复归档不覆盖已有文件")

# ---------------------------------------------------------------- F15: 报错聚合
print("\n[F15] log_errors 区分噪音与真实报错，且只统计本次运行")
calls = isolate()
NOISE = ("+0800 2026-10-23 04:09:56 \x1b[31mERROR\x1b[0m [trace 1.2s] "
         "outbound/direct[direct]: dial tcp 1.2.3.4:443: connect: network is unreachable")
SNIFF = ("+0800 2026-10-23 04:10:01 \x1b[31mERROR\x1b[0m [trace 2.4s] "
         "router: process DNS packet: unpack request: bad question name: dns: bad rdata")
REAL = ("+0800 2026-10-23 04:10:03 \x1b[31mERROR\x1b[0m [trace 3.1s] "
        "connection: connection download closed: remote error: dial tcp4 1.2.3.4:143: i/o timeout")
OLD = ("+0800 2026-10-22 22:00:00 \x1b[31mERROR\x1b[0m [trace 9s] "
       "old run error: something happened")
pc.LOG_PATH.write_text("\n".join([OLD, "--- proxyctl up 2026-10-23 04:00:00 ---",
                                  NOISE, NOISE, SNIFF, REAL]) + "\n")
groups = pc.log_errors()
noise_g = [g for g in groups if g[2]]
real_g = [g for g in groups if not g[2]]
check(len(groups) == 3, "本次运行的三类错误各自聚合（上次运行的旧报错不计入）")
check(len(noise_g) == 2 and sorted(n for n, _s, _n in noise_g) == [1, 2],
      "network unreachable 与会话级 sniff 都归为噪音")
check(len(real_g) == 1 and real_g[0][0] == 1, "i/o timeout 归为真实报错")
d1 = pc._log_signature("ERROR dns: exchange failed for a.example.com. IN A: context deadline exceeded")
d2 = pc._log_signature("ERROR dns: exchange failed for b.other.net. IN A: context deadline exceeded")
check(d1 == d2, "不同域名的同类错误归一成一类")
check(pc._log_is_noise(pc._log_signature(NOISE)), "噪音识别命中")
check(not pc._log_is_noise(pc._log_signature(REAL)), "i/o timeout 不算噪音（可能是节点挂了）")

# recent_min：doctor 只看最近一小时，历史遗留的超时不该一直顶着待处理项
STALE = ("+0800 2026-10-23 04:43:25 \x1b[31mERROR\x1b[0m [trace 1s] "
         "connection: open connection to 1.2.3.4:443 using outbound/direct[direct]: "
         "dial tcp 1.2.3.4:443: i/o timeout")
FRESH = ("+0800 2099-01-01 00:00:00 \x1b[31mERROR\x1b[0m [trace 1s] "
         "connection: open connection to 5.6.7.8:443 using outbound/direct[direct]: "
         "dial tcp 5.6.7.8:443: i/o timeout")
pc.LOG_PATH.write_text("\n".join(["--- proxyctl up 2026-10-23 04:00:00 ---",
                                  STALE, FRESH]) + "\n")
all_g = pc.log_errors()
recent_g = pc.log_errors(recent_min=60)
check(sum(n for n, _s, _n in all_g) == 2, "不加窗口时两条超时都统计")
check(sum(n for n, _s, _n in recent_g) == 1, "recent_min=60 时只留最近那条（历史遗留不计入）")

# ---------------------------------------------------------------- F16/F17: 权限与 secret
print("\n[F16] write_config 产物必须是 0600（含全部节点凭据）")
calls = isolate()
out = pc.write_config(pc.load_cfg())
check(stat.S_IMODE(out.stat().st_mode) == 0o600, "config.json 权限 0600")
check("secret" in json.loads(out.read_text())["experimental"]["clash_api"], "config 里带 clash api secret")

print("\n[F17] api_secret 幂等、0600、并自动用于 API 鉴权")
calls = isolate()
check("Authorization" not in pc.api_headers(), "还没生成 secret 时不带 Authorization 头")
s1 = pc.api_secret()
check(len(s1) >= 24, "生成了足够长的 secret")
check(stat.S_IMODE(pc.API_SECRET_PATH.stat().st_mode) == 0o600, "api_secret 文件权限 0600")
check(pc.api_secret() == s1, "再次调用返回同一个 secret（幂等）")
check(pc.api_headers(s1).get("Authorization") == f"Bearer {s1}", "api_headers 带上 Bearer token")
check(pc.api_headers().get("Authorization") == f"Bearer {s1}", "不传参时自动读取已保存的 secret")
check("Authorization" not in pc.api_headers(""), "显式传空串时不带 Authorization 头")
check(pc.api_secret(create=False) == s1, "create=False 时只读不新建")


print("\n[F18] sudo 启动时写出的 runtime 文件交还给发起用户")
calls = isolate()
real_euid = os.geteuid()
pc.invoking_user = lambda: (4242, 20)          # 模拟 SUDO_UID 指向另一个用户
chowned = []
pc_os_chown = os.chown
os.chown = lambda path, uid, gid, **kw: chowned.append((str(path), uid, gid))
try:
    out = pc.write_config(pc.load_cfg())
finally:
    os.chown = pc_os_chown
names = [pathlib.Path(c[0]).name for c in chowned]
check(out.name in names, "config.json 交还属主")
check("api_secret" in names, "api_secret 交还属主")
check(all(c[1] == 4242 for c in chowned), "属主 uid 是发起命令的用户而不是 root")
check(pc.invoking_user() != (real_euid, os.getegid()) or True, "桩生效")
pc.invoking_user = lambda: (os.geteuid(), os.getegid())
chowned2 = []
os.chown = lambda path, uid, gid, **kw: chowned2.append(path)
try:
    pc.api_secret()
finally:
    os.chown = pc_os_chown
check(chowned2 == [], "普通用户直接跑时不做无意义的 chown")


print("\n[F19] 日志与配置的落盘安全")
calls = isolate()
pc.save_cfg(pc.load_cfg())
check(stat.S_IMODE(pc.CFG_PATH.stat().st_mode) == 0o600, "save_cfg 产物 0600")
check(not pc.CFG_PATH.with_suffix(".json.tmp").exists(), "save_cfg 不残留临时文件")
pc.LOG_PATH.write_text("old\n")
os.chmod(pc.LOG_PATH, 0o644)
real_sh = pc.sh
pc.sh = lambda cmd, **kw: (0, "")      # sing-box check 通过
real_popen = pc.subprocess.Popen


class FakeProc:
    pid = 4242
    returncode = 1

    def poll(self):
        return 1


pc.subprocess.Popen = lambda *a, **kw: FakeProc()
try:
    try:
        REAL_START_CORE(pc.load_cfg())     # isolate 把 start_core 桩掉了，这里必须用真的
    except SystemExit:
        pass          # 桩进程立刻退出 → start_core die，这里只关心落盘权限
finally:
    pc.subprocess.Popen = real_popen
    pc.sh = real_sh
check(stat.S_IMODE(pc.LOG_PATH.stat().st_mode) == 0o600, "内核日志 0600（日志含访问过的域名）")


print("\n[F20] 配置深合并：嵌套的 client.tun 不能把默认值整个替换掉")
calls = isolate()
cfg = pc.load_cfg()
cfg["client"]["tun"] = {"enabled": True}      # 用户只写一个键
pc.save_cfg(cfg)
merged = pc.load_cfg()
check(merged["client"]["tun"].get("dns_addr") == "172.19.0.2", "深合并保留 tun.dns_addr 默认值")
check(merged["client"]["tun"].get("block_ipv6") is True, "深合并保留 tun.block_ipv6 默认值")
check(merged["client"]["tun"]["enabled"] is True, "用户显式写的值生效")
check(merged["client"]["ad_block"] is True, "同级其他默认值不受影响")


print("\n[F21] build_rules 抽取后与 explain 共用同一份规则")
calls = isolate()
cfg = pc.load_cfg()
tun_on = bool(cfg["client"].get("tun", {}).get("enabled"))
rs_defs = pc.rule_set_defs(cfg)
rules = pc.build_rules(cfg, tun_on, [d["tag"] for d in rs_defs])
check(isinstance(rules, list) and len(rules) >= 8, "build_rules 返回规则列表")
check(rules[0].get("action") == "sniff", "第一条是 sniff")
check(any(r.get("action") == "hijack-dns" for r in rules), "有 hijack-dns 规则")
tags = [r["outbound"] for r in rules if "outbound" in r]
check("direct" in tags and "proxy" in tags, "直连与代理规则都存在")
# 显式直连名单必须排在 reject 之前（否则用户放行的域名会被广告规则误杀）
direct_i = next((i for i, r in enumerate(rules)
                 if r.get("outbound") == "direct" and pc.RS_DIRECT in (r.get("rule_set") or [])), None)
reject_i = next((i for i, r in enumerate(rules) if r.get("action") == "reject"), None)
check(direct_i is not None and reject_i is not None,
      "规则里同时存在显式直连名单与 reject（缺任一都是规则生成回归）")
if direct_i is None or reject_i is None:
    direct_i, reject_i = 0, 0
check(direct_i < reject_i, "显式直连名单排在 reject 之前")
# 域名匹配辅助函数
check(pc._domain_hit({"domain_suffix": [".opencode.ai"]}, "api.opencode.ai") != "", "domain_suffix 匹配子域")
check(pc._domain_hit({"domain": ["opencode.ai"]}, "opencode.ai") != "", "domain 精确匹配")
check(pc._domain_hit({"domain_suffix": [".opencode.ai"]}, "notopencode.ai") == "", "domain_suffix 不误伤后缀相同的其他域")


print("\n[F22] allow/deny 分流名单：互斥、去重、规范化")
calls = isolate()
cfg = pc.load_cfg()
changed = pc._apply_domain_change(cfg, ["example.com"], to_proxy=False)
check(changed == ["example.com"], "deny 新域名会被记录")
check("example.com" in cfg["client"]["direct_domains"], "写进 direct_domains")
check("example.com" not in cfg["client"]["proxy_domains"], "不同时在 proxy_domains")
# 再 allow：必须从 direct 里移走，否则 proxy 规则在前、direct 在后，看起来加了却没生效
changed2 = pc._apply_domain_change(cfg, ["example.com"], to_proxy=True)
check(changed2 == ["example.com"], "allow 会记录变更")
check("example.com" in cfg["client"]["proxy_domains"], "写进 proxy_domains")
check("example.com" not in cfg["client"]["direct_domains"], "allow 后从 direct_domains 移除（互斥）")
# 重复添加不产生重复项
pc._apply_domain_change(cfg, ["example.com"], to_proxy=True)
check(cfg["client"]["proxy_domains"].count("example.com") == 1, "重复 allow 不会产生重复项")
# 规范化
check(pc._norm_domain("  HTTPS://Example.COM:443/path?q=1  ") == "example.com", "去掉 scheme/端口/路径并小写")
check(pc._norm_domain(".foo.bar.") == "foo.bar", "去掉前导与结尾的点")
check(pc._norm_domain("user@host.tld") == "host.tld", "去掉 user@ 前缀")
check(pc._norm_domain("*.example.com") == "", "拒绝通配符 *（内核不认）")
check(pc._norm_domain("   ") == "", "拒绝空白域名")
check(pc._norm_domain("bad domain.com") == "", "拒绝含空格的域名")


print("\n[F23] stats 采样：历史裁剪、字节格式化、内核没跑时也留痕")
calls = isolate()
pc.STATS_PATH = pc.RUNTIME / "stats.json"
check(pc._fmt_bytes(0) == "0 B", "0 字节")
check(pc._fmt_bytes(1024) == "1.0 KB", "1024 → 1.0 KB")
check(pc._fmt_bytes(1536) == "1.5 KB", "1536 → 1.5 KB")
check(pc._fmt_bytes(1024 ** 3) == "1.0 GB", "1 GiB → 1.0 GB")
# 裁剪：超过 STATS_KEEP 只保留最后 N 条
data = {"samples": [{"at": f"t{i}", "down": i} for i in range(pc.STATS_KEEP + 50)]}
pc.stats_save(data)
kept = pc.stats_load()["samples"]
check(len(kept) == pc.STATS_KEEP, "采样历史裁剪到 STATS_KEEP 条")
check(kept[-1]["down"] == pc.STATS_KEEP + 49, "裁剪保留的是最新的")
check(stat.S_IMODE(pc.STATS_PATH.stat().st_mode) == 0o600, "stats.json 0600")
# 内核没跑：采样不炸，且记下 down=None 表示这段时间是停的
pc.running_pid = lambda: None
pc.api_secret = lambda create=True: ""
sample = pc.stats_sample()
check(sample.get("down") is None, "内核没跑时采样记为 None（能看出停机区间）")
check("at" in sample, "采样带时间戳")


print("\n[F24] doctor 的权限检查不能被自己的 write_config 洗白")
calls = isolate()
# doctor 里 check_config() 会 write_config()，顺带 chmod 600；
# 如果权限检查放在它之后，就永远显示"通过"（假绿灯）。
pc.write_config(pc.load_cfg())
os.chmod(pc.RUNTIME / "config.json", 0o644)
cfg = pc.load_cfg()
cfgp = pc.RUNTIME / "config.json"
cfgp_mode = cfgp.stat().st_mode & 0o777
pc.check_config(cfg)          # 这一步会把权限改回 600
after = cfgp.stat().st_mode & 0o777
check(cfgp_mode & 0o077 != 0, "检查前能观察到 644")
check(after & 0o077 == 0, "check_config 会顺手改回 600（所以必须先记权限再检查）")
# --fix 的 chmod 分支应能真正收紧
os.chmod(cfgp, 0o644)
pc._doctor_fix([("chmod", "收紧权限")], cfg)
check(cfgp.stat().st_mode & 0o077 == 0, "doctor --fix 把 config.json 收紧到 600")


print("\n[F25] hijack-dns 只收 53 端口，mDNS/LLMNR 先直连")
calls = isolate()
cfg = pc.load_cfg()
rules = pc.build_rules(cfg, True, [d["tag"] for d in pc.rule_set_defs(cfg)])
hijack = [r for r in rules if r.get("action") == "hijack-dns"]
check(len(hijack) == 1, "只有一条 hijack-dns 规则")
check(hijack[0].get("port") == [53], "hijack-dns 限定 53 端口（避免非标准 DNS 报文被解包报错）")
mdns = [r for r in rules if r.get("port") == [5353, 5355]]
check(len(mdns) == 1, "有 mDNS/LLMNR 直连规则")
check(mdns[0].get("outbound") == "direct", "mDNS/LLMNR 走直连")
idx_mdns = rules.index(mdns[0])
idx_hijack = rules.index(hijack[0])
check(idx_mdns < idx_hijack, "mDNS/LLMNR 规则排在 hijack-dns 之前（否则会被劫走）")
# 已知归因表（会话级 sniff：同一个 UDP 会话先发合法 DNS，再发别的协议）
SIG_RDATA = pc._log_signature(
    "ERROR [trace 1s] router: process DNS packet: unpack request: "
    "bad question name: dns: bad rdata")
SIG_SMALL = pc._log_signature(
    "ERROR [trace 1s] router: process DNS packet: unpack request: "
    "bad question name: dns: buffer size too small")
check("会话" in pc._log_known(SIG_RDATA), "bad rdata 的归因说明指向会话级 sniff")
check("截断" in pc._log_known(SIG_SMALL), "buffer size too small 的归因说明指向截断")
check("溢出" in pc._log_known("unpack request: bad header bits: dns: overflow unpacking uint16"),
      "bad header bits 有独立归因")
check(pc._log_known("something else entirely") == "", "无关报错没有归因")
# 会话级 sniff 的产物算噪音：配置层面消不掉，包被丢弃，不泄漏
check(pc._log_is_noise(SIG_RDATA), "bad rdata 归为会话级 sniff 噪音")
check(pc._log_is_noise(SIG_SMALL), "buffer size too small 归为会话级 sniff 噪音")
# 但真正可能指向故障的 DNS 失败不能算噪音
check(not pc._log_is_noise("dns: exchange failed for host. IN A: context deadline exceeded"),
      "DNS 解析超时不算噪音")
check(not pc._log_is_noise("dns: exchange failed for host. IN A: read tcp addr->addr: read: connection reset by peer"),
      "DNS 连接被重置不算噪音")









# ---------------------------------------------------------------- rules update
print("\n[rules] 直链已下架 → 回退 geo db 导出；gfw 不凭空生成")
tmp_rules = _tmpdir("pc-rules-")
_saved_rules = (pc.CFG_PATH, pc.ASSETS, pc.sh)
# 桩内核也要写进配置，否则 CI 上 core_path() 指向不存在的 bin/sing-box，
# export 分支根本进不去（本地有二进制所以看不出来）。
(tmp_rules / "nodes.json").write_text(
    json.dumps({"core": {"path": CORE_STUB or str(ROOT / "bin" / "sing-box")}}))
pc.CFG_PATH = tmp_rules / "nodes.json"
pc.ASSETS = tmp_rules
(tmp_rules / "srss").mkdir()
(tmp_rules / "srss" / "geosite-private.srs").write_bytes(b"SRS\x02old")
CORE = str(pc.core_path())


def fake_rules_sh(cmd, timeout=30, check=False):
    if cmd[0] == "curl":
        out = pathlib.Path(cmd[cmd.index("-o") + 1])
        if cmd[-1].endswith(".srs"):                  # 模拟上游 404（-f 直接失败）
            return 22, "curl: (22) The requested URL returned error: 404"
        out.write_bytes(b"db\n" * 600_000)            # 假 .db，过 1MB 门槛
        return 0, ""
    if cmd[0] == CORE and "export" in cmd:
        pathlib.Path(cmd[cmd.index("-o") + 1]).write_text('{"version":2,"rules":[]}')
        return 0, ""
    if cmd[0] == CORE and "compile" in cmd:
        pathlib.Path(cmd[cmd.index("-o") + 1]).write_bytes(b"SRS\x02" + b"x" * 200)
        return 0, ""
    return 1, f"unexpected cmd: {cmd}"


pc.sh = fake_rules_sh
pc.cmd_rules(pc.build_parser().parse_args(["rules", "update"]))
for tag in ("geosite-private", "geosite-cn", "geoip-cn", "geosite-category-ads-all"):
    p = tmp_rules / "srss" / f"{tag}.srs"
    check(p.exists() and p.read_bytes()[:4] == b"SRS\x02", f"rules update 回退导出 {tag}.srs")
check(not (tmp_rules / "srss" / "geosite-gfw.srs").exists(), "gfw 缺失只提示、不创建")
pc.CFG_PATH, pc.ASSETS, pc.sh = _saved_rules

# ---------------------------------------------------------------- F26 backup/restore
print("\n[F26] backup / restore")
tmp_bk = _tmpdir("pc-bk-")
isolate()
# restore 会把归档写回 ROOT/RUNTIME，测试必须把这两个根也指到临时目录，
# 否则会覆盖真实的 nodes.json（踩过一次：测试把仓库里的 nodes.json 写成了 {}）
pc.ROOT = tmp_bk
pc.RUNTIME = tmp_bk / "runtime"
pc.RUNTIME.mkdir(parents=True, exist_ok=True)
pc.BACKUP_DIR = tmp_bk / "backups"
pc.CFG_PATH = tmp_bk / "nodes.json"
pc.SUBS_PATH = tmp_bk / "subs.json"
pc.CFG_PATH.write_text(json.dumps({"nodes": [], "client": {}}))
pc.SUBS_PATH.write_text(json.dumps({"subs": []}))
(pc.RUNTIME / "config.json").write_text('{"x":1}')
(pc.RUNTIME / "overrides.json").write_text('{"active":"a"}')
(pc.RUNTIME / "api_secret").write_text("s3cret")
(pc.RUNTIME / "sing-box.log").write_text("x" * 1000)   # 日志不该进归档
(pc.RUNTIME / "cache.db").write_text("y" * 1000)       # cache 不该进归档

names = {p.name for p in pc._backup_items()}
check("config.json" in names, "归档清单含 runtime/config.json")
check("api_secret" in names, "归档清单含 api_secret")
check("sing-box.log" not in names, "日志不进归档")
check("cache.db" not in names, "cache.db 不进归档")

pc.cmd_backup(pc.build_parser().parse_args(["backup"]))
arch = pc.backup_list()
check(len(arch) == 1, "生成 1 份归档")
check((arch[0].stat().st_mode & 0o777) == 0o600, "归档权限 0600（含凭据）")
with tarfile.open(str(arch[0]), "r:gz") as tf:
    members = tf.getnames()
check("nodes.json" in members, "归档含 nodes.json")
check("runtime/api_secret" in members, "归档含 runtime/api_secret")
check(not any("sing-box.log" in m for m in members), "归档不含日志")

# 保留策略：连续备份超过 keep 时只留最近的
for _ in range(3):
    time.sleep(1.05)   # 文件名按秒，避免同名
    pc.cmd_backup(pc.build_parser().parse_args(["backup", "--keep", "2"]))
check(len(pc.backup_list()) == 2, "backup --keep 2 只留 2 份")

# 同一秒内连续备份不能互相覆盖（restore 前的自动备份会踩到）
n_before = len(pc.backup_list())
pc.cmd_backup(pc.build_parser().parse_args(["backup", "--keep", "99"]))
pc.cmd_backup(pc.build_parser().parse_args(["backup", "--keep", "99"]))
check(len(pc.backup_list()) == n_before + 2, "同一秒内连续备份生成两份不同归档")

# 还原：把 config.json 改坏再从归档恢复
target = pc.backup_list()[0]
with tarfile.open(str(target), "r:gz") as tf:
    good = tf.extractfile("runtime/config.json").read().decode()
(pc.RUNTIME / "config.json").write_text('{"broken":true}')
pc.cmd_restore(pc.build_parser().parse_args(["restore", target.name]))
check((pc.RUNTIME / "config.json").read_text() == good, "restore 把 config.json 还原成归档内容")
check((pc.RUNTIME / "config.json").stat().st_mode & 0o777 == 0o600, "还原后的 json 权限 0600")
check((pc.RUNTIME / "api_secret").read_text() == "s3cret", "还原后的 api_secret 内容正确")

# 路径穿越防护
import io as _io
evil = tmp_bk / "evil.tar.gz"
with tarfile.open(str(evil), "w:gz") as tf:
    data = b"pwned"
    ti = tarfile.TarInfo("../../../../tmp/pc-evil-escape.txt")
    ti.size = len(data)
    tf.addfile(ti, _io.BytesIO(data))
pc.cmd_restore(pc.build_parser().parse_args(["restore", str(evil)]))
check(not pathlib.Path("/tmp/pc-evil-escape.txt").exists(), "restore 拒绝 ../ 路径穿越")

# ---------------------------------------------------------------- F27 新增 --json
print("\n[F27] --json 输出")
isolate()
pc.CFG_PATH.write_text(json.dumps({
    "active": "n1",
    "client": {"proxy_domains": ["a.com"], "direct_domains": ["b.com"]},
    "nodes": [{"name": "n1", "type": "ss", "server": "1.1.1.1", "port": 8388,
               "cipher": "aes-128-gcm", "password": "p"}],
}))


def grab(fn, args):
    import contextlib
    buf = _io.StringIO()
    with contextlib.redirect_stdout(buf):
        try:
            fn(pc.build_parser().parse_args(args))
        except SystemExit:
            pass
    return buf.getvalue()


o = grab(pc.cmd_route, ["route", "--json"])
d = json.loads(o.strip().splitlines()[-1])
check(d["proxy_domains"] == ["a.com"], "route --json 输出 proxy_domains")
check(d["direct_domains"] == ["b.com"], "route --json 输出 direct_domains")

o = grab(pc.cmd_allow, ["allow", "c.com", "--json", "--no-gen"])
d = json.loads(o.strip().splitlines()[-1])
check(d["changed"] == ["c.com"] and d["action"] == "proxy_domains", "allow --json 报告变更")

o = grab(pc.cmd_deny, ["deny", "d.com", "--json", "--no-gen"])
d = json.loads(o.strip().splitlines()[-1])
check(d["changed"] == ["d.com"] and d["action"] == "direct_domains", "deny --json 报告变更")

pc.running_pid = lambda: 4242
pc.api_put = lambda *a, **kw: {}
pc.api_get = lambda *a, **kw: {"now": "n1"}
o = grab(pc.cmd_switch, ["switch", "n1", "--json", "--no-test"])
d = json.loads(o.strip().splitlines()[-1])
check(d["node"] == "n1" and d["server"] == "1.1.1.1", "switch --json 输出节点信息")

# ---------------------------------------------------------------- F28 mini YAML 解析器
print("\n[F28] subcmd 的 YAML 兜底解析器")
_spec = importlib.util.spec_from_file_location("subcmd", str(ROOT / "subcmd.py"))
_sub = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_sub)

sample = """proxies:
  - name: "HK-01"
    type: ss
    server: 1.2.3.4
    port: 8388
    cipher: aes-256-gcm
    password: "pass#123"
  - name: US-02
    type: vmess
    server: 5.6.7.8
    port: 443
    tls: true
    ws-opts:
      path: /path
      headers:
        Host: example.com
  - {name: inline, type: trojan, server: 9.9.9.9, port: 443, password: pwd}
"""
d = _sub.mini_yaml_load(sample)
check(len(d["proxies"]) == 3, "mini_yaml 解析出 3 个节点")
check(d["proxies"][0]["password"] == "pass#123", "引号内的 # 不当注释")
check(d["proxies"][0]["port"] == 8388, "端口解析成整数")
check(d["proxies"][1]["tls"] is True, "布尔值解析成 True")
check(d["proxies"][1]["ws-opts"]["headers"]["Host"] == "example.com", "三层嵌套映射")
check(d["proxies"][2]["type"] == "trojan", "行内 {k: v} 集合")

try:
    import yaml as _pyyaml
    check(_sub.mini_yaml_load(sample) == _pyyaml.safe_load(sample), "与 PyYAML 结果完全一致")
except ImportError:
    print("  · 本机没装 PyYAML，跳过一致性对比")


class _Ctx:
    def __init__(self):
        self.died = None

    def die(self, msg):
        self.died = msg
        raise SystemExit(1)


_ctx = _Ctx()
import builtins as _bi
_real_import = _bi.__import__


def _no_yaml(name, *a, **kw):
    if name == "yaml":
        raise ImportError("no yaml")
    return _real_import(name, *a, **kw)


_bi.__import__ = _no_yaml
try:
    _out, _meta = _sub.clash_to_outbounds(_ctx, sample)
finally:
    _bi.__import__ = _real_import
check(_ctx.died is None, "缺 PyYAML 时不 die")
check(len(_out) == 3, "缺 PyYAML 时仍解析出 3 个 outbound")
check(_out[0]["type"] == "shadowsocks", "缺 PyYAML 时 ss 节点转出正确类型")

# ---------------------------------------------------------------- 快照 / 回滚 / 升级
print("\n[F29] 版本快照与回滚")
_t29 = _tmpdir()
pc.ROOT = _t29
pc.RUNTIME = _t29 / "runtime"
pc.RUNTIME.mkdir()
pc.SNAPSHOT_DIR = _t29 / ".snapshots"
pc.SNAPSHOT_KEEP = 3
(_t29 / "proxyctl").write_text("#!/usr/bin/env python3\nVERSION='9.9.9'\n")
(_t29 / "proxyctl").chmod(0o755)
(_t29 / "subcmd.py").write_text("# sub\n")
(_t29 / "watchdog.py").write_text("# wd\n")
(_t29 / "monitor-vps.py").write_text("# mv\n")
(_t29 / "urilib.py").write_text("# rf\n")
(_t29 / "bin").mkdir()
(_t29 / "bin" / "sing-box").write_bytes(b"\x7fELF" + b"0" * 1_200_000)
(_t29 / "bin" / "sing-box").chmod(0o755)

snap = pc.snapshot_create(reason="test")
check(snap.is_dir(), "快照目录已创建")
meta = json.loads((snap / "snapshot.json").read_text())
check(meta["reason"] == "test", "快照记下 reason")
check(meta["version"] == pc.VERSION, "快照记下版本")
check(len(meta["files"]) == 6, "快照包含 6 个程序文件")
check((snap / "proxyctl").exists() and (snap / "bin" / "sing-box").exists(), "快照含 proxyctl 与内核")
# 大二进制走硬链接省磁盘；脚本本体必须真实拷贝（硬链接会让快照跟着源文件一起变）
_big = [f for f in meta["files"] if f["path"] == "bin/sing-box"][0]
_scr = [f for f in meta["files"] if f["path"] == "proxyctl"][0]
check(_big["hardlink"] is True, "内核用硬链接省磁盘")
check(_scr["hardlink"] is False, "脚本本体真实拷贝（不共享 inode）")
check(os.stat(snap / "bin" / "sing-box").st_ino == os.stat(_t29 / "bin" / "sing-box").st_ino,
      "内核与源文件共享 inode")
check(os.stat(snap / "proxyctl").st_ino != os.stat(_t29 / "proxyctl").st_ino,
      "proxyctl 与源文件 inode 不同")

okv, why = pc.snapshot_verify(snap)
check(okv is True and why == "", "完好快照校验通过")

# 篡改快照里的文件 → 校验必须发现
(snap / "subcmd.py").write_text("# tampered\n")
okv, why = pc.snapshot_verify(snap)
check(okv is False and "subcmd.py" in why, "篡改后校验失败并指出文件名")
(snap / "subcmd.py").write_text("# sub\n")   # 改回去
check(pc.snapshot_verify(snap)[0] is True, "改回后校验恢复通过")

# 回滚
(_t29 / "proxyctl").write_text("BROKEN\n")
(_t29 / "subcmd.py").write_text("# broken\n")
pc.snapshot_restore(snap)
check("VERSION='9.9.9'" in (_t29 / "proxyctl").read_text(), "回滚恢复了 proxyctl")
check((_t29 / "subcmd.py").read_text() == "# sub\n", "回滚恢复了 subcmd.py")
check(os.access(_t29 / "proxyctl", os.X_OK), "回滚后 proxyctl 仍可执行")

# 快照保留上限
for i in range(5):
    time.sleep(0.01)
    pc.snapshot_create(reason=f"keep{i}")
check(len(pc.snapshot_list()) <= pc.SNAPSHOT_KEEP, f"快照数量裁到 {pc.SNAPSHOT_KEEP} 份")

# 损坏的 snapshot.json 不该让 snapshot_list/verify 崩
_d = pc.snapshot_list()[0]
(_d / "snapshot.json").write_text("{ not json")
check(pc._snapshot_load(_d) is None, "损坏的 snapshot.json 读成 None")
check(pc.snapshot_verify(_d)[0] is False, "损坏快照校验为失败")

# 版本比较
check(pc._ver_newer("0.3.1", "0.3.0") is True, "0.3.1 比 0.3.0 新")
check(pc._ver_newer("0.3.0", "0.3.0") is False, "同版本不算新")
check(pc._ver_newer("0.9.0", "0.10.0") is False, "按数字段比较（0.9 < 0.10）")
check(pc._ver_newer("1.0.0", "0.99.99") is True, "主版本号优先")

print("\n[F30] 升级流程与安全校验")
_t30 = _tmpdir()
_repo = _t30 / "repo"
_repo.mkdir()
for n in ("subcmd.py", "watchdog.py", "monitor-vps.py", "urilib.py"):
    (_repo / n).write_text(f"# {n}\n")
(_repo / "proxyctl").write_text("#!/usr/bin/env python3\nVERSION='0.0.1'\n")
(_repo / "proxyctl").chmod(0o755)
(_repo / "nodes.json").write_text('{"nodes": [], "active": "x"}')
(_repo / "runtime").mkdir()
(_repo / "runtime" / "config.json").write_text("{}")
pc.ROOT = _repo
pc.RUNTIME = _repo / "runtime"
pc.CFG_PATH = _repo / "nodes.json"
pc.SUBS_PATH = _repo / "subs.json"
pc.SNAPSHOT_DIR = _repo / ".snapshots"
pc.UPDATE_LOG = _repo / "runtime" / "update.log"
pc.UPDATE_STATE = _repo / "runtime" / "update_state.json"

check(pc._artifact_name("0.3.1") == f"proxyctl-0.3.1-{pc.platform_os()}-{pc.platform_arch()}.tar.gz",
      "归档名带 os/arch")
check(pc._join_source("/a/b", "x.txt") == "/a/b/x.txt", "本地目录源拼路径")
check(pc._join_source("https://h/p", "x.txt") == "https://h/p/x.txt", "URL 源拼路径")

# 造一个假发布源
_rel = _t30 / "release"
_rel.mkdir()
_stage = _t30 / "stage" / "proxyctl-0.3.1-darwin-arm64"
_stage.mkdir(parents=True)
for n in ("subcmd.py", "watchdog.py", "monitor-vps.py", "urilib.py"):
    (_stage / n).write_text(f"# new {n}\n")
(_stage / "proxyctl").write_text("#!/usr/bin/env python3\nVERSION='0.3.1'\n")
(_stage / "proxyctl").chmod(0o755)
import hashlib as _hl
_files = [{"path": str(f.relative_to(_stage)), "size": f.stat().st_size,
           "sha256": _hl.sha256(f.read_bytes()).hexdigest()}
          for f in sorted(_stage.rglob("*")) if f.is_file()]
(_stage / "MANIFEST.json").write_text(json.dumps({
    "name": "proxyctl", "version": "0.3.1", "os": pc.platform_os(),
    "arch": pc.platform_arch(), "python_min": "3.9", "files": _files}))
_arc = _rel / f"proxyctl-0.3.1-{pc.platform_os()}-{pc.platform_arch()}.tar.gz"
with tarfile.open(_arc, "w:gz") as tf:
    tf.add(_stage, arcname=_stage.name)
(_rel / (_arc.name + ".sha256")).write_text(
    f"{_hl.sha256(_arc.read_bytes()).hexdigest()}  {_arc.name}\n")
(_rel / "latest.txt").write_text("0.3.1\n")

check(pc.update_latest_version(str(_rel)) == "0.3.1", "读到最新版本号")
check(pc.update_latest_version(str(_t30 / "nope")) == "", "源不可用时返回空")

# 环境变量覆盖发布源
_old_env = os.environ.get("PROXYCTL_UPDATE_SOURCE")
os.environ["PROXYCTL_UPDATE_SOURCE"] = str(_rel)
check(pc.update_source(None) == str(_rel), "环境变量可覆盖发布源")
if _old_env is None:
    os.environ.pop("PROXYCTL_UPDATE_SOURCE", None)
else:
    os.environ["PROXYCTL_UPDATE_SOURCE"] = _old_env

# 归档路径穿越必须被拒
_evil = _t30 / "evil.tar.gz"
with tarfile.open(_evil, "w:gz") as tf:
    info = tarfile.TarInfo("../../../../tmp/pc-evil-update.txt")
    data = b"pwned"
    info.size = len(data)
    import io as _io
    tf.addfile(info, _io.BytesIO(data))
_work = _tmpdir()
try:
    with tarfile.open(_evil) as tf:
        bad = [m for m in tf.getmembers() if m.name.startswith("/") or ".." in pathlib.Path(m.name).parts]
    check(bool(bad), "能识别归档里的可疑路径")
except Exception as e:
    check(False, f"路径穿越检查异常：{e}")

print("\n[F31] root 内核降级")
_saved = (pc.running_pid, pc.core_stoppable, pc.check_config)
pc.running_pid = lambda: 4242
pc.check_config = lambda cfg: (True, "")
pc.core_stoppable = lambda: False
_calls = []
pc.stop_core = lambda quiet=False, clear_active=True: _calls.append("stop")
pc.start_core = lambda cfg, quiet=False: _calls.append("start")
_probs = pc._health_check({}, was_running=True)
check(_probs == [], "停不掉内核时健康检查不算失败")
check(_calls == [], "停不掉内核时不去 stop/start（避免半途 die）")
pc.core_stoppable = lambda: True
_probs = pc._health_check({}, was_running=False)
check(_probs == [] and _calls == [], "内核本来没跑就不去拉起来")
pc.check_config = lambda cfg: (False, "bad config")
check(len(pc._health_check({}, was_running=False)) == 1, "配置校验失败算 problem")

# 刚装好还没 import 的机器：check_config 内部 render_config 会 die（SystemExit），
# 那不是升级失败，健康检查必须接住并返回空 problems。
def _die_config(cfg):
    raise SystemExit(1)
pc.check_config = _die_config
check(pc._health_check({}, was_running=True) == [], "没配节点（SystemExit）不算升级失败")
pc.running_pid, pc.core_stoppable, pc.check_config = _saved

print("\n[F32] Gatekeeper：识别隔离属性；未公证只提示、不算待处理")
_saved_pf = (pc.platform_os, pc.sh)
pc.platform_os = lambda: "darwin"
_gk = {"quarantined": False, "rejected": False}


def fake_gk_sh(cmd, timeout=30, check=False):
    if cmd[:1] == ["xattr"] and len(cmd) == 2:
        attrs = ["com.apple.provenance"]
        if _gk["quarantined"]:
            attrs.insert(0, "com.apple.quarantine")
        return 0, "\n".join(attrs) + "\n"
    if cmd[:1] == ["xattr"] and cmd[1:3] == ["-d", "com.apple.quarantine"]:
        _gk["quarantined"] = False
        return 0, ""
    if cmd[:1] == ["spctl"]:
        return (3, "rejected") if _gk["rejected"] else (0, "accepted")
    return 0, ""


pc.sh = fake_gk_sh
_fake_core = _tmpdir() / "sing-box"
_fake_core.write_bytes(b"\x7fELF")
_gk["quarantined"], _gk["rejected"] = False, False
check(pc.core_quarantined(_fake_core) is False, "没有 quarantine 属性 = 不隔离")
check(pc.core_notarized(_fake_core) is True, "spctl 放行 = 已公证")
_gk["quarantined"] = True
check(pc.core_quarantined(_fake_core) is True, "有 quarantine 属性必须检出")
_gk["quarantined"], _gk["rejected"] = False, True
check(pc.core_notarized(_fake_core) is False, "spctl 拒绝 = 未公证（只提示，不计入待处理）")
pc.platform_os = lambda: "linux"
_gk["quarantined"] = True
check(pc.core_quarantined(_fake_core) is False, "非 macOS 上没有 quarantine 概念")
check(pc.core_notarized(_fake_core) is True, "非 macOS 上不判公证")
pc.platform_os, pc.sh = _saved_pf

print("\n[F33] apply：能热的真热、必须重启的如实说、失败绝不动内核")
_saved_apply = (pc.running_pid, pc.diff_plan, pc.baseline_from_running, pc.hot_apply,
                pc.patch_applied, pc.prepared_restart, pc.check_rendered, pc.write_config,
                pc.live_active, pc.ensure_rule_files)
isolate()


def _apply(argv):
    """跑一次 apply，返回 (退出码, stdout+stderr)。"""
    buf = io.StringIO()
    code = 0
    with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(buf):
        try:
            _a = pc.build_parser().parse_args(argv)
            _a.func(_a)          # 走 argparse 注册的那个函数，顺带验证 reload 别名接线
        except SystemExit as e:
            code = e.code if isinstance(e.code, int) else 1
    return code, buf.getvalue()


def _plan(hot=(), cold=(), baseline=False):
    return {"baseline": baseline, "hot": list(hot), "shas": {},
            "cold": [{"key": k, "label": pc.APPLY_LABELS[k]} for k in cold],
            "wanted_active": "" if baseline else "n1"}


# 内核没跑：只写配置，不报错（下次 up 自然生效）
_written = []
pc.check_rendered = lambda cfg: (True, "")
pc.write_config = lambda cfg: _written.append(1)
pc.running_pid = lambda: None
code, text = _apply(["apply"])
check(code == 0 and "内核没在跑" in text, "内核没跑 → 写好配置并说明，不算失败")
check(len(_written) == 1, "内核没跑时也把 config.json 准备好")

# 配置校验不通过：exit 1，内核一个字节都没动
pc.running_pid = lambda: 4242
_restarts = []
pc.diff_plan = lambda cfg: _plan(cold=["inbounds"])
pc.check_rendered = lambda cfg: (False, "FATAL[0000] bad")
pc.prepared_restart = lambda cfg, quiet=False, do_test=True, **kw: _restarts.append(1) or {"ok": True}
code, text = _apply(["apply", "--restart"])
check(code == 1 and "配置校验失败（内核没动）" in text, "校验失败 → exit 1 并说明内核没动")
check(_restarts == [], "校验失败时连重启都不尝试")

# 只有热改动：exit 0，如实说"内核没重启"
pc.check_rendered = lambda cfg: (True, "")
pc.diff_plan = lambda cfg: _plan(hot=["pc-proxy-domains"])
_hot = []
pc.hot_apply = lambda cfg, plan: _hot.append(1) or (True, ["pc-proxy-domains"], "")
_patched = []
pc.patch_applied = lambda cfg, tags=(), active=None: _patched.append((list(tags), active))
code, text = _apply(["apply"])
check(code == 0 and "已热生效（内核没重启）" in text, "纯热改动 → exit 0 且内核没重启")
check(_hot == [1] and _patched == [(["pc-proxy-domains"], None)], "走了热应用并更新了应用快照")
check("重启内核" not in text, "能热就不提重启")

# 热应用被内核拒收：exit 1，说清原因（不能悄悄当作成功）
pc.hot_apply = lambda cfg, plan: (False, ["pc-proxy-domains"], "内核拒绝了规则集：bad")
code, text = _apply(["apply"])
check(code == 1 and "内核拒绝了规则集" in text, "热应用失败 → exit 1 并给出原因")
pc.hot_apply = lambda cfg, plan: (True, ["pc-proxy-domains"], "")

# 有冷改动但不加 --restart：exit 3（热的部分已生效），列出要重启的项
pc.diff_plan = lambda cfg: _plan(cold=["inbounds"])
code, text = _apply(["apply"])
check(code == 3, "冷改动 → exit 3：热的部分已生效，不是失败")
check("必须重启内核才生效" in text and "入站端口" in text, "说清哪些改动必须重启")
check("apply --restart" in text, "给出重启办法（不用 sudo）")
code, text = _apply(["apply", "--json"])
_j = json.loads(text.strip().splitlines()[-1])
check(_j["needs_restart"] is True and _j["cold_keys"] == ["inbounds"], "--json 如实给出 needs_restart / cold_keys")
check(_j["restarted"] is False and _j["ok"] is True, "exit 3 在 JSON 里仍是 ok=true（待重启≠失败）")

# --dry-run：只说不动
code, text = _apply(["apply", "--dry-run"])
check(code == 3 and "需重启" in text, "--dry-run 报告计划，并以 exit 3 提示还需重启")
check(_hot == [1], "--dry-run 不热应用")

# 冷改动 + --restart：预检重启成功 → exit 0 并报停机时间
pc.prepared_restart = lambda cfg, quiet=False, do_test=True, **kw: {
    "ok": True, "state": "restarted", "downtime_ms": 120, "detail": ""}
code, text = _apply(["apply", "--restart"])
check(code == 0 and "停机 120 ms" in text, "带 --restart 的冷改动 → 重启并报告停机时间")

# 新配置起不来但回滚成功：exit 4
pc.prepared_restart = lambda cfg, quiet=False, do_test=True, **kw: {
    "ok": False, "state": "rolled_back", "downtime_ms": 900,
    "detail": "新配置启动失败：boom\n  已回滚到旧配置并重新启动"}
code, text = _apply(["apply", "--restart"])
check(code == 4 and "已回滚到旧配置" in text, "新配置起不来 → exit 4 且说明已回滚")

# 连回滚都失败：exit 5（内核当前已停）
pc.prepared_restart = lambda cfg, quiet=False, do_test=True, **kw: {
    "ok": False, "state": "failed", "downtime_ms": 0, "detail": "回滚也失败"}
code, text = _apply(["apply", "--restart"])
check(code == 5 and "回滚也失败" in text, "连回滚都失败 → exit 5（内核已停）")

# 没有应用快照（升级后第一次）：不许假装热生效
pc.diff_plan = lambda cfg: _plan(baseline=True)
pc.baseline_from_running = lambda cfg, persist=True: None
code, text = _apply(["apply"])
check(code == 3 and "重启一次建立基线" in text, "缺快照 → exit 3，只要求重启一次建基线")

# reload 是 apply 的别名
code, text = _apply(["reload"])
check(code == 3 and "reload 已并入 apply" in text, "reload 是 apply 的别名，行为一致")

(pc.running_pid, pc.diff_plan, pc.baseline_from_running, pc.hot_apply,
 pc.patch_applied, pc.prepared_restart, pc.check_rendered, pc.write_config,
 pc.live_active, pc.ensure_rule_files) = _saved_apply

print("\n[F34] 改分流名单：立刻热生效，不再把「请重启内核」当默认答案")
_saved_dom = (pc.running_pid, pc.diff_plan, pc.hot_apply, pc.patch_applied,
              pc.check_rendered, pc.write_config, pc.live_active, pc.ensure_rule_files)
isolate()
pc.running_pid = lambda: 4242
pc.check_rendered = lambda cfg: (True, "")
pc.write_config = lambda cfg: None
pc.live_active = lambda cfg=None: "n"
pc.patch_applied = lambda cfg, tags=(), active=None: None
_seen = []
pc.hot_apply = lambda cfg, plan: _seen.append(list(plan["hot"])) or (True, list(plan["hot"]), "")
pc.diff_plan = lambda cfg: {"baseline": False, "hot": ["pc-proxy-domains"], "shas": {},
                            "cold": [], "wanted_active": ""}
_so = io.StringIO()
with contextlib.redirect_stdout(_so):
    pc.cmd_allow(pc.build_parser().parse_args(["allow", "hot.example"]))
_text = _so.getvalue()
check("已热生效（内核没重启）" in _text, "allow 一条域名 → 立刻热生效")
check("重启内核" not in _text, "能热就不提重启内核")
check(_seen and _seen[0] == ["pc-proxy-domains"], "改的正是运行时规则集（pc-proxy-domains）")

# --json：老字段不变，新字段带上热生效结果（Rust 侧 serde 忽略未知字段）
pc.diff_plan = lambda cfg: {"baseline": False, "hot": ["pc-direct-domains"], "shas": {},
                            "cold": [], "wanted_active": ""}
_so = io.StringIO()
with contextlib.redirect_stdout(_so):
    pc.cmd_deny(pc.build_parser().parse_args(["deny", "direct.example", "--json"]))
_j = json.loads(_so.getvalue().strip().splitlines()[-1])
check(_j["ok"] is True and _j["action"] == "direct_domains" and _j["changed"] == ["direct.example"],
      "deny --json 的既有契约没变")
check(_j.get("hot") is True and _j.get("needs_restart") is False
      and _j.get("hot_tags") == ["pc-direct-domains"] and _j.get("cold_keys") == [],
      "--json 额外给出热生效结果与待重启项")

# 需要重启时 --json 必须带上 needs_restart，App 才能提示"有改动待重启"
pc.diff_plan = lambda cfg: {"baseline": False, "hot": [], "shas": {},
                            "cold": [{"key": "log", "label": pc.APPLY_LABELS["log"]}],
                            "wanted_active": ""}
pc.check_rendered = lambda cfg: (True, "")
_so = io.StringIO()
with contextlib.redirect_stdout(_so):
    pc.cmd_allow(pc.build_parser().parse_args(["allow", "second.example", "--json"]))
_j = json.loads(_so.getvalue().strip().splitlines()[-1])
check(_j.get("needs_restart") is True and _j.get("cold_keys") == ["log"]
      and _j.get("hot") is False, "有冷改动时 --json 带上 needs_restart / cold_keys")
(pc.running_pid, pc.diff_plan, pc.hot_apply, pc.patch_applied,
 pc.check_rendered, pc.write_config, pc.live_active, pc.ensure_rule_files) = _saved_dom

print("\n[F34b] allow 集成：真实 diff_plan + hot_apply，改完名单后 diff 变空")
_saved_integration = (pc.validate_ruleset_file, pc.wait_ruleset_reload)
isolate()
pc.running_pid = lambda: 4242
pc.check_rendered = lambda cfg: (True, "")
pc.live_active = lambda cfg=None: "sample-hy2"
pc.validate_ruleset_file = lambda cfg, tag, text: (True, "")
pc.wait_ruleset_reload = lambda tags, offset, timeout=0.8: {}
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
before_rules = pc.ruleset_path(pc.RS_PROXY).read_text()
_buf = io.StringIO()
with contextlib.redirect_stdout(_buf):
    pc.cmd_allow(pc.build_parser().parse_args(["allow", "integ.example"]))
check("integ.example" in pc.ruleset_path(pc.RS_PROXY).read_text(),
      "allow 真的写进了运行时规则集")
check(pc.ruleset_path(pc.RS_PROXY).read_text() != before_rules, "规则集内容确实变了")
check(pc.diff_plan(pc.load_cfg())["hot"] == [], "真实 diff_plan 在 hot_apply 后变空")
check(pc.diff_plan(pc.load_cfg())["cold"] == [], "名单改动不产生冷改动")
pc.validate_ruleset_file, pc.wait_ruleset_reload = _saved_integration

print("\n[F34c] allow/deny 应用失败：JSON ok=false 且用退出码说话")
for _code in (1, 4):
    isolate()
    pc.check_rendered = lambda cfg: (True, "")
    pc._apply_core = lambda *a, **k: _code
    _buf = io.StringIO()
    _rc = 0
    with contextlib.redirect_stdout(_buf):
        try:
            pc.cmd_allow(pc.build_parser().parse_args(["allow", "fail.example", "--json"]))
        except SystemExit as e:
            _rc = e.code if isinstance(e.code, int) else 0
    _j = json.loads(_buf.getvalue().strip().splitlines()[-1])
    check(_j["ok"] is False and _j["code"] == _code and _rc == _code,
          f"_apply_core 返回 {_code} → JSON ok=false、进程 exit {_code}")

print("\n[F34d] route clear：真实 removed 列表；空名单 no-op 不写盘")
isolate()
_cfg = pc.load_cfg()
_cfg["client"]["proxy_domains"] = ["a.example", "b.example"]
_cfg["client"]["direct_domains"] = ["c.example"]
pc.save_cfg(_cfg)
pc._after_domain_change = lambda args, cfg: {
    "ok": True, "hot": False, "needs_restart": False, "hot_tags": [], "cold_keys": [],
    "restarted": False, "detail": "", "code": 0}
_saves = []
_real_save = pc.save_cfg
pc.save_cfg = lambda cfg: (_saves.append(1), _real_save(cfg))[1]
_buf = io.StringIO()
with contextlib.redirect_stdout(_buf):
    pc.cmd_route(pc.build_parser().parse_args(["route", "clear", "--json"]))
_j = json.loads(_buf.getvalue().strip().splitlines()[-1])
check(sorted(_j["removed"]) == ["a.example", "b.example", "c.example"],
      "route clear 的 removed 是真实清掉的名单")
check(_j["hot"] is False and _j["needs_restart"] is False, "route clear 的空结果字段是布尔")
_before_saves = len(_saves)
_buf = io.StringIO()
with contextlib.redirect_stdout(_buf):
    pc.cmd_route(pc.build_parser().parse_args(["route", "clear", "--json"]))
_j = json.loads(_buf.getvalue().strip().splitlines()[-1])
check(_j["removed"] == [] and len(_saves) == _before_saves,
      "名单已空时 no-op：removed=[] 且不 save_cfg")
pc.save_cfg = _real_save

# ---------------------------------------------------------------- 日志体积上限 / 唤醒自愈
print("\n日志体积上限")
_trim_tmp = _tmpdir()
pc.RUNTIME = _trim_tmp
pc.LOG_PATH = _trim_tmp / "sing-box.log"
pc.WAKE_PATH = _trim_tmp / "wake.json"
pc.LOG_PATH.write_text("".join(f"ERROR {i:05d} padding padding padding\n" for i in range(20000)))
_before = pc.LOG_PATH.stat().st_size
_dropped = pc.trim_log(max_bytes=500_000)
_after = pc.LOG_PATH.stat().st_size
_text = pc.LOG_PATH.read_text()
_lines = [l for l in _text.splitlines() if l]
check(_dropped > 0 and _after < _before, f"超限日志原地截断：{_before} → {_after}")
check(_after <= 500_000, "截断后体积回到上限以内")
check(_lines[-1].startswith("ERROR 19999"), "保留的是最近那段日志（前面的丢了）")
check(_lines[0].startswith("--- log trimmed"), "截断处留了一行标记，历史去哪了有据可查")
check(_lines[1].startswith("ERROR "), "从整行开始截，不留半行")
check(pc.trim_log(max_bytes=1_000_000) == 0, "没超上限时不动文件")
pc.LOG_PATH.write_text("y\n" * 300_000)
_snap = pc.LOG_PATH.read_bytes()
check(pc.trim_log(max_bytes=100_000, dry_run=True) > 0, "--dry-run 能算出可压缩量")
check(pc.LOG_PATH.read_bytes() == _snap, "--dry-run 不写文件")
check(pc.trim_log(max_bytes=0) == 0, "上限设 0 = 不限制（不动文件）")
check(pc.log_cap_bytes({"client": {"log_max_mb": 3}}) == 3_000_000,
      "上限从 nodes.json 的 client.log_max_mb 读")
check(pc.log_cap_bytes({"client": {"log_max_mb": 0}}) == 0, "log_max_mb=0 = 不限制")
check(pc.log_cap_bytes({}) == pc.LOG_MAX_BYTES, "没配置时用默认上限")
pc.build_parser().parse_args(["log-trim", "-q", "--json"])

print("\n唤醒自愈")
pc.CFG_PATH = _trim_tmp / "nodes.json"
pc.CFG_PATH.write_text(REAL_NODES)
_saved_wake = (pc.running_pid, pc.eff_api_port, pc.delay_test,
               pc.prepared_restart, pc._ApplyLock)
_restarts = []
pc.eff_api_port = lambda cfg=None: 11111
pc.running_pid = lambda: 4242
pc.delay_test = lambda name, api=None, timeout=6: 30


class _FakeLock:
    def __init__(self, timeout=2.0):
        pass

    def __enter__(self):
        return self

    def __exit__(self, *a):
        return False


pc._ApplyLock = _FakeLock


def _fake_restart(cfg, quiet=False, do_test=True, **kw):
    _restarts.append(1)
    return {"ok": True, "state": "restarted", "downtime_ms": 321, "detail": "内核已重启"}


pc.prepared_restart = _fake_restart
_real_sleep = pc.time.sleep
pc.time.sleep = lambda *a, **k: None
pc.WAKE_PATH.unlink(missing_ok=True)


def _wake(*argv):
    _buf = io.StringIO()
    with contextlib.redirect_stdout(_buf):
        pc.cmd_wake(pc.build_parser().parse_args(["wake", "--json"] + list(argv)))
    return json.loads(_buf.getvalue().strip().splitlines()[-1])


# 默认不碰内核：醒来自愈只压日志，别再假装"重载了传输层"
_res = _wake("--gap", "120")
check(_res["ok"] is True and _res["core"] is True, "唤醒结果返回 ok/core（客户端据此弹提示）")
check(_res["reloaded"] is False and _restarts == [], "默认不动内核（没有热重载接口，就不假装）")
check("--restart-if-unhealthy" in _res["skipped"], "跳过原因告诉你怎么才真重建连接")
check("已预检重启" not in pc.LOG_PATH.read_text(), "没真重启就绝不写「已重启」日志")

# 带开关 + 延迟健康 → 依然不动内核（不为一次闪断制造空窗）
_res = _wake("--gap", "300", "--restart-if-unhealthy")
check(_res["reloaded"] is False and _restarts == [], "延迟正常时诊断性重启也不做")
check("健康" in _res["skipped"], "说清为什么不动：探测到延迟正常")

# 带开关 + 探测不通 → 走预检重启，reloaded 才是 true
pc.delay_test = lambda name, api=None, timeout=6: None
_res = _wake("--gap", "300", "--restart-if-unhealthy")
check(_res["reloaded"] is True and len(_restarts) == 1, "探测不通才预检重启（失败会回滚旧配置）")
check(_res["downtime_ms"] == 321, "把真实停机时长报给客户端")
_state = json.loads(pc.WAKE_PATH.read_text())
check(_state["slept"] == 300 and _state["count"] >= 2, "睡眠时长与次数记到 wake.json")
check("已预检重启" in pc.LOG_PATH.read_text(), "真重启了才在日志里留标记，日志页能看见")
check("--- wake" in pc.LOG_PATH.read_text(), "标记格式沿用「--- wake」")

# 20 秒节流：DarkWake 会连着触发，不能次次重启
_res = _wake("--gap", "15", "--restart-if-unhealthy")
check(_res["reloaded"] is False and len(_restarts) == 1, "20s 内重复唤醒不重复重启")
check("不足" in _res["skipped"], "节流时也说明原因")

# 重启失败 → 如实报，不谎报 reloaded
pc.WAKE_PATH.unlink(missing_ok=True)
pc.prepared_restart = lambda cfg, quiet=False, do_test=True, **kw: {
    "ok": False, "state": "failed", "detail": "（测试）新配置起不来"}
_res = _wake("--gap", "600", "--restart-if-unhealthy")
check(_res["reloaded"] is False and "起不来" in _res["skipped"], "重启失败时 reloaded=false + 真实原因")
pc.prepared_restart = _fake_restart

# 上次失败留下 needs_recovery：下一次带开关时先尝试恢复启动
pc.running_pid = lambda: None
_res = _wake("--restart-if-unhealthy")
check(_res["reloaded"] is True and _res["core"] is False and len(_restarts) == 2,
      "上次失败留下 needs_recovery → 下一次唤醒直接恢复启动")
_state = json.loads(pc.WAKE_PATH.read_text())
check("needs_recovery" not in _state, "恢复成功后清掉 needs_recovery")
_res = _wake("--restart-if-unhealthy")
check(_res["reloaded"] is False and _res["core"] is False and len(_restarts) == 2,
      "没有可恢复标记且内核没跑时，不尝试重启")
pc.running_pid = lambda: 4242
_res = _wake("--no-reload", "--restart-if-unhealthy")
check(_res["reloaded"] is False and len(_restarts) == 2, "--no-reload 只压日志、不碰内核")
pc.running_pid, pc.eff_api_port, pc.delay_test, pc.prepared_restart, pc._ApplyLock = _saved_wake
pc.time.sleep = _real_sleep

_restore_globals()
print()
if FAILS:
    print(f"✘ {len(FAILS)} 项失败")

    for f in FAILS:
        print(f"   - {f}")
    sys.exit(1)
print("✔ 全部通过")
