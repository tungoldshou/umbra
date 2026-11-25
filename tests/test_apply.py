#!/usr/bin/env python3
"""apply 引擎（运行时规则集 + diff + 热应用 + 预检重启 + 回滚）的脚本式测试。

和 tests/test_tun.py 一样是本仓库的老式写法：没有 pytest，一路 check() 下去，
最后打印失败清单并以非零退出。理由：CI 里只跑 python3 tests/xxx.py，没有依赖。

这些用例跑在临时 HOME 里（PROXYCTL_HOME），系统代理 / DNS / TUN / 内核全部打桩。
需要真内核的用例统一用 HAS_CORE 保护；不依赖内核的逻辑用显式 stub 走完整路径，
所以在没有 bin/sing-box 的干净 checkout 上也必须 0 失败。
"""
import atexit
import contextlib
import importlib.machinery
import importlib.util
import io
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time
import types

REPO = pathlib.Path(__file__).resolve().parent.parent
HOME = pathlib.Path(tempfile.mkdtemp(prefix="pc-apply-test-"))
atexit.register(shutil.rmtree, HOME, ignore_errors=True)
os.environ["PROXYCTL_HOME"] = str(HOME)

sys.dont_write_bytecode = True
os.environ["PYTHONDONTWRITEBYTECODE"] = "1"        # 不给无扩展名的 proxyctl 留 __pycache__

_loader = importlib.machinery.SourceFileLoader("pc", str(REPO / "proxyctl"))
_spec = importlib.util.spec_from_loader("pc", _loader)
pc = importlib.util.module_from_spec(_spec)
sys.modules["pc"] = pc
_loader.exec_module(pc)

# 所有可写状态都搬进临时目录：绝不碰仓库里的 runtime/ 或用户真实的 nodes.json。
pc.RUNTIME = HOME / "runtime"
pc.RUNTIME.mkdir(parents=True, exist_ok=True)
pc.CFG_PATH = HOME / "nodes.json"
pc.PID_PATH = HOME / "sing-box.pid"
pc.OVERRIDE_PATH = HOME / "overrides.json"
pc.DNS_STATE = HOME / "dns_backup.json"
pc.LOG_PATH = HOME / "sing-box.log"
pc.SYSPROXY_STATE = HOME / "sysproxy_backup.json"
pc.API_SECRET_PATH = HOME / "api_secret"
pc.APPLIED_PATH = pc.RUNTIME / "applied.json"
pc.APPLIED_CONFIG_PATH = pc.RUNTIME / "applied-config.json"
pc.ROLLBACK_CONFIG_PATH = pc.RUNTIME / "rollback-config.json"
pc.APPLY_LOCK_PATH = pc.RUNTIME / "apply.lock"
pc.WAKE_PATH = pc.RUNTIME / "wake.json"
pc.STATS_PATH = pc.RUNTIME / "stats.json"
pc.ASSETS = HOME / "assets"
(pc.ASSETS / "srss").mkdir(parents=True, exist_ok=True)

FAILS = []


def check(cond, msg):
    if cond:
        print(f"  ✔ {msg}")
    else:
        print(f"  ✘ {msg}")
        FAILS.append(msg)


def section(name):
    print(f"\n[{name}]")


def raises(exc, fn):
    """跑 fn，返回捕获到的异常（类型不对则返回 None）。"""
    try:
        fn()
    except exc as e:
        return e
    return None


@contextlib.contextmanager
def captured():
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(buf):
        yield buf


@contextlib.contextmanager
def patches(obj, **vals):
    """临时替换属性并保证恢复（跨用例绝不泄漏打桩函数）。"""
    old = {k: getattr(obj, k) for k in vals}
    for k, v in vals.items():
        setattr(obj, k, v)
    try:
        yield
    finally:
        for k, v in old.items():
            setattr(obj, k, v)


# ---------------------------------------------------------------- 打桩：不碰真机
REAL_SH = pc.sh
pc.sysproxy_on = lambda cfg=None, *a, **k: None
pc.sysproxy_off = lambda quiet=False, *a, **k: None
pc.dns_override_on = lambda cfg, *a, **k: None
pc.dns_override_off = lambda quiet=False, *a, **k: None
pc.dns_misconfigured = lambda cfg=None: []
pc.utun_ready = lambda iface=None: False      # 默认不是 TUN；否则 restart 会先撞 root 守卫
pc.delay_test = lambda name, api=None, timeout=6: 12
pc.sh = lambda cmd, timeout=None, **kw: (0, "")
pc.running_pid = lambda: None
pc.live_active = lambda cfg=None: None

NODES = json.loads((REPO / "tests" / "fixtures" / "nodes.sample.json").read_text())
CORE = REPO / "bin" / "sing-box"
NODES["core"]["path"] = str(CORE)
HAS_CORE = CORE.exists()

# record_applied 会 stat 内核；测试里指向一个必然存在的文件，避免把「内核不存在」
# 当成校验失败的原因（那样负向断言会假绿）。
CORE_STUB = REPO / "proxyctl"


def reset():
    """把配置 / runtime / 规则集清回基线（不打印 section）。"""
    pc.CFG_PATH.write_text(json.dumps(NODES, ensure_ascii=False, indent=2))
    for p in (pc.APPLIED_PATH, pc.APPLIED_CONFIG_PATH, pc.ROLLBACK_CONFIG_PATH,
              pc.RUNTIME / "config.json", pc.RUNTIME / ".config.check.json"):
        pathlib.Path(p).unlink(missing_ok=True)
    shutil.rmtree(pc.ruleset_dir(), ignore_errors=True)
    pc.RUNTIME.mkdir(parents=True, exist_ok=True)
    pc.write_rule_files(pc.load_cfg(), force=True)


def fresh(title):
    section(title)
    reset()


# 这台开发机的 10808 上真的跑着代理；测试不能去等它腾出端口
pc.wait_port_free = lambda port, timeout=3.0: True


def new_result(cfg=None, dry=False):
    return pc._new_apply_result(cfg or pc.load_cfg(), dry=dry)


# ---------------------------------------------------------------- 1. 规则集文件
fresh("规则集文件：内容与语义")
cfg = pc.load_cfg()
files = pc.render_rule_files(cfg)
check(set(files) == {pc.RS_PROXY, pc.RS_DIRECT}, "渲染出 proxy / direct 两个运行时规则集")
path, text = files[pc.RS_PROXY]
doc = json.loads(text)
check(doc["version"] == 3, "version=3（sing-box source 规则集格式）")
rules = doc["rules"][0] if doc["rules"] else {}
check(rules.get("domain") == sorted(set(cfg["client"]["proxy_domains"])), "名单按排序去重写入 domain")
check(rules.get("domain_suffix") == ["." + d for d in sorted(set(cfg["client"]["proxy_domains"]))],
      "同时写带点的 domain_suffix（apex + 子域都命中，且不误伤 nota.com）")
check(set(rules) == {"domain", "domain_suffix"}, "只写匹配项，不夹带 action/outbound（那是 route 的事）")

c2 = pc.load_cfg()
c2["client"]["proxy_domains"] = []
empty = json.loads(pc.render_rule_files(c2)[pc.RS_PROXY][1])
check(empty["rules"] == [], "清空名单 → rules 为空数组（内核接受，等价于永不匹配）")

shas = pc.write_rule_files(cfg, force=True)
check(shas[pc.RS_PROXY] == pc.sha256_text(pc.ruleset_path(pc.RS_PROXY).read_text()),
      "返回的哈希就是磁盘内容（记录快照时不用再读一遍）")
m_proxy = pc.ruleset_path(pc.RS_PROXY).stat().st_mtime_ns
m_direct = pc.ruleset_path(pc.RS_DIRECT).stat().st_mtime_ns
check(pc.write_rule_files(cfg) == shas, "内容没变 → 哈希不变")
check(pc.ruleset_path(pc.RS_PROXY).stat().st_mtime_ns == m_proxy, "内容没变时不重写（mtime 不动）")
c3 = pc.load_cfg()
c3["client"]["proxy_domains"] = list(cfg["client"]["proxy_domains"]) + ["new.example"]
pc.write_rule_files(c3)
check(pc.ruleset_path(pc.RS_PROXY).stat().st_mtime_ns != m_proxy, "名单变了 → 只有它被重写")
check(pc.ruleset_path(pc.RS_DIRECT).stat().st_mtime_ns == m_direct, "另一个规则集一个字节都没动")
check(oct(pc.ruleset_path(pc.RS_PROXY).stat().st_mode & 0o777) == "0o600", "规则集文件 0600")
leftovers = [p.name for p in pc.ruleset_dir().iterdir() if p.name.endswith(".tmp")]
check(leftovers == [], "原子写不残留临时文件")

# ---------------------------------------------------------------- 2. diff 分类
fresh("diff 分类：能热的进 hot，必须重启的进 cold")
plan = pc.diff_plan(pc.load_cfg())
check(plan["baseline"] is True, "没有应用快照 → baseline")
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
plan = pc.diff_plan(pc.load_cfg())
check(plan["baseline"] is False and plan["hot"] == [] and plan["cold"] == [],
      "刚记录过 → 无差异")
c = pc.load_cfg()
c["client"]["proxy_domains"] = list(c["client"]["proxy_domains"]) + ["hot-one.example"]
pc.save_cfg(c)
plan = pc.diff_plan(c)
check(plan["hot"] == [pc.RS_PROXY] and plan["cold"] == [],
      "只改名单 → hot（规则集内容哈希变了），cold 为空")
c["client"]["log_level"] = "debug"
pc.save_cfg(c)
plan = pc.diff_plan(c)
check([x["key"] for x in plan["cold"]] == ["log"], "改日志级别 → cold=log，必须重启")
check(plan["hot"] == [pc.RS_PROXY], "热的部分仍然算热")
c["client"]["mixed_port"] = int(c["client"]["mixed_port"]) + 1
pc.save_cfg(c)
plan = pc.diff_plan(c)
check("inbounds" in [x["key"] for x in plan["cold"]], "改端口 → cold=inbounds（不可能热）")
check(all(x["label"] for x in plan["cold"]), "每个 cold 项都带中文标签（给人看的）")

# ---------------------------------------------------------------- 3. 快照
fresh("应用快照：记录内核真正拿到的配置")
pc.write_config(pc.load_cfg())
rec = pc.record_applied(pc.load_cfg())
check(rec is not None and pathlib.Path(pc.APPLIED_PATH).exists(), "record_applied 写出 applied.json")
data = pc.load_applied()
check(data["version"] == 1 and data["mixed_port"] == pc.eff_port(pc.load_cfg()), "元信息含版本与端口")
check(set(data["rulesets"]) == {pc.RS_PROXY, pc.RS_DIRECT}, "记下每个运行时规则集的内容哈希")
disk = pc.ruleset_path(pc.RS_PROXY).read_text()
check(data["rulesets"][pc.RS_PROXY]["sha"] == pc.sha256_text(disk), "哈希对应磁盘上的真实内容")
text_on_disk = pathlib.Path(pc.APPLIED_CONFIG_PATH).read_text()
check(json.loads(text_on_disk) == pc.render_config(pc.load_cfg()), "applied-config 是可回滚的完整配置")
pc.clear_applied()
check(pc.load_applied() is None and not pathlib.Path(pc.APPLIED_PATH).exists(), "clear_applied 清干净")

# 回滚场景：磁盘上是旧名单，配置里是新名单 → 快照必须记磁盘（内核只认磁盘）
fresh("应用快照：回滚后哈希必须反映磁盘，而不是「应该是」")
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
old_text = pc.ruleset_path(pc.RS_PROXY).read_text()
c = pc.load_cfg()
c["client"]["proxy_domains"] = list(c["client"]["proxy_domains"]) + ["pending.example"]
pc.save_cfg(c)
pc.record_applied(c)          # 只写记录，不动磁盘（模拟"新配置还没生效"）
data = pc.load_applied()
check(data["rulesets"][pc.RS_PROXY]["sha"] == pc.sha256_text(old_text),
      "记录的是磁盘内容 → 下一次 diff 会看到 pending.example 还没生效")
check(pc.diff_plan(c)["hot"] == [pc.RS_PROXY], "于是 diff 正确报告「这件事还得热应用一次」")

# ---------------------------------------------------------------- 4. 热应用
fresh("热应用：预检先行、失败不落盘、成功后更新快照")
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
c = pc.load_cfg()
c["client"]["proxy_domains"] = list(c["client"]["proxy_domains"]) + ["apply.example"]
pc.save_cfg(c)
plan = pc.diff_plan(c)
before = pc.ruleset_path(pc.RS_PROXY).read_text()

if HAS_CORE:
    with patches(pc, sh=REAL_SH):
        bad_ok, why = pc.validate_ruleset_file(c, pc.RS_PROXY, '{"version":3,"rules":[{"domainn":["x"]}]}')
        check(bad_ok is False and "内核不存在" not in (why or ""),
              "schema 坏文本被 rule-set compile 拦下（预检是真校验，不是走过场）")
        real = pc.render_rule_files(c)[pc.RS_PROXY][1]
        good_ok, _ = pc.validate_ruleset_file(c, pc.RS_PROXY, real)
        check(good_ok is True, "正常渲染的文本通过预检")
else:
    print("  · 跳过真内核 rule-set compile（缺 bin/sing-box；下面用显式 stub 覆盖逻辑）")


def fake_validate(cfg, tag, text):
    if "domainn" in text or " 坏文本 " in text:
        return False, "schema: unknown field domainn"
    return True, ""


# 预检失败 → 一个字节都不写（stub 显式返回失败，绝不依赖内核缺失）
with patches(pc, validate_ruleset_file=fake_validate, wait_ruleset_reload=lambda tags, off, timeout=0.8: {}):
    real_render = pc.render_rule_files
    pc.render_rule_files = lambda cfg: {t: (p, " 坏文本 ") for t, (p, _x) in real_render(cfg).items()}
    try:
        okh, done, why = pc.hot_apply(c, plan)
    finally:
        pc.render_rule_files = real_render
    check(okh is False and done == [], "预检失败 → 什么都不写、也不报已生效")
    check(pc.ruleset_path(pc.RS_PROXY).read_text() == before, "线上文件保持原样")

# 成功路径：写盘 + 快照更新
with patches(pc, validate_ruleset_file=fake_validate, wait_ruleset_reload=lambda tags, off, timeout=0.8: {}):
    okh, done, why = pc.hot_apply(c, plan)
check(okh is True and done == [pc.RS_PROXY], "热应用成功（内核在跑时会自己 fswatch 换载）")
check("apply.example" in pc.ruleset_path(pc.RS_PROXY).read_text(), "新域名确实写进了运行时规则集")
pc.patch_applied(c, done, None)
check(pc.diff_plan(c)["hot"] == [], "patch_applied 后不再认为还有热改动")

# 内核拒收（运行期报错）→ 写回旧内容，避免下一次重启直接起不来
fresh("热应用：内核运行期拒收时必须写回旧文件")
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
c = pc.load_cfg()
c["client"]["proxy_domains"] = list(c["client"]["proxy_domains"]) + ["revert.example"]
pc.save_cfg(c)
plan = pc.diff_plan(c)
keep = pc.ruleset_path(pc.RS_PROXY).read_text()
with patches(pc, validate_ruleset_file=fake_validate,
             wait_ruleset_reload=lambda tags, offset, timeout=0.8:
             {pc.RS_PROXY: "reload rule-set bad: ERROR"}):
    okh, done, why = pc.hot_apply(c, plan)
check(okh is False and "内核拒绝了规则集" in why, "内核报错 → 判失败并给出原因")
check(pc.ruleset_path(pc.RS_PROXY).read_text() == keep, "坏文件被写回旧内容（下次重启才不会起不来）")

# ---------------------------------------------------------------- 4b. status/doctor 用的视图
fresh("applied_status：status 与 doctor 靠它说人话")
st = pc.applied_status(pc.load_cfg())
check(st["baseline"] is True and st["cold"][0]["key"] == "baseline",
      "没有快照 → 明确说「需要重启一次建立基线」")
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
st = pc.applied_status(pc.load_cfg())
check(st["baseline"] is False and st["cold"] == [] and st["drift"] == [],
      "刚应用过 → 没有待生效改动，也没有漂移")
check(bool(st["at"]) and st["pid"] == pc.load_applied()["pid"], "带上应用时间与 pid")
c = pc.load_cfg()
c["client"]["proxy_domains"] = list(c["client"]["proxy_domains"]) + ["drift.example"]
pc.save_cfg(c)
st = pc.applied_status(c)
check(st["drift"] == [pc.RS_PROXY] and st["cold"] == [],
      "名单变了 → 只算漂移（能热修），不报「必须重启」")
c2 = pc.load_cfg()
c2["client"]["log_level"] = "debug"
pc.save_cfg(c2)
st = pc.applied_status(c2)
check([x["key"] for x in st["cold"]] == ["log"], "日志级别变了 → 必须重启")
check(st["drift"] == [pc.RS_PROXY], "同时仍然报告可热修的漂移")

# ---------------------------------------------------------------- 5. 预检重启
fresh("预检重启：配置校验失败时绝不停内核，也不覆盖旧 config.json")
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
sentinel = (pc.RUNTIME / "config.json").read_text()
c = pc.load_cfg()
c["client"]["listen"] = "999.999.999.999"      # sing-box 一定拒绝
pc.save_cfg(c)
stopped = []
with patches(pc, core_path=lambda cfg=None: CORE_STUB,
             check_rendered=lambda cfg: (False, "FATAL[0000] bad listen"),
             stop_core=lambda quiet=False, clear_active=True, strict=True:
             stopped.append(1) or True):
    res = pc.prepared_restart(c, quiet=True, do_test=False)
check(res["ok"] is False and res["state"] == "error", "配置校验失败 → 重启中止")
check(stopped == [], "内核一次都没停（校验在停机之前）")
check("内核不存在" not in res["detail"], "失败原因必须是真校验错误，不是「内核不存在」假绿")
check((pc.RUNTIME / "config.json").read_text() == sentinel, "已有 config.json 一个字节都没被覆盖（H1b）")

fresh("预检重启：新配置起不来就回滚到旧配置")
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
old_text = (pc.RUNTIME / "config.json").read_text()
c = pc.load_cfg()
c["client"]["log_level"] = "debug"
pc.save_cfg(c)
started = []


def fake_try(cfg, config_path=None, quiet=False):
    started.append(str(config_path))
    if len(started) == 1:
        return False, "（测试）新配置起不来"
    return True, "pid 999"


posted = []


def fake_post(cfg, **kw):
    posted.append((cfg["client"]["tun"]["enabled"], kw.get("port")))
    return {"tun_ok": True, "sysproxy": "kept", "delay": None, "error": None}


with patches(pc, core_path=lambda cfg=None: CORE_STUB,
             check_rendered=lambda cfg: (True, ""),
             start_core_try=fake_try,
             reload_effect_mismatch=lambda cfg, api_port=None: "",
             stop_core=lambda quiet=False, clear_active=True, strict=True: True,
             _post_start=fake_post):
    res = pc.prepared_restart(c, quiet=True, do_test=False)
check(res["state"] == "rolled_back" and res["ok"] is False, "新配置起不来 → 回滚并重新启动")
check(len(started) == 2 and started[1] == str(pc.ROLLBACK_CONFIG_PATH), "第二次用的是旧的 rollback-config.json")
check("已回滚到旧配置" in res["detail"], "detail 说清发生了什么")
check((pc.RUNTIME / "config.json").read_text() == old_text, "runtime/config.json 恢复成旧文本")
check(not pc.ROLLBACK_CONFIG_PATH.exists(), "rollback-config.json 用完即删")
check(posted and posted[-1][:2] == (False, 10808), "_post_start 用的是旧配置（TUN=false / 10808），不是失败的新配置")

fresh("预检重启：/proxies 不一致时先 stop 再回滚（C2）")
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
c = pc.load_cfg()
c["client"]["log_level"] = "debug"
pc.save_cfg(c)
events = []


def event_try(cfg, config_path=None, quiet=False):
    events.append("start")
    return True, "pid 999"


def event_stop(quiet=False, clear_active=True, strict=True):
    events.append("stop")
    return True


with patches(pc, core_path=lambda cfg=None: CORE_STUB,
             check_rendered=lambda cfg: (True, ""),
             start_core_try=event_try,
             reload_effect_mismatch=lambda cfg, api_port=None: "缺少节点 sample-ss",
             stop_core=event_stop,
             _post_start=lambda cfg, **kw: {"tun_ok": True, "sysproxy": "kept",
                                            "delay": None, "error": None}):
    res = pc.prepared_restart(c, quiet=True, do_test=False)
check(res["state"] == "rolled_back", "/proxies 不一致 → 回滚成功")
check(events[:3] == ["stop", "start", "stop"], "先停掉不一致的新内核，再进入回滚（C2）")
check(events.count("start") == 2, "回滚时又启动了一次旧配置")

fresh("预检重启：端口没释放且回滚也失败 → 关系统代理、state=failed / exit 5（H1c）")
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
c = pc.load_cfg()
c["client"]["log_level"] = "debug"
pc.save_cfg(c)
proxy_off = []
with patches(pc, core_path=lambda cfg=None: CORE_STUB,
             check_rendered=lambda cfg: (True, ""),
             start_core_try=lambda cfg, config_path=None, quiet=False: (False, "（测试）起不来"),
             stop_core=lambda quiet=False, clear_active=True, strict=True: True,
             wait_port_free=lambda port, timeout=3.0: False,
             sysproxy_off=lambda quiet=False: proxy_off.append(quiet),
             _post_start=lambda cfg, **kw: {"tun_ok": True, "sysproxy": "kept",
                                            "delay": None, "error": None}):
    res = pc.prepared_restart(c, quiet=True, do_test=False)
check(res["state"] == "failed" and res["ok"] is False, "回滚启动也失败 → 内核停着")
check(proxy_off == [True], "失败后关掉系统代理（避免指向一个死端口）")
_exit = raises(SystemExit, lambda: pc._fail_restart(res))
check(_exit is not None and _exit.code == 5, "新契约：failed → exit 5")

fresh("预检重启：回滚时 _post_start / record_applied 用旧配置的 TUN 与端口（H1a）")
old = pc.load_cfg()
old["client"]["tun"]["enabled"] = True
old["client"]["mixed_port"] = 10808
pc.save_cfg(old)
pc.write_config(old)
pc.record_applied(old)
old_text = (pc.RUNTIME / "config.json").read_text()
new = pc.load_cfg()
new["client"]["tun"]["enabled"] = False
new["client"]["log_level"] = "debug"
pc.save_cfg(new)
recorded = []
posted = []


def old_record(cfg, config_path=None):
    recorded.append((cfg["client"]["tun"]["enabled"], cfg["client"]["mixed_port"]))
    return None


def old_post(cfg, **kw):
    posted.append((cfg["client"]["tun"]["enabled"], kw.get("port"), kw.get("api_port")))
    return {"tun_ok": True, "sysproxy": "kept", "delay": None, "error": None}


with patches(pc, core_path=lambda cfg=None: CORE_STUB,
             check_rendered=lambda cfg: (True, ""),
             start_core_try=lambda cfg, config_path=None, quiet=False:
             (config_path is not None, "pid 999"),
             stop_core=lambda quiet=False, clear_active=True, strict=True: True,
             record_applied=old_record,
             _post_start=old_post), patches(pc.os, geteuid=lambda: 0):
    res = pc.prepared_restart(new, quiet=True, do_test=False)
check(res["state"] == "rolled_back", "回滚成功")
check(recorded and recorded[-1] == (True, 10808), "record_applied 记的是旧配置（TUN=true / 10808）")
check(posted and posted[-1][:2] == (True, 10808), "_post_start 用的是旧配置（H1a）")
check((pc.RUNTIME / "config.json").read_text() == old_text, "旧配置写回 runtime/config.json")

fresh("预检重启：TUN 非 root 时只拒绝、不覆盖已有 config.json（H1b）")
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
sentinel = (pc.RUNTIME / "config.json").read_text()
c = pc.load_cfg()
c["client"]["tun"]["enabled"] = True
pc.save_cfg(c)
with patches(pc, core_path=lambda cfg=None: CORE_STUB,
             check_rendered=lambda cfg: (True, "")), patches(pc.os, geteuid=lambda: 501):
    res = pc.prepared_restart(c, quiet=True, do_test=False)
check(res["state"] == "root" and res["ok"] is False, "非 root + TUN → state=root")
check((pc.RUNTIME / "config.json").read_text() == sentinel, "拒绝时绝不覆盖已有 config.json")

fresh("预检重启：没有 applied-config 但有旧 config.json 仍可回滚")
pc.write_config(pc.load_cfg())
old_text = (pc.RUNTIME / "config.json").read_text()
c = pc.load_cfg()
c["client"]["log_level"] = "debug"
pc.save_cfg(c)
started = []


def only_try(cfg, config_path=None, quiet=False):
    started.append(config_path)
    return (len(started) == 2, "pid 999")


with patches(pc, core_path=lambda cfg=None: CORE_STUB,
             check_rendered=lambda cfg: (True, ""),
             start_core_try=only_try,
             stop_core=lambda quiet=False, clear_active=True, strict=True: True,
             _post_start=lambda cfg, **kw: {"tun_ok": True, "sysproxy": "kept",
                                            "delay": None, "error": None}):
    res = pc.prepared_restart(c, quiet=True, do_test=False)
check(res["state"] == "rolled_back", "无 applied-config 时用 runtime/config.json 回滚")
check((pc.RUNTIME / "config.json").read_text() == old_text, "旧 config.json 已恢复")

fresh("预检重启：没有任何旧配置 → state=failed / exit 5")
(pc.RUNTIME / "config.json").unlink(missing_ok=True)
c = pc.load_cfg()
c["client"]["log_level"] = "debug"
pc.save_cfg(c)
proxy_off = []
with patches(pc, core_path=lambda cfg=None: CORE_STUB,
             check_rendered=lambda cfg: (True, ""),
             start_core_try=lambda cfg, config_path=None, quiet=False: (False, "起不来"),
             stop_core=lambda quiet=False, clear_active=True, strict=True: True,
             sysproxy_off=lambda quiet=False: proxy_off.append(1)):
    res = pc.prepared_restart(c, quiet=True, do_test=False)
check(res["state"] == "failed", "没有旧配置可回滚 → 内核停着")
check(proxy_off == [1], "关掉系统代理")
_exit = raises(SystemExit, lambda: pc._fail_restart(res))
check(_exit is not None and _exit.code == 5, "failed → exit 5")

# ---------------------------------------------------------------- 6. 锁
fresh("并发：两个 apply 不能同时改内核")
lock1 = pc._ApplyLock(timeout=0.1)
lock1.__enter__()
try:
    second = raises(TimeoutError, lambda: pc._ApplyLock(timeout=0.1).__enter__())
    check(second is not None, "第二个 apply 拿不到锁（不会两个进程同时改规则集）")
finally:
    lock1.__exit__(None, None, None)
try:
    lk = pc._ApplyLock(timeout=0.1)
    lk.__enter__()
    lk.__exit__(None, None, None)
    check(True, "锁释放后可以再次获取")
except TimeoutError:
    check(False, "锁释放后可以再次获取")

fresh("并发：真正跨进程的 apply 锁")
child_code = r'''
import importlib.machinery, importlib.util, pathlib, sys, time
sys.dont_write_bytecode = True
root = pathlib.Path(%r)
loader = importlib.machinery.SourceFileLoader("pc", str(root / "proxyctl"))
spec = importlib.util.spec_from_loader("pc", loader)
pc = importlib.util.module_from_spec(spec)
sys.modules["pc"] = pc
loader.exec_module(pc)
lock = pc._ApplyLock(timeout=5.0)
lock.__enter__()
print("LOCKED", flush=True)
time.sleep(10)
''' % str(REPO)
child = subprocess.Popen([sys.executable, "-c", child_code], stdout=subprocess.PIPE,
                         stderr=subprocess.PIPE, text=True, env=os.environ.copy())
try:
    line = child.stdout.readline().strip()
    check(line == "LOCKED", "子进程已持有 apply 锁")
    conflict = raises(TimeoutError, lambda: pc._ApplyLock(timeout=0.3).__enter__())
    check(conflict is not None, "另一个进程持锁时 apply 拒绝并发")
finally:
    child.terminate()
    try:
        child.wait(timeout=5)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait(timeout=5)

# ---------------------------------------------------------------- 7. 日志解析
fresh("日志：只认 reload rule-set 的报错（成功是静默的）")
LOGF = pc.LOG_PATH
LOGF.write_text("before\n")
off = pc.log_size()
with LOGF.open("a") as f:
    f.write("+0800 12:00:00 ERROR router: reload rule-set pc-proxy-domains: bad json\n")
errs = pc.wait_ruleset_reload([pc.RS_PROXY, pc.RS_DIRECT], off, timeout=0.1)
check(errs.get(pc.RS_PROXY, "").startswith("bad json"), "解析出失败的那个 tag 与原因")
check(pc.RS_DIRECT not in errs, "没报错的 tag 不出现在结果里")
off2 = pc.log_size()
errs = pc.wait_ruleset_reload([pc.RS_PROXY], off2, timeout=0.1)
check(errs == {}, "窗口内没有新日志 → 视为成功（内核换载成功是静默的）")

# ---------------------------------------------------------------- 8. 真内核
section("真内核：渲染出的配置能被 sing-box 接受")
if not HAS_CORE:
    print("  · 跳过（缺 bin/sing-box）")
else:
    c = pc.load_cfg()
    with patches(pc, sh=REAL_SH):
        pc.write_config(c)                     # 顺带把运行时规则集写下来
        rc, o = pc.sh([str(CORE), "check", "-c", str(pc.RUNTIME / "config.json")])
        check(rc == 0, f"sing-box check 通过{'' if rc == 0 else '：' + o[:200]}")
        for tag in (pc.RS_PROXY, pc.RS_DIRECT):
            okv, why = pc.validate_ruleset_file(c, tag, pc.ruleset_path(tag).read_text())
            check(okv is True, f"{tag} 通过 rule-set compile 与匹配探针")
        c["client"]["tun"]["enabled"] = True
        okv, why = pc.check_rendered(c)
        check(okv is True, f"TUN 模式配置同样通过校验（source 规则集在 TUN 下也可用）{'' if okv else '：' + why[:200]}")
        c["client"]["tun"]["enabled"] = False

# ---------------------------------------------------------------- 9. 热 + 冷混合端到端
fresh("热 + 冷混合：热的立即生效、冷的退出 3，第二次不再重复热应用")
pc.running_pid = lambda: 4242
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
c = pc.load_cfg()
c["client"]["proxy_domains"] = list(c["client"]["proxy_domains"]) + ["mixed.example"]
c["client"]["log_level"] = "debug"
pc.save_cfg(c)
hot_calls = []
with patches(pc, core_path=lambda cfg=None: CORE_STUB,
             check_rendered=lambda cfg: (True, ""),
             validate_ruleset_file=fake_validate,
             wait_ruleset_reload=lambda tags, off, timeout=0.8: {}):
    real_hot = pc.hot_apply

    def count_hot(cfg, plan):
        hot_calls.append(list(plan["hot"]))
        return real_hot(cfg, plan)

    with patches(pc, hot_apply=count_hot):
        res = new_result(c)
        code = pc._apply_core(c, res, want_restart=False, do_test=False)
check(code == 3, "热的部分已生效，但冷改动必须重启 → exit 3")
check(res["applied"] == [pc.RS_PROXY], "applied 只列出真正热生效的规则集")
check(res["cold_keys"] == ["log"], "cold_keys 如实列出 log")
check(res["written"] is True and (pc.RUNTIME / "config.json").exists(), "needs_restart 时也写好 config.json")
applied = pc.load_applied()
check(applied["rulesets"][pc.RS_PROXY]["sha"] ==
      pc.sha256_text(pc.ruleset_path(pc.RS_PROXY).read_text()),
      "applied.json 已 patch 到新名单的哈希")
with patches(pc, core_path=lambda cfg=None: CORE_STUB,
             check_rendered=lambda cfg: (True, ""),
             validate_ruleset_file=fake_validate,
             wait_ruleset_reload=lambda tags, off, timeout=0.8: {},
             hot_apply=count_hot):
    res2 = new_result(c)
    code2 = pc._apply_core(c, res2, want_restart=False, do_test=False)
check(code2 == 3 and res2["applied"] == [], "再跑一次不再重复热应用")
check(len(hot_calls) == 1, "hot_apply 只被调用了一次")
pc.running_pid = lambda: None

# ---------------------------------------------------------------- 10. 热 + 冷 --restart 失败回滚
fresh("热 + 冷 --restart 失败：回滚规则集与旧配置，code=4、applied=[]")
pc.running_pid = lambda: 4242
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
old_rules = pc.ruleset_path(pc.RS_PROXY).read_text()
old_cfg_text = (pc.RUNTIME / "config.json").read_text()
c = pc.load_cfg()
c["client"]["proxy_domains"] = list(c["client"]["proxy_domains"]) + ["rollback.example"]
c["client"]["log_level"] = "debug"
pc.save_cfg(c)
started = []


def fail_then_rollback(cfg, config_path=None, quiet=False):
    started.append(config_path)
    return (len(started) == 2, "pid 999")


with patches(pc, core_path=lambda cfg=None: CORE_STUB,
             check_rendered=lambda cfg: (True, ""),
             validate_ruleset_file=fake_validate,
             wait_ruleset_reload=lambda tags, off, timeout=0.8: {},
             stop_core=lambda quiet=False, clear_active=True, strict=True: True,
             start_core_try=fail_then_rollback,
             reload_effect_mismatch=lambda cfg, api_port=None: "",
             _post_start=lambda cfg, **kw: {"tun_ok": True, "sysproxy": "kept",
                                            "delay": None, "error": None}):
    res = new_result(c)
    code = pc._apply_core(c, res, want_restart=True, do_test=False)
check(code == 4 and res["state"] == "rolled_back", "重启失败但回滚成功 → code=4")
check(res["applied"] == [], "回滚后热改动不在内核里，applied 必须清空")
check(pc.ruleset_path(pc.RS_PROXY).read_text() == old_rules, "规则集恢复成 hot_apply 之前的旧内容")
check((pc.RUNTIME / "config.json").read_text() == old_cfg_text, "runtime/config.json 恢复旧文本")
check(not pc.ROLLBACK_CONFIG_PATH.exists(), "rollback-config.json 已清理")
pc.running_pid = lambda: None

# ---------------------------------------------------------------- 11. baseline_from_running
fresh("baseline_from_running：五种证据场景与 persist=False 零写入")
conf = pc.RUNTIME / "config.json"
conf.write_text(json.dumps(pc.render_config(pc.load_cfg()), ensure_ascii=False, indent=2))
os.utime(conf, (1500, 1500))


def baseline_with(pid=4242, start=2000, mtime=1500, mismatch="", has_conf=True, persist=True):
    if has_conf:
        os.utime(conf, (mtime, mtime))
    else:
        conf.unlink(missing_ok=True)
    with patches(pc, running_pid=lambda: pid,
                 pid_start_epoch=lambda p: start,
                 reload_effect_mismatch=lambda cfg, api_port=None: mismatch,
                 core_path=lambda cfg=None: CORE_STUB):
        return pc.baseline_from_running(pc.load_cfg(), persist=persist)


pc.clear_applied()
check(baseline_with(start=1000, mtime=2000) is None, "配置比进程新 → 不能推断（返回 None）")
check(baseline_with(mismatch="节点不一致") is None, "/proxies 与配置不一致 → 不能推断")
check(baseline_with(pid=None) is None, "没有 pid → 不能推断")
check(baseline_with(has_conf=False) is None, "没有 runtime/config.json → 不能推断")
conf.write_text(json.dumps(pc.render_config(pc.load_cfg()), ensure_ascii=False, indent=2))
os.utime(conf, (1500, 1500))
pc.clear_applied()
before_mtime = conf.stat().st_mtime
got = baseline_with(persist=False)
check(got is not None and got["assumed"] is True and got["pid"] == 4242, "全部证据成立 → 可以推断")
check(not pc.APPLIED_PATH.exists() and not pc.APPLIED_CONFIG_PATH.exists(),
      "persist=False 一个字节都不写")
check(conf.stat().st_mtime == before_mtime, "persist=False 连 config.json 的 mtime 都不动")
got2 = baseline_with(persist=True)
check(got2 is not None and pc.APPLIED_PATH.exists(), "persist=True 才真正落盘建立基线")

# ---------------------------------------------------------------- 12. 未运行 / dry-run
fresh("内核未运行：校验失败不写盘、dry-run 不写盘、校验通过才写盘")
c = pc.load_cfg()
with patches(pc, check_rendered=lambda cfg: (False, "FATAL bad config")):
    res = new_result(c)
    code = pc._apply_core(c, res, want_restart=False, do_test=False)
check(code == 1 and res["written"] is False, "校验失败 → exit 1")
check(not (pc.RUNTIME / "config.json").exists(), "校验失败一个字节都没写")
check("内核不存在" not in res["detail"], "失败原因是真校验错误，不是「内核不存在」")

with patches(pc, check_rendered=lambda cfg: (True, "")):
    res = new_result(c, dry=True)
    code = pc._apply_core(c, res, dry=True, want_restart=False, do_test=False)
check(code == 0 and res["state"] == "dry_run" and res["written"] is False, "dry-run → exit 0 且不写盘")
check(not (pc.RUNTIME / "config.json").exists(), "dry-run 不写 config.json")

with patches(pc, check_rendered=lambda cfg: (True, "")):
    res = new_result(c)
    code = pc._apply_core(c, res, want_restart=False, do_test=False)
check(code == 0 and res["state"] == "not_running" and res["written"] is True,
      "内核没跑但校验通过 → 写好 config，exit 0")
check((pc.RUNTIME / "config.json").exists(), "config.json 已落盘")

fresh("apply --dry-run：缺基线时也不写 applied.json")
pc.running_pid = lambda: 4242
c = pc.load_cfg()
with patches(pc, baseline_from_running=lambda cfg, persist=True: None):
    res = new_result(c, dry=True)
    code = pc._apply_core(c, res, dry=True, want_restart=False, do_test=False)
check(code == 3 and res["needs_restart"] is True, "缺基线 → dry-run 报 exit 3")
check(not pc.APPLIED_PATH.exists() and not (pc.RUNTIME / "config.json").exists(),
      "dry-run 连基线都不建（零写入）")
pc.running_pid = lambda: None

fresh("apply --json --restart：stdout 只有纯 JSON（H4）")
pc.running_pid = lambda: 4242
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
c = pc.load_cfg()
c["client"]["log_level"] = "debug"
pc.save_cfg(c)
with patches(pc, core_path=lambda cfg=None: CORE_STUB,
             check_rendered=lambda cfg: (True, ""),
             prepared_restart=lambda cfg, quiet=False, do_test=True, pre_olds=None,
             sysproxy_mode=None: {"ok": True, "state": "restarted",
                                  "downtime_ms": 88, "detail": ""},
             live_active=lambda cfg=None: "sample-hy2"):
    buf = io.StringIO()
    with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(io.StringIO()):
        code = 0
        try:
            pc.cmd_apply(pc.build_parser().parse_args(["apply", "--json", "--restart"]))
        except SystemExit as e:
            code = e.code
text = buf.getvalue()
lines = [ln for ln in text.strip().splitlines() if ln.strip()]
parsed = None
try:
    parsed = json.loads(text)
except ValueError:
    parsed = None
check(code == 0 and parsed is not None, "--json 输出可被 json.loads 整段解析")
check(len(lines) == 1, "stdout 没有前置人类文案，只有一行 JSON（H4）")
check(parsed and parsed.get("restarted") is True and parsed.get("needs_restart") is False,
      "JSON 报告重启成功，且待重启项已清空")
pc.running_pid = lambda: None

# ---------------------------------------------------------------- 13. cmd_switch
fresh("cmd_switch：切换后 diff_plan 不再误报 outbounds 冷改动（H5）")
pc.running_pid = lambda: 4242
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
target = next(n["name"] for n in pc.load_cfg()["nodes"] if n["name"] != pc.active_node(pc.load_cfg())["name"])
puts = []


def fake_api_get(path, **kw):
    if path == "/proxies/proxy":
        return {"now": target}
    return {}


with patches(pc, api_put=lambda path, body=None, **kw: puts.append((path, body)),
             api_get=fake_api_get, delay_test=lambda *a, **k: 12):
    pc.cmd_switch(types.SimpleNamespace(node=target, no_test=True, quiet=True, json=False))
check(puts and puts[0][0] == "/proxies/proxy", "switch 真的 PUT /proxies/proxy")
check(pc.load_cfg()["active"] == target, "nodes.json 的 active 已更新")
with patches(pc, live_active=lambda cfg=None: None):
    check(pc.diff_plan(pc.load_cfg())["cold"] == [],
          "selector default 变化不算 outbounds 冷改动（H5）")
pc.running_pid = lambda: None

# ---------------------------------------------------------------- 14. COLD_SECTIONS 七类
section("COLD_SECTIONS：七类冷改动都能被 diff 识别")

def mutate(c, key):
    if key == "log":
        c["client"]["log_level"] = "debug"
    elif key == "dns":
        c["client"]["remote_dns"] = "https://1.1.1.1/dns-query"
    elif key == "inbounds":
        c["client"]["mixed_port"] = int(c["client"]["mixed_port"]) + 1
    elif key == "outbounds":
        c["nodes"][0]["server"] = "203.0.113.99"
    elif key == "route.rules":
        c["client"]["block_quic"] = not c["client"].get("block_quic")
    elif key == "route.rule_set":
        c["client"]["cn_direct"] = not c["client"].get("cn_direct")
    elif key == "experimental":
        c["client"]["api_port"] = int(c["client"]["api_port"]) + 1


def fake_rs_defs(cfg):
    # 只改 rule_set 定义里的 path，不动 tag 列表，避免连带改变 route.rules。
    path = pc.ASSETS / "srss" / ("new.srs" if cfg["client"].get("cn_direct") else "old.srs")
    return [{"tag": "geosite-private", "type": "local", "format": "binary", "path": str(path)}]


for key, _label in pc.COLD_SECTIONS:
    if key == "route.rule_set":
        with patches(pc, rule_set_defs=fake_rs_defs):
            reset()
            pc.write_config(pc.load_cfg())
            pc.record_applied(pc.load_cfg())
            c = pc.load_cfg()
            mutate(c, key)
            pc.save_cfg(c)
            with patches(pc, live_active=lambda cfg=None: None):
                keys = [x["key"] for x in pc.diff_plan(c)["cold"]]
        check(keys == [key], f"{key} 改动 → cold 只有 {key}（实际 {keys}）")
        continue
    reset()
    pc.write_config(pc.load_cfg())
    pc.record_applied(pc.load_cfg())
    c = pc.load_cfg()
    mutate(c, key)
    pc.save_cfg(c)
    with patches(pc, live_active=lambda cfg=None: None):
        keys = [x["key"] for x in pc.diff_plan(c)["cold"]]
    check(keys == [key], f"{key} 改动 → cold 只有 {key}（实际 {keys}）")

# ---------------------------------------------------------------- 15. cmd_restart 参数
fresh("cmd_restart：--tun / --no-sysproxy / --port 都合入并走 prepared_restart（H2）")
seen = []


def capture_prepared(cfg, quiet=False, do_test=True, pre_olds=None, sysproxy_mode=None):
    seen.append({"port": cfg["client"]["mixed_port"], "tun": cfg["client"]["tun"]["enabled"],
                 "sysproxy_mode": sysproxy_mode})
    return {"ok": True, "state": "restarted", "downtime_ms": 10, "detail": ""}


base_args = dict(tun=False, no_tun=False, port=None, api_port=None, node=None,
                 no_sysproxy=False, sysproxy=False, no_test=True)
with patches(pc, prepared_restart=capture_prepared):
    pc.cmd_restart(types.SimpleNamespace(**{**base_args, "port": 10999}))
check(seen[-1]["port"] == 10999, "--port 生效于传给 prepared_restart 的 cfg")
check(json.loads(pc.OVERRIDE_PATH.read_text())["mixed_port"] == 10999, "--port 同步写进 overrides")

with patches(pc, prepared_restart=capture_prepared):
    pc.cmd_restart(types.SimpleNamespace(**{**base_args, "no_sysproxy": True}))
check(seen[-1]["sysproxy_mode"] == "off", "--no-sysproxy 映射成 sysproxy_mode=off")

with patches(pc, prepared_restart=capture_prepared), patches(pc.os, geteuid=lambda: 0):
    pc.cmd_restart(types.SimpleNamespace(**{**base_args, "tun": True}))
check(seen[-1]["tun"] is True, "--tun 写进 cfg 并保留到 prepared_restart")
check(json.loads(pc.CFG_PATH.read_text())["client"]["tun"]["enabled"] is True, "--tun 成功后持久化")

# ---------------------------------------------------------------- 16. rules update geo-db 回退
fresh("rules update：curl 全失败时回退 geo db，并等待内核换载（H3）")
wait_calls = []
with patches(pc, core_path=lambda cfg=None: CORE_STUB,
             running_pid=lambda: 4242,
             dynamic_rule_sets=lambda cfg: True,
             log_size=lambda: 0,
             _rules_from_db=lambda core, d, tags, proxy: ["geosite-cn"],
             wait_ruleset_reload=lambda tags, offset, timeout=1.2:
             wait_calls.append(list(tags)) or {},
             sh=lambda cmd, timeout=None, **kw: (1, "curl failed")
             if cmd and cmd[0] == "curl" else (0, "")):
    with captured() as buf:
        pc.cmd_rules(types.SimpleNamespace(action="update"))
text = buf.getvalue()
check(wait_calls and wait_calls[0] == ["geosite-cn"], "geo-db 回退成功后执行 wait_ruleset_reload")
check("内核已换载" in text, "换载成功时明确报告（不是静默）")

wait_calls = []
with patches(pc, core_path=lambda cfg=None: CORE_STUB,
             running_pid=lambda: 4242,
             dynamic_rule_sets=lambda cfg: True,
             log_size=lambda: 0,
             _rules_from_db=lambda core, d, tags, proxy: ["geosite-cn"],
             wait_ruleset_reload=lambda tags, offset, timeout=1.2:
             wait_calls.append(list(tags)) or {"geosite-cn": "bad rule-set"},
             sh=lambda cmd, timeout=None, **kw: (1, "curl failed")
             if cmd and cmd[0] == "curl" else (0, "")):
    with captured() as buf:
        pc.cmd_rules(types.SimpleNamespace(action="update"))
check("换载失败" in buf.getvalue(), "换载失败时报告失败（H3）")

# ---------------------------------------------------------------- 17. doctor --fix
fresh("doctor --fix：apply 分支 0/3/4、TUN 非 root sudo 提示（H1b）")
fixed = []


def fake_apply(a):
    raise SystemExit(fixed.pop(0))


for code, want in ((0, True), (3, True), (4, False), (5, False)):
    fixed[:] = [code]
    out = []
    with patches(pc, cmd_apply=fake_apply,
                 tun_configured=lambda cfg: False):
        got = pc._doctor_fix([("apply", "应用改动")], pc.load_cfg(), quiet=True)
    check(("应用改动" in got) is want, f"apply 退出码 {code} → {'记入 fixed' if want else '不记入 fixed'}")

cfg = pc.load_cfg()
cfg["client"]["tun"]["enabled"] = True
with patches(pc, tun_configured=lambda cfg: True), patches(pc.os, geteuid=lambda: 501):
    with captured() as buf:
        got = pc._doctor_fix([("apply", "应用改动")], cfg, quiet=False)
check(got == [] and "sudo" in buf.getvalue(), "TUN + 非 root → 不跑 apply，提示 sudo")

fresh("doctor --json --fix：quiet 传给 _doctor_fix，JSON 只输出一份")
pc.SYSPROXY_STATE.write_text("{}")
quiet_seen = []
with patches(pc, running_pid=lambda: None,
             core_path=lambda cfg=None: HOME / "missing-core",
             check_config=lambda cfg: (True, ""),
             rule_set_defs=lambda cfg: [],
             sysproxy_state=lambda: {},
             port_open=lambda port, *a, **k: False,
             listener_pids=lambda port: [],
             log_errors=lambda **kw: [],
             utun_ready=lambda iface=None: False,
             dns_misconfigured=lambda cfg=None: [],
             _doctor_fix=lambda fixes, cfg, quiet=False:
             quiet_seen.append(quiet) or ["stub-fixed"]):
    with captured() as buf:
        pc.cmd_doctor(types.SimpleNamespace(json=True, fix=True, check_update=False))
try:
    data = json.loads(buf.getvalue())
except ValueError:
    data = None
check(data is not None and data.get("fixed") == ["stub-fixed"], "doctor --json --fix 的 fixed 字段来自真实执行")
check(quiet_seen == [True], "JSON 模式下 _doctor_fix 用 quiet=True（不污染 stdout）")

fresh("status / doctor：同时展示 cold 与 drift")
pc.running_pid = lambda: 4242
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
c = pc.load_cfg()
c["client"]["proxy_domains"] = list(c["client"]["proxy_domains"]) + ["drift2.example"]
c["client"]["log_level"] = "debug"
pc.save_cfg(c)


def bad_api(path, **kw):
    raise RuntimeError("api down")


with patches(pc, api_get=bad_api, sysproxy_state=lambda: {},
             listener_pids=lambda port: [], utun_ready=lambda iface=None: False,
             dns_misconfigured=lambda cfg=None: []):
    with captured() as buf:
        pc.cmd_status(types.SimpleNamespace(json=False))
stext = buf.getvalue()
check("有改动还没生效" in stext, "status 展示 cold")
check("运行时规则集" in stext and "不一致" in stext, "status 展示 drift")

with patches(pc, running_pid=lambda: 4242,
             core_path=lambda cfg=None: HOME / "missing-core",
             check_config=lambda cfg: (True, ""),
             rule_set_defs=lambda cfg: [],
             sysproxy_state=lambda: {},
             port_open=lambda port, *a, **k: False,
             listener_pids=lambda port: [],
             log_errors=lambda **kw: [],
             utun_ready=lambda iface=None: False,
             dns_misconfigured=lambda cfg=None: [],
             sh=lambda cmd, timeout=None, **kw: (0, "")):
    with captured() as buf:
        pc.cmd_doctor(types.SimpleNamespace(json=False, fix=False, check_update=False))
dtext = buf.getvalue()
check("有改动还没生效" in dtext, "doctor 展示 cold")
check("运行时规则集" in dtext and "不一致" in dtext, "doctor 展示 drift")
pc.running_pid = lambda: None

# ---------------------------------------------------------------- 18. 安全：符号链接与清理
fresh("安全：secure_write / handback / _ApplyLock 拒绝符号链接（C5）")
outside = HOME / "outside-target.txt"
outside.write_text("DO NOT TOUCH\n")
victim = pc.RUNTIME / "victim.json"
os.symlink(outside, victim)
err = raises(PermissionError, lambda: pc.secure_write(victim, "pwned"))
check(err is not None, "secure_write 拒绝写符号链接")
check(outside.read_text() == "DO NOT TOUCH\n", "符号链接目标一个字节都没变")

chowned = []
with patches(pc.os, chown=lambda *a, **kw: chowned.append((a, kw))):
    with patches(pc.os, geteuid=lambda: 0):
        os.environ["SUDO_UID"] = str(os.getuid() + 1)
        os.environ["SUDO_GID"] = str(os.getgid() + 1)
        try:
            pc.handback(victim)
        finally:
            os.environ.pop("SUDO_UID", None)
            os.environ.pop("SUDO_GID", None)
check(chowned == [], "handback 遇到符号链接直接跳过，不 chown（不跟随）")

victim.unlink()
lock_target = HOME / "outside-lock.txt"
lock_target.write_text("KEEP\n")
pc.APPLY_LOCK_PATH.unlink(missing_ok=True)
os.symlink(lock_target, pc.APPLY_LOCK_PATH)
err = raises(TimeoutError, lambda: pc._ApplyLock(timeout=0.1).__enter__())
check(err is not None, "_ApplyLock 拒绝符号链接锁文件")
check(lock_target.read_text() == "KEEP\n", "锁目标文件原样")
pc.APPLY_LOCK_PATH.unlink(missing_ok=True)

fresh("check_rendered：校验失败也必须清掉 .config.check.json")
c = pc.load_cfg()
with patches(pc, core_path=lambda cfg=None: CORE_STUB,
             sh=lambda cmd, timeout=None, **kw: (1, "bad config")):
    okv, why = pc.check_rendered(c)
check(okv is False, "校验失败如实返回 False")
check(not (pc.RUNTIME / ".config.check.json").exists(), "临时校验文件已清理（不残留垃圾）")

# ---------------------------------------------------------------- 收尾
print()
if FAILS:
    print(f"✘ {len(FAILS)} 项失败")
    for f in FAILS:
        print(f"   - {f}")
    sys.exit(1)
print("✔ 全部通过")
