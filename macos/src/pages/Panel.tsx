// 菜单栏面板：状态 + 双列速率 + 60s sparkline + 快速节点 + 快捷开关。
// 独立窗口（label=panel），高度有限，正文可滚动。
import { ArrowDownToLine, ArrowUpFromLine, ChevronRight, ExternalLink, LogOut, Minus, Zap } from "lucide-react";
import { useMemo } from "react";
import { useBackendEvent } from "@/lib/hooks";
import { cx, formatDuration, formatRate, delayTone } from "@/lib/format";
import { hideCurrentWindow, openMainWindow, quitApp } from "@/lib/window";
import { useDataStore, selectActiveNode } from "@/stores/data";
import { useUiStore } from "@/stores/ui";
import { DelayPill, RateNumber, Sparkline, StateOrb } from "@/components/primitives";
import { PRIV_LABEL, powerAction } from "@/lib/actions";
import { toastOk } from "@/lib/errors";

export function Panel() {
  const snapshot = useDataStore((state) => state.snapshot);
  const nodes = useDataStore((state) => state.nodes);
  const rates = useDataStore((state) => state.rates);
  const rateHistory = useDataStore((state) => state.rateHistory);
  const delays = useDataStore((state) => state.delays);
  const busy = useDataStore((state) => state.busy);
  const runPriv = useDataStore((state) => state.runPriv);
  const switchNode = useDataStore((state) => state.switchNode);
  const applySnapshot = useDataStore((state) => state.applySnapshot);
  const applyRates = useDataStore((state) => state.applyRates);
  const activeNode = useDataStore(selectActiveNode);
  const navigate = useUiStore((state) => state.navigate);

  useBackendEvent("snapshot", applySnapshot);
  useBackendEvent("traffic", applyRates);

  const running = snapshot?.running ?? false;
  const downSeries = rateHistory.map((point) => point.down);
  const upSeries = rateHistory.map((point) => point.up);
  // 快速节点：当前出口永远置顶，其余按「已测速优先、延迟升序」补足 3 个。
  // 之前只 filter 未停用再 slice(0,3)，结果当前节点排在第 4 位之后，面板里根本看不到它。
  const quickNodes = useMemo(() => {
    const list = nodes?.nodes ?? [];
    const activeName = nodes?.active ?? null;
    const current = list.find((node) => node.name === activeName) ?? null;
    const rest = list
      .filter((node) => !node.disabled && node.name !== activeName)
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
      .slice(0, current ? 2 : 3);
    return current ? [current, ...rest] : rest;
  }, [nodes, delays]);

  async function togglePower() {
    const key = powerAction(running);
    const ok = await runPriv(key);
    if (ok) toastOk(PRIV_LABEL[key]);
  }

  return (
    <div className="panel drag" data-running={running}>
      <div className="panel-hd">
        <StateOrb state={running ? "online" : "offline"} size="sm" />
        <div className="panel-title-block no-drag">
          <div className="panel-title">
            {running ? "已连接" : "已停止"}
            <span className="panel-sep" aria-hidden="true" />
            <span className="panel-node-name">{snapshot?.active ?? "未选择节点"}</span>
          </div>
          <div className="panel-sub mono">
            {snapshot
              ? running
                ? `${snapshot.active_type ?? "—"} · 已运行 ${formatDuration(snapshot.uptime_sec)}`
                : "内核未运行"
              : "读取状态中…"}
          </div>
        </div>
        <div className="panel-hd-actions no-drag">
          <button
            type="button"
            className="btn btn-icon"
            aria-label="隐藏面板"
            title="隐藏面板"
            onClick={() => void hideCurrentWindow()}
          >
            <Minus aria-hidden="true" />
          </button>
        </div>
      </div>

      <div className="panel-body scroll">
        <div className="panel-rates">
          <RateNumber value={rates.down} direction="down" size="sm" />
          <RateNumber value={rates.up} direction="up" size="sm" />
        </div>

        <div className="panel-spark">
          <div className="panel-spark-item">
            <span className="rate-head" data-dir="down">
              <ArrowDownToLine aria-hidden="true" />
              <span>下行 60s</span>
            </span>
            <Sparkline data={downSeries} tone="down" width={150} height={30} />
          </div>
          <div className="panel-spark-item">
            <span className="rate-head" data-dir="up">
              <ArrowUpFromLine aria-hidden="true" />
              <span>上行 60s</span>
            </span>
            <Sparkline data={upSeries} tone="up" width={150} height={30} />
          </div>
        </div>

        <div className="panel-section">
          <div className="panel-section-hd">
            <span className="section-title">快速节点</span>
            <button
              type="button"
              className="btn btn-sm btn-ghost"
              onClick={() => {
                navigate("nodes");
                void openMainWindow();
              }}
            >
              全部
              <ChevronRight aria-hidden="true" />
            </button>
          </div>
          <div className="panel-nodes">
            {quickNodes.length === 0 ? (
              <div className="panel-empty">暂无可用节点</div>
            ) : (
              quickNodes.map((node) => {
                const active = node.name === (nodes?.active ?? null);
                const delay = delays[node.name] ?? null;
                return (
                  <button
                    key={node.name}
                    type="button"
                    className="panel-node"
                    data-active={active}
                    disabled={busy != null || active}
                    onClick={() => void switchNode(node.name)}
                  >
                    <span className="node-dot" data-tone={delayTone(delay)} />
                    <span className="panel-node-main">
                      <span className="panel-node-title">{node.name}</span>
                      <span className="panel-node-sub mono">{node.type}</span>
                    </span>
                    {active ? (
                      <span className="pill pill-ok panel-node-current">当前</span>
                    ) : (
                      /* 没测速结果时不渲染 muted 的「−」，它看着像个可用按钮。 */
                      delay != null && <DelayPill delay={delay} />
                    )}
                  </button>
                );
              })
            )}
          </div>
        </div>

        <div className="panel-section">
          <div className="panel-section-hd">
            <span className="section-title">快捷开关</span>
          </div>
          <div className="panel-toggles">
            <button
              type="button"
              className={cx("panel-toggle", running && "is-on")}
              disabled={busy != null}
              onClick={() => void togglePower()}
            >
              <Zap aria-hidden="true" />
              <span>{running ? "停止代理" : "启动代理"}</span>
            </button>
            <button
              type="button"
              className={cx("panel-toggle", snapshot?.tun_enabled && "is-on")}
              disabled={busy != null}
              onClick={() => void runPriv(snapshot?.tun_enabled ? "stop" : "restartTun")}
            >
              <span className="dot" aria-hidden="true" />
              <span>TUN {snapshot?.tun_enabled ? "已开" : "已关"}</span>
            </button>
            <button
              type="button"
              className="panel-toggle"
              disabled={busy != null}
              onClick={() => void runPriv("dnsOn")}
            >
              <span className="dot" aria-hidden="true" />
              <span>重下发 DNS</span>
            </button>
            <button
              type="button"
              className="panel-toggle"
              onClick={() => {
                navigate("settings");
                void openMainWindow();
              }}
            >
              <ExternalLink aria-hidden="true" />
              <span>打开设置</span>
            </button>
          </div>
        </div>
      </div>

      <div className="panel-foot">
        <button type="button" className="btn btn-sm btn-primary btn-block" onClick={() => void openMainWindow()}>
          打开主界面
        </button>
        <button type="button" className="btn btn-sm btn-ghost" title="退出 ProxyCtl" onClick={() => void quitApp()}>
          <LogOut aria-hidden="true" />
          退出
        </button>
      </div>

      <div className="panel-meta mono">
        {activeNode ? `${activeNode.type} · ${formatRate(rates.down)}` : "—"} · v{snapshot?.version ?? "—"}
      </div>
    </div>
  );
}
