// 概览：一眼看清「现在通不通、出口是谁、跑得多快、链路健康吗」。
// 数据全部来自 data store；本页只做事件订阅（traffic/snapshot）与展示。
import { useMemo } from "react";
import {
  AlertTriangle,
  ArrowDownToLine,
  ArrowUpFromLine,
  CheckCircle2,
  Copy,
  FolderOpen,
  Gauge,
  Info,
  Power,
  RefreshCw,
  RotateCw,
  Timer,
  Wrench,
  XCircle,
} from "lucide-react";
import { backend } from "@/lib/backend";
import { copyText, useBackendEvent } from "@/lib/hooks";
import { toastError, toastOk } from "@/lib/errors";
import { PRIV_LABEL, powerAction } from "@/lib/actions";
import { cx, formatBytes, formatDuration, formatRate, formatTimeShort } from "@/lib/format";
import { useDataStore } from "@/stores/data";
import { useUiStore } from "@/stores/ui";
import type { DoctorCheck } from "@/lib/types";
import {
  Card,
  DelayPill,
  ErrorState,
  Metric,
  PageHeader,
  RateNumber,
  SectionHead,
  Skeleton,
  Sparkline,
  StateOrb,
  StatusChip,
} from "@/components/primitives";
import { AreaChart, type AreaChartPoint, type AreaChartSeries } from "@/components/charts";
import { NodeRow } from "@/components/NodeRow";

const SERIES: AreaChartSeries[] = [
  { key: "down", label: "下行", tone: "down" },
  { key: "up", label: "上行", tone: "up" },
];

// 体检行的级别不能只靠颜色/图标区分，读屏要能听到「警告 / 错误」这类词。
const CHECK_LEVEL_LABEL: Record<string, string> = {
  ok: "通过",
  info: "提示",
  warn: "警告",
  error: "错误",
};

function checkIcon(level: DoctorCheck["level"]) {
  switch (level) {
    case "warn":
      return AlertTriangle;
    case "error":
      return XCircle;
    case "info":
      return Info;
    default:
      return CheckCircle2;
  }
}

export function OverviewPage() {
  const snapshot = useDataStore((state) => state.snapshot);
  const snapshotStatus = useDataStore((state) => state.snapshotStatus);
  const nodes = useDataStore((state) => state.nodes);
  const delays = useDataStore((state) => state.delays);
  const rates = useDataStore((state) => state.rates);
  const rateHistory = useDataStore((state) => state.rateHistory);
  const traffic = useDataStore((state) => state.traffic);
  const trafficStatus = useDataStore((state) => state.trafficStatus);
  const doctor = useDataStore((state) => state.doctor);
  const doctorStatus = useDataStore((state) => state.doctorStatus);
  const busy = useDataStore((state) => state.busy);
  const boot = useDataStore((state) => state.boot);

  const applyRates = useDataStore((state) => state.applyRates);
  const applySnapshot = useDataStore((state) => state.applySnapshot);
  const runPriv = useDataStore((state) => state.runPriv);
  const testNodes = useDataStore((state) => state.testNodes);
  const switchNode = useDataStore((state) => state.switchNode);
  const loadTraffic = useDataStore((state) => state.loadTraffic);
  const loadDoctor = useDataStore((state) => state.loadDoctor);
  const navigate = useUiStore((state) => state.navigate);

  // 实时速率 + 状态推送（1s / 3s 由后端节流，这里只负责落地）
  useBackendEvent("traffic", applyRates);
  useBackendEvent("snapshot", applySnapshot);

  const running = snapshot?.running ?? false;
  const activeNode = nodes?.nodes.find((node) => node.name === nodes.active) ?? null;
  const activeDelay = nodes?.active ? (delays[nodes.active] ?? null) : null;

  const samples = useMemo(
    () => [...traffic].sort((a, b) => new Date(a.at).getTime() - new Date(b.at).getTime()),
    [traffic],
  );

  const points = useMemo<AreaChartPoint[]>(
    () =>
      samples.map((sample) => ({
        at: new Date(sample.at).getTime(),
        values: { down: sample.down_rate, up: sample.up_rate },
      })),
    [samples],
  );

  const stats = useMemo(() => {
    if (samples.length === 0) return { downTotal: 0, upTotal: 0, peakDown: 0, peakUp: 0, avgDown: 0 };
    const first = samples[0];
    const last = samples[samples.length - 1];
    const peakDown = Math.max(...samples.map((sample) => sample.down_rate));
    const peakUp = Math.max(...samples.map((sample) => sample.up_rate));
    const avgDown = samples.reduce((sum, sample) => sum + sample.down_rate, 0) / samples.length;
    return {
      downTotal: Math.max(0, last.down - first.down),
      upTotal: Math.max(0, last.up - first.up),
      peakDown,
      peakUp,
      avgDown,
    };
  }, [samples]);

  const avgDelay = useMemo(() => {
    const values = Object.values(delays).filter((value): value is number => value != null);
    if (values.length === 0) return null;
    return Math.round(values.reduce((sum, value) => sum + value, 0) / values.length);
  }, [delays]);

  const recentNodes = useMemo(() => {
    if (!nodes) return [];
    const list = [...nodes.nodes];
    list.sort((a, b) => {
      if (a.name === nodes.active) return -1;
      if (b.name === nodes.active) return 1;
      if (a.disabled !== b.disabled) return a.disabled ? 1 : -1;
      return (delays[a.name] ?? Number.MAX_SAFE_INTEGER) - (delays[b.name] ?? Number.MAX_SAFE_INTEGER);
    });
    return list.slice(0, 4);
  }, [nodes, delays]);

  const sparkData = useMemo(() => rateHistory.map((point) => point.down), [rateHistory]);

  const orbState = !snapshot ? "offline" : running ? (snapshot.tun_ready ? "online" : "connecting") : "offline";

  const handlePower = () => {
    void runPriv(powerAction(running));
  };

  const handleCopy = async () => {
    if (!snapshot) return;
    const address = `127.0.0.1:${snapshot.port}`;
    const ok = await copyText(address);
    if (ok) toastOk("代理地址已复制", address);
    else toastError({ code: "clipboard", message: "复制失败", hint: "请手动复制 " + address });
  };

  const handleOpenLogs = async () => {
    try {
      await backend.openLogFolder();
    } catch (error) {
      toastError(error, "无法打开日志目录");
    }
  };

  if (snapshotStatus === "loading" && !snapshot) {
    return (
      <div className="page-body">
        <PageHeader eyebrow="OVERVIEW" title="概览" desc="正在读取运行状态…" />
        <Skeleton rows={4} />
      </div>
    );
  }

  if (snapshotStatus === "error" && !snapshot) {
    return (
      <div className="page-body">
        <PageHeader eyebrow="OVERVIEW" title="概览" />
        <ErrorState message="无法读取运行状态，请确认内核与特权助手是否正常。" onRetry={() => void useDataStore.getState().loadSnapshot()} />
      </div>
    );
  }

  return (
    <div className="page-body">
      <PageHeader
        eyebrow="OVERVIEW"
        title="概览"
        desc="实时出口、链路质量与近 24 小时流量。数据每秒刷新，切页自动退订。"
        actions={
          <>
            <button type="button" className="btn" onClick={() => void testNodes()} disabled={busy != null}>
              <Gauge aria-hidden="true" />
              测速
            </button>
            <button type="button" className="btn" onClick={() => void loadTraffic(24)} disabled={trafficStatus === "loading"}>
              <RefreshCw aria-hidden="true" />
              刷新
            </button>
            <button
              type="button"
              className={cx("btn", running ? "btn-danger" : "btn-primary")}
              onClick={handlePower}
              disabled={busy != null}
            >
              <Power aria-hidden="true" />
              {running ? "停止内核" : "启动内核"}
            </button>
          </>
        }
      />

      {/* ---------------------------------------------------------- hero */}
      <section className="card card-lit hero">
        <div className="hero-status">
          <StateOrb state={orbState} size="lg" />
          <div className="hero-status-main">
            <div className="hero-title">
              {running ? "代理运行中" : "代理已停止"}
              <span className={cx("pill", running ? "pill-ok" : "pill-muted")}>
                <span className={running ? "dot dot-live" : "dot"} />
                {running ? "ONLINE" : "OFFLINE"}
              </span>
            </div>
            <div className="hero-sub">
              {running ? (
                <>
                  已运行 <b className="mono">{formatDuration(snapshot?.uptime_sec ?? null)}</b>
                  {snapshot?.pid ? <span className="mono"> · PID {snapshot.pid}</span> : null}
                  {snapshot?.port ? <span className="mono"> · 端口 {snapshot.port}</span> : null}
                </>
              ) : (
                <>内核未运行，启动后自动接管 TUN 与系统代理。</>
              )}
            </div>
            <div className="status-chips">
              <StatusChip
                icon={Power}
                label="出口"
                value={activeNode ? activeNode.name : "—"}
                tone={activeNode ? "ok" : "off"}
                title={activeNode ? [activeNode.name, snapshot?.active_server].filter(Boolean).join(" · ") : undefined}
              />
              <span className="status-chip" title="当前节点延迟">
                <Timer aria-hidden="true" />
                <span>延迟</span>
                <DelayPill delay={activeDelay} />
              </span>
              <StatusChip
                icon={Wrench}
                label="TUN"
                value={snapshot?.tun_iface ?? (snapshot?.tun_enabled ? "已启用" : "未启用")}
                tone={snapshot?.tun_ready ? "ok" : snapshot?.tun_enabled ? "warn" : "off"}
                title={snapshot?.tun_ready ? "TUN 已就绪" : "TUN 未就绪"}
              />
              <StatusChip
                icon={Info}
                label="DNS"
                value={snapshot?.dns.length ? `加密 · ${snapshot.dns.length} 个上游` : "系统默认"}
                tone={snapshot?.dns_misconfigured.length ? "warn" : snapshot?.dns.length ? "ok" : "off"}
                title={
                  snapshot
                    ? [
                        snapshot.dns.length ? `DoH：${snapshot.dns.join("\n")}` : "系统默认 DNS",
                        snapshot.dns_misconfigured.length ? `异常：${snapshot.dns_misconfigured.join(", ")}` : "",
                      ]
                        .filter(Boolean)
                        .join("\n")
                    : undefined
                }
              />
            </div>
          </div>
        </div>

        <div className="hero-rates">
          <div className="rate-pair">
            <RateNumber direction="down" value={rates.down} size="lg" />
            <RateNumber direction="up" value={rates.up} size="lg" />
          </div>
          <div className="hero-spark">
            <div className="hero-spark-hd">
              <span>近 60 秒下行</span>
              <span className="mono">{formatRate(stats.avgDown)}</span>
            </div>
            <Sparkline data={sparkData} width={200} height={52} tone="down" />
          </div>
        </div>

        <div className="hero-actions">
          <button
            type="button"
            className={cx("btn", running ? "btn-danger" : "btn-primary", "btn-lg")}
            onClick={handlePower}
            disabled={busy != null}
          >
            <Power aria-hidden="true" />
            {running ? "停止" : "启动"}
          </button>
          <button
            type="button"
            className="btn btn-lg"
            onClick={() => void runPriv(running ? "restartTun" : "start")}
            disabled={busy != null}
          >
            <RotateCw aria-hidden="true" />
            {running ? "重启" : "启动 TUN"}
          </button>
          <button type="button" className="btn btn-lg" onClick={handleCopy} disabled={!snapshot}>
            <Copy aria-hidden="true" />
            复制代理地址
          </button>
        </div>
      </section>

      {/* -------------------------------------------------------- metrics */}
      <div className="metric-grid">
        <Metric
          icon={ArrowDownToLine}
          label="24 小时下行"
          value={formatBytes(stats.downTotal)}
          foot={<span className="mono">峰值 {formatRate(stats.peakDown)}</span>}
        />
        <Metric
          icon={ArrowUpFromLine}
          label="24 小时上行"
          value={formatBytes(stats.upTotal)}
          foot={<span className="mono">峰值 {formatRate(stats.peakUp)}</span>}
        />
        <Metric
          icon={Gauge}
          label="平均延迟"
          value={avgDelay == null ? "—" : String(avgDelay)}
          unit={avgDelay == null ? undefined : "ms"}
          foot={
            <span>
              当前 <DelayPill delay={activeDelay} />
            </span>
          }
        />
        <Metric
          icon={Timer}
          label="运行时长"
          value={running ? formatDuration(snapshot?.uptime_sec ?? null) : "未运行"}
          foot={<span className="mono">更新于 {snapshot ? formatTimeShort(new Date(snapshot.updated_at * 1000).toISOString()) : "—"}</span>}
        />
      </div>

      {/* ----------------------------------------------------- 图表 + 节点 */}
      <div className="grid-2-1">
        <Card
          title="24 小时流量"
          subtitle={`下行均值 ${formatRate(stats.avgDown)} · 采样 ${traffic.length} 个点`}
          action={
            <span className="chart-legend">
              {SERIES.map((item) => (
                <span key={item.key} className="chart-legend-item">
                  <span
                    className="chart-legend-dot"
                    style={{ background: item.tone === "up" ? "var(--chart-up)" : "var(--chart-down)" }}
                  />
                  <span className="chart-legend-label">{item.label}</span>
                </span>
              ))}
            </span>
          }
        >
          <AreaChart
            points={points}
            series={SERIES}
            height={216}
            formatValue={formatRate}
            formatAxis={formatBytes}
            formatTime={(at) => formatTimeShort(new Date(at).toISOString())}
            emptyHint={trafficStatus === "loading" ? "正在读取流量历史…" : "暂无流量采样"}
            label="24 小时流量趋势：下行与上行"
          />
        </Card>

        <Card
          title="节点"
          subtitle={nodes ? `${nodes.nodes.length} 个节点 · 当前 ${nodes.active ?? "无"}` : "读取中…"}
          action={
            <button type="button" className="btn btn-sm btn-ghost" onClick={() => navigate("nodes")}>
              全部节点
            </button>
          }
        >
          {recentNodes.length === 0 ? (
            <Skeleton rows={4} />
          ) : (
            <div className="row-list node-list-compact">
              {recentNodes.map((node) => (
                <NodeRow
                  key={node.name}
                  node={node}
                  active={node.name === nodes?.active}
                  delay={delays[node.name] ?? null}
                  busy={busy != null}
                  onSwitch={() => void switchNode(node.name)}
                />
              ))}
            </div>
          )}
        </Card>
      </div>

      {/* --------------------------------------------------- 体检 + 操作条 */}
      <div className="grid-2">
        <Card
          title="体检摘要"
          subtitle={doctor ? (doctor.ok ? "未发现需要处理的问题" : `${doctor.problems.length} 项待处理`) : "读取中…"}
          action={
            <button type="button" className="btn btn-sm" onClick={() => void loadDoctor()} disabled={doctorStatus === "loading"}>
              <RefreshCw aria-hidden="true" />
              重跑
            </button>
          }
        >
          {doctorStatus === "loading" && !doctor ? (
            <Skeleton rows={4} />
          ) : doctor ? (
            <div className="check-list">
              {doctor.checks.slice(0, 5).map((check, index) => {
                const Icon = checkIcon(check.level);
                return (
                  <div key={index} className="check-row" data-level={check.level}>
                    <span className="check-icon" data-level={check.level}>
                      <Icon aria-hidden="true" />
                    </span>
                    <span className="sr-only">{CHECK_LEVEL_LABEL[check.level] ?? "提示"}：</span>
                    <span>{check.message}</span>
                  </div>
                );
              })}
              {doctor.fixable.length > 0 && (
                <button
                  type="button"
                  className="btn btn-sm btn-primary"
                  onClick={() => void runPriv("doctorFix")}
                  disabled={busy != null}
                >
                  <Wrench aria-hidden="true" />
                  一键修复 {doctor.fixable.length} 项
                </button>
              )}
            </div>
          ) : (
            <ErrorState message="体检数据不可用" onRetry={() => void loadDoctor()} />
          )}
        </Card>

        <Card title="快捷操作" subtitle="常用动作，无需离开概览">
          <div className="action-grid">
            <button type="button" className="btn" onClick={() => void testNodes()} disabled={busy != null || !running}>
              <Gauge aria-hidden="true" />
              全部测速
            </button>
            <button
              type="button"
              className="btn"
              onClick={() => void runPriv("restart")}
              disabled={busy != null || !running}
            >
              <RotateCw aria-hidden="true" />
              重启内核
            </button>
            <button type="button" className="btn" onClick={() => void runPriv("repair")} disabled={busy != null}>
              <Wrench aria-hidden="true" />
              TUN 自救
            </button>
            <button type="button" className="btn" onClick={handleOpenLogs}>
              <FolderOpen aria-hidden="true" />
              日志目录
            </button>
          </div>
          <SectionHead title="当前状态" hint={busy ? (PRIV_LABEL[busy as keyof typeof PRIV_LABEL] ?? busy) : "空闲"} />
          <div className="kv">
            <span className="kv-k">内核版本</span>
            <span className="kv-v">{snapshot?.core_version ?? "—"}</span>
          </div>
          <div className="kv">
            <span className="kv-k">API 端口</span>
            <span className="kv-v">{snapshot?.api_port ?? "—"}</span>
          </div>
          <div className="kv">
            <span className="kv-k">特权助手</span>
            <span className="kv-v">{snapshot?.helper.installed ? (snapshot.helper.running ? "已就绪" : "已安装未运行") : "未安装"}</span>
          </div>
          <div className="kv">
            <span className="kv-k">轮询间隔</span>
            <span className="kv-v">
              快照 {boot?.settings.poll.snapshot ?? 3}s · 连接 {boot?.settings.poll.connections ?? 2}s
            </span>
          </div>
        </Card>
      </div>
    </div>
  );
}
