#!/usr/bin/env python3
"""apply 引擎（运行时规则集 + diff + 热应用 + 预检重启 + 回滚）的脚本式测试。

和 tests/test_tun.py 一样是本仓库的老式写法：没有 pytest，一路 check() 下去，
最后打印失败清单并以非零退出。理由：CI 里只跑 python3 tests/xxx.py，没有依赖。

这些用例跑在临时 HOME 里（PROXYCTL_HOME），系统代理 / DNS / TUN 全部打桩 ——
测试绝不允许碰真机的网络设置。需要真内核的用例在 bin/sing-box 缺失时跳过。
"""
import contextlib
import importlib.machinery
import importlib.util
import io
import json
import os
import pathlib
import shutil
import sys
import tempfile
import time

REPO = pathlib.Path(__file__).resolve().parent.parent
HOME = pathlib.Path(tempfile.mkdtemp(prefix="pc-apply-test-"))
os.environ["PROXYCTL_HOME"] = str(HOME)

_loader = importlib.machinery.SourceFileLoader("pc", str(REPO / "proxyctl"))
_spec = importlib.util.spec_from_loader("pc", _loader)
pc = importlib.util.module_from_spec(_spec)
sys.modules["pc"] = pc
_loader.exec_module(pc)

FAILS = []


def check(cond, msg):
    if cond:
        print(f"  ✔ {msg}")
    else:
        print(f"  ✘ {msg}")
        FAILS.append(msg)


def section(name):
    print(f"\n[{name}]")


# ---------------------------------------------------------------- 打桩：不碰真机
calls = []
pc.sysproxy_on = lambda cfg=None: calls.append("sysproxy_on")
pc.sysproxy_off = lambda quiet=False: calls.append("sysproxy_off")
pc.dns_override_on = lambda cfg: calls.append("dns_on")
pc.dns_override_off = lambda quiet=False: calls.append("dns_off")
pc.dns_misconfigured = lambda cfg=None: []
pc.utun_ready = lambda iface=None: True
pc.delay_test = lambda name, api=None, timeout=6: 12

NODES = json.loads((REPO / "tests" / "fixtures" / "nodes.sample.json").read_text())
CORE = REPO / "bin" / "sing-box"
NODES["core"]["path"] = str(CORE)
pc.CFG_PATH.write_text(json.dumps(NODES, ensure_ascii=False, indent=2))
pc.RUNTIME.mkdir(parents=True, exist_ok=True)
HAS_CORE = CORE.exists()


# 这台开发机的 10808 上真的跑着代理；测试不能去等它腾出端口
pc.wait_port_free = lambda port, timeout=3.0: True


def fresh(title):
    """每个用例从干净的配置与 runtime 开始，避免互相影响。"""
    section(title)
    pc.CFG_PATH.write_text(json.dumps(NODES, ensure_ascii=False, indent=2))
    for p in (pc.APPLIED_PATH, pc.APPLIED_CONFIG_PATH, pc.ROLLBACK_CONFIG_PATH):
        pathlib.Path(p).unlink(missing_ok=True)
    shutil.rmtree(pc.ruleset_dir(), ignore_errors=True)
    pc.write_rule_files(pc.load_cfg(), force=True)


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
bad_ok, why = pc.validate_ruleset_file(c, pc.RS_PROXY, '{"version":3,"rules":[{"domainn":["x"]}]}')
check(bad_ok is False, "schema 坏文本被 rule-set compile 拦下（预检是真校验，不是走过场）")
real = pc.render_rule_files(c)[pc.RS_PROXY][1]
good_ok, _ = pc.validate_ruleset_file(c, pc.RS_PROXY, real)
check(good_ok is True, "正常渲染的文本通过预检")

# 预检失败 → 一个字节都不写
real_render = pc.render_rule_files
pc.render_rule_files = lambda cfg: {t: (p, " 坏文本 ") for t, (p, _x) in real_render(cfg).items()}
okh, done, why = pc.hot_apply(c, plan)
pc.render_rule_files = real_render
check(okh is False and done == [], "预检失败 → 什么都不写、也不报已生效")
check(pc.ruleset_path(pc.RS_PROXY).read_text() == before, "线上文件保持原样")

# 成功路径：写盘 + 快照更新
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
real_wait = pc.wait_ruleset_reload
pc.wait_ruleset_reload = lambda tags, offset, timeout=0.8: {pc.RS_PROXY: "reload rule-set bad: ERROR"}
try:
    okh, done, why = pc.hot_apply(c, plan)
finally:
    pc.wait_ruleset_reload = real_wait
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
fresh("预检重启：配置校验失败时绝不停内核")
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
stopped = []
real_stop = pc.stop_core
real_try = pc.start_core_try
pc.stop_core = lambda quiet=False, clear_active=True: stopped.append(1)
c = pc.load_cfg()
c["client"]["listen"] = "999.999.999.999"      # sing-box 一定拒绝
pc.save_cfg(c)
res = pc.prepared_restart(c, quiet=True, do_test=False)
check(res["ok"] is False, "配置校验失败 → 重启中止")
check(stopped == [], "内核一次都没停（校验在停机之前）")

fresh("预检重启：新配置起不来就回滚到旧配置")
pc.write_config(pc.load_cfg())
pc.record_applied(pc.load_cfg())
old_conf = pathlib.Path(pc.APPLIED_CONFIG_PATH).read_text()
c = pc.load_cfg()
c["client"]["log_level"] = "debug"
pc.save_cfg(c)
started = []


def fake_try(cfg, config_path=None, quiet=False):
    started.append(str(config_path))
    if len(started) == 1:
        return False, "（测试）新配置起不来"
    return True, "pid 999"


pc.start_core_try = fake_try
pc.reload_effect_mismatch = lambda cfg: ""
pc.stop_core = lambda quiet=False, clear_active=True: None
pc._post_start = lambda cfg, **kw: {"tun_ok": True, "sysproxy": "kept", "delay": None, "error": None}
res = pc.prepared_restart(c, quiet=True, do_test=False)
check(res["state"] == "rolled_back", "新配置起不来 → 回滚并重新启动")
check(len(started) == 2 and started[1] == str(pc.ROLLBACK_CONFIG_PATH), "第二次用的是旧的 rollback-config.json")
check("已回滚到旧配置" in res["detail"], "detail 说清发生了什么")
pc.start_core_try = real_try
pc.stop_core = real_stop

# ---------------------------------------------------------------- 6. 锁
fresh("并发：两个 apply 不能同时改内核")
lock1 = pc._ApplyLock(timeout=0.1)
lock1.__enter__()
try:
    try:
        pc._ApplyLock(timeout=0.1).__enter__()
        second_ok = True
    except TimeoutError:
        second_ok = False
    check(second_ok is False, "第二个 apply 拿不到锁（不会两个进程同时改规则集）")
finally:
    lock1.__exit__(None, None, None)
try:
    lk = pc._ApplyLock(timeout=0.1)
    lk.__enter__()
    lk.__exit__(None, None, None)
    check(True, "锁释放后可以再次获取")
except TimeoutError:
    check(False, "锁释放后可以再次获取")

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
    print("  · 跳过（bin/sing-box 不存在）")
else:
    c = pc.load_cfg()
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

# ---------------------------------------------------------------- 收尾
print()
if FAILS:
    print(f"✘ {len(FAILS)} 项失败")
    for f in FAILS:
        print(f"   - {f}")
    sys.exit(1)
print("✔ 全部通过")
