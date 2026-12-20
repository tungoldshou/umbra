// 菜单栏面板（380×560）：状态头 + 双速率与 60s 下行曲线 + 系统代理 / TUN + 快速节点 + 底部动作。
// 纯色底 + 1px 描边，无玻璃模糊、无渐变；启停保留在头部（Power），TUN 走特权助手白名单命令。
import { useMemo } from "react";
import { Check, ChevronRight, LogOut, Minus, Plug, Power, Radio, ShieldCheck, Wrench } from "lucide-react";
import { DelayPill, IconButton, RateNumber, Segmented, Sparkline, StatusChip, StatusDot, Switch } from "@/components/primitives";
import { useBackendEvent } from "@/lib/hooks";
import { PRIV_LABEL, powerAction } from "@/lib/actions";
import { toastOk } from "@/lib/errors";
import { delayTone, formatDuration } from "@/lib/format";
import { hideCurrentWindow, openMainWindow, quitApp } from "@/lib/window";
import { useDataStore } from "@/stores/data";
import "@/styles/pages/panel.css";

export function Panel() {
  const snapshot = useDataStore((state) => state.snapshot);
  const nodes = useDataStore((state) => state.nodes);
  const rates = useDataStore((state) => state.rates);
  const rateHistory = useDataStore((state) => state.rateHistory);
  const delays = useDataStore((state) => state.delays);
  const busy = useDataStore((state) => state.busy);
  const runPriv = useDataStore((state) => state.runPriv);
  const switchNode = useDataStore((state) => state.switchNode);
  const setMode = useDataStore((state) => state.setMode);
  const applySnapshot = useDataStore((state) => state.applySnapshot);
  const applyRates = useDataStore((state) => state.applyRates);

  useBackendEvent("snapshot", applySnapshot);
  useBackendEvent("traffic", applyRates);

  const running = snapshot?.running ?? false;
  // TUN 开关要说真话：内核没跑的时候 tun_iface 一定是空的，但 nodes.json 里
  // tun.enabled 可能还是 true —— 以前这就显示成「已接管」并给一个打开的开关，
  // 点「关」反而会走 restart 把代理启动起来。
  const tunReady = Boolean(running && snapshot?.tun_ready);
  const tunLabel = !snapshot
    ? "—"
    : !running
      ? (snapshot.tun_enabled ? "已配置（内核未运行）" : "未启用")
      : !snapshot.tun_enabled
        ? "未启用"
        : snapshot.tun_ready
          ? (snapshot.tun_iface ?? "已接管")
          : "未接管";
  const activeName = snapshot?.active ?? nodes?.active ?? null;
  const activeDelay = activeName != null ? (delays[activeName] ?? null) : null;
  const downSeries = rateHistory.map((point) => point.down);

  // 系统代理只有读取接口（helperd 白名单里没有开关命令），这里只做状态展示。
  const proxied = Object.entries(snapshot?.sysproxy ?? {})
    .filter(([, state]) => state.enabled)
    .map(([name]) => name);

  // 快速节点：当前出口永远置顶，其余按「已测速优先、延迟升序」补足 3 个。
  const quickNodes = useMemo(() => {
    const list = nodes?.nodes ?? [];
    const current = list.find((node) => node.name === nodes?.active) ?? null;
    const rest = list
      .filter((node) => !node.disabled && node.name !== nodes?.active)
      .sort((a, b) => {
        const da = delays[a.name];
        const db = delays[b.name];
        if (da != null || db != null) {
          if (da == null) return 1;
          if (db == null) return -1;
          if (da !== db) return da - db;
        }
        return a.name.localeCompare(b.name);
      })
      .slice(0, current ? 2 : 3); // 当前出口 + 2 个备选，合计 3 行
    return current ? [current, ...rest] : rest;
  }, [nodes, delays]);

  // 助手状态：面板底部一行只读摘要用（安装过但没跑起来时给 warn）。
  const helperChip = snapshot?.helper?.running
    ? { value: "就绪", tone: "ok" as const }
    : snapshot?.helper?.installed
      ? { value: "未运行", tone: "warn" as const }
      : { value: "未安装", tone: "off" as const };

  const subline = snapshot
    ? running
      ? [
          snapshot.active_type ?? "—",
          `已运行 ${formatDuration(snapshot.uptime_sec)}`,
          activeDelay != null ? `${activeDelay} ms` : null,
        ]
          .filter(Boolean)
          .join(" · ")
      : "内核未运行"
    : "读取状态中…";

  async function togglePower() {
    const key = powerAction(running);
    const ok = await runPriv(key);
    if (ok) toastOk(PRIV_LABEL[key]);
  }

  return (
    <main className="panel drag" aria-label="菜单栏面板" data-running={running ? "true" : "false"}>
      <header className="panel-hd">
        <div className="panel-hd-head">
          <div className="panel-hd-row">
            <StatusDot tone={running ? "ok" : "muted"} size="sm" />
            <span className="panel-state">{running ? "已连接" : "已停止"}</span>
            <span className="panel-current-name">{snapshot?.active ?? "未选择节点"}</span>
          </div>
          <div className="panel-sub mono">{subline}</div>
        </div>
        <div className="panel-hd-actions no-drag">
          <IconButton
            icon={Power}
            label={running ? "停止代理" : "启动代理"}
            disabled={busy != null}
            onClick={() => void togglePower()}
          />
          <IconButton icon={Minus} label="隐藏面板" onClick={() => void hideCurrentWindow()} />
        </div>
      </header>

      <div className="panel-body scroll">
        <div className="panel-rates">
          <RateNumber value={rates.down} direction="down" label="下行" />
          <RateNumber value={rates.up} direction="up" label="上行" />
        </div>

        <div className="panel-spark">
          <div className="panel-spark-label">下行 60 秒</div>
          <Sparkline data={downSeries} tone="down" width={320} height={28} />
        </div>

        <div className="panel-group">
          <div className="field">
            <span className="field-label">分流模式</span>
            <div className="field-trail">
              <Segmented
                size="sm"
                ariaLabel="分流模式"
                value={(snapshot?.clash_mode as "Rule" | "Global" | "Direct") || "Rule"}
                options={[
                  { value: "Rule", label: "规则" },
                  { value: "Global", label: "全局" },
                  { value: "Direct", label: "直连" },
                ]}
                onChange={(mode) => {
                  if (!running || busy != null) return;
                  void setMode(mode);
                }}
              />
            </div>
          </div>
          <div
            className="field"
            title="当前版本只读取系统代理状态，修改请在「系统设置 › 网络」中操作"
          >
            <span className="field-label">系统代理</span>
            <div className="field-trail">
              <span className="panel-trail">{proxied.length > 0 ? proxied.join("、") : "全部关闭"}</span>
              <Switch
                checked={proxied.length > 0}
                onChange={() => undefined}
                disabled
                label="系统代理（只读）"
              />
            </div>
          </div>
          <div className="field">
            <span className="field-label">TUN</span>
            <div className="field-trail">
              <span className="panel-trail">{tunLabel}</span>
              <Switch
                checked={tunReady}
                onChange={(next) => void runPriv(next ? "restartTun" : "restartSys")}
                disabled={busy != null || !running}
                label="TUN 接管全局流量"
              />
            </div>
          </div>
        </div>

        <div className="panel-facts">
          <div className="status-chips">
            <StatusChip icon={Plug} label="端口" value={snapshot?.port ?? "—"} />
            <StatusChip icon={Radio} label="API" value={snapshot?.api_port ?? "—"} />
            <StatusChip
              icon={ShieldCheck}
              label="DNS"
              value={snapshot?.dns_misconfigured.length ? "被改写" : "已加密"}
              tone={snapshot?.dns_misconfigured.length ? "warn" : "ok"}
            />
            <StatusChip icon={Wrench} label="助手" value={helperChip.value} tone={helperChip.tone} />
          </div>
        </div>

        <section className="panel-section">
          <div className="panel-section-hd">
            <span className="panel-section-title">快速节点</span>
            <button type="button" className="btn btn-sm btn-ghost" onClick={() => void openMainWindow("nodes")}>
              全部
              <ChevronRight aria-hidden="true" />
            </button>
          </div>
          <div className="panel-nodes">
            {quickNodes.length === 0 ? (
              <div className="panel-empty">暂无可用节点</div>
            ) : (
              quickNodes.map((node) => {
                const active = node.name === activeName;
                const delay = delays[node.name] ?? null;
                return (
                  <button
                    key={node.name}
                    type="button"
                    className="panel-node"
                    data-active={active ? "true" : undefined}
                    disabled={busy != null || active}
                    onClick={() => void switchNode(node.name)}
                    title={active ? `${node.name}（当前出口）` : `切换到 ${node.name}`}
                  >
                    <span className="node-dot" data-tone={delayTone(delay)} />
                    <span className="panel-node-name">{node.name}</span>
                    <span className="panel-node-type mono">{node.type}</span>
                    <span className="panel-node-trail">
                      {active ? (
                        <Check aria-hidden="true" className="panel-check" />
                      ) : delay != null ? (
                        <DelayPill delay={delay} />
                      ) : null}
                    </span>
                  </button>
                );
              })
            )}
          </div>
        </section>
      </div>

      <footer className="panel-foot">
        <button type="button" className="btn btn-primary btn-block" onClick={() => void openMainWindow()}>
          打开主界面
        </button>
        <IconButton icon={LogOut} label="退出 ProxyCtl" onClick={() => void quitApp()} />
      </footer>
    </main>
  );
}
