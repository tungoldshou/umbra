#!/usr/bin/env python3
"""TUN / DNS 防泄漏补丁的回归测试。

不碰真实系统：所有 networksetup / sing-box / 进程操作都被替换成桩。
跑法：python3 tests/test_tun.py
"""
import importlib.util
import json
import os
import pathlib
import stat
import sys
import tempfile
from importlib.machinery import SourceFileLoader

ROOT = pathlib.Path(__file__).resolve().parent.parent

sys.dont_write_bytecode = True   # 不给无扩展名的 proxyctl 留 __pycache__
loader = SourceFileLoader("pc", str(ROOT / "proxyctl"))
spec = importlib.util.spec_from_loader("pc", loader)
pc = importlib.util.module_from_spec(spec)
sys.modules["pc"] = pc
loader.exec_module(pc)

REAL_NODES = (ROOT / "nodes.json").read_text()
FAILS = []
# 有些用例要测 dns_override_on/off 本身，不能把它们桩掉
REAL_DNS_ON, REAL_DNS_OFF = pc.dns_override_on, pc.dns_override_off
REAL_RUNNING_PID = pc.running_pid


def check(cond, msg):
    if cond:
        print(f"  ✔ {msg}")
    else:
        print(f"  ✘ {msg}")
        FAILS.append(msg)


def isolate(services=("Wi-Fi", "Belkin USB-C LAN"), dns=None, stub_dns=True):
    """隔离到临时目录，把所有外部副作用换成桩。返回 calls 列表。"""
    tmp = pathlib.Path(tempfile.mkdtemp())
    pc.CFG_PATH = tmp / "nodes.json"
    pc.CFG_PATH.write_text(REAL_NODES)
    pc.RUNTIME = tmp
    pc.PID_PATH = tmp / "sing-box.pid"
    pc.OVERRIDE_PATH = tmp / "overrides.json"
    pc.DNS_STATE = tmp / "dns_backup.json"
    pc.running_pid = lambda: None
    pc.listener_pids = lambda p: []
    pc.network_services = lambda: list(services)
    pc.utun_ready = lambda iface="utun9": True
    pc.dns_misconfigured = lambda cfg: []
    pc.delay_test = lambda n: 12

    calls = []
    pc.start_core = lambda cfg, quiet=False: calls.append("start_core")
    pc.stop_core = lambda quiet=False, clear_active=True: calls.append("stop_core")
    pc.sysproxy_on = lambda cfg: calls.append("sysproxy_on")
    pc.sysproxy_off = lambda quiet=False: calls.append("sysproxy_off")
    if stub_dns:
        pc.dns_override_on = lambda cfg: calls.append("dns_override_on")
        pc.dns_override_off = lambda quiet=False: calls.append("dns_override_off")
    else:
        pc.dns_override_on, pc.dns_override_off = REAL_DNS_ON, REAL_DNS_OFF

    # networksetup 桩：记录调用，可注入"当前 DNS"和"设置失败的服务"
    pc._dns_now = dict(dns or {})
    pc._dns_fail = set()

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

# proxy_domains 必须用远程 DNS，否则 Google 系域名会被国内 DNS 污染
proxy_doms = pc.load_cfg()["client"].get("proxy_domains") or []
i_pd_dns = _dns_idx(lambda r: r.get("server") == "remote" and set(proxy_doms) & set(r.get("domain") or []))
check(bool(proxy_doms) and i_pd_dns is not None,
      f"proxy_domains({proxy_doms}) 走远程 DNS（idx={i_pd_dns}）")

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
i_dd_dns = _dns_idx_ad(lambda r: r.get("server") == "direct" and set(dd) & set(r.get("domain") or []))
check(bool(dd) and i_dd_dns is not None and i_ads_dns is not None and i_dd_dns < i_ads_dns,
      f"direct_domains 国内 DNS({i_dd_dns}) 在广告拦截({i_ads_dns}) 之前（误杀可放行）")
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

# ---------------------------------------------------------------- rules update
print("\n[rules] 直链已下架 → 回退 geo db 导出；gfw 不凭空生成")
tmp_rules = pathlib.Path(tempfile.mkdtemp(prefix="pc-rules-"))
(tmp_rules / "nodes.json").write_text("{}")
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

print()
if FAILS:
    print(f"✘ {len(FAILS)} 项失败")
    for f in FAILS:
        print(f"   - {f}")
    sys.exit(1)
print("✔ 全部通过")
