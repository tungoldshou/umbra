// 概览：一眼看清「现在通不通、出口是谁、跑得多快、链路健康吗」。
// 数据全部来自 data store；实时快照 / 速率事件已由 App 全局订阅，本页只读，不重复订阅。
import "@/styles/pages/overview.css";

import { useMemo } from "react";
import {
  AlertTriangle,
  ArrowRightLeft,
  CheckCircle2,
  Copy,
  Gauge,
  Globe,
  Info,
  Power,
  RefreshCw,
  RotateCw,
  ShieldCheck,
  Wrench,
  XCircle,
} from "lucide-react";
import { copyText, useMeasure } from "@/lib/hooks";
import { toastError, toastOk } from "@/lib/errors";
import { powerAction } from "@/lib/actions";
import { byteAxisLabel, cx, formatBytes, formatCount, formatDuration, formatRate, formatTimeShort, sumCounterDeltas } from "@/lib/format";
import { useDataStore } from "@/stores/data";
import { useUiStore } from "@/stores/ui";
import type { DoctorCheck } from "@/lib/types";
import {
  Card,
  DelayPill,
  EmptyState,
  ErrorState,
  IconButton,
  PageHeader,
  RateNumber,
  Skeleton,
  Sparkline,
  Stat,
  StatStrip,
  StatusChip,
  StatusDot,
} from "@/components/primitives";
import {
  AreaChart,
  ChartLegend,
  type AreaChartPoint,
  type AreaChartSeries,
} from "@/components/charts";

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

/** 把 "537 GB" 拆成数值与单位，让统计条里的单位小一号弱化。 */
function bytesParts(bytes: number): { value: string; unit: string } {
  const text = formatBytes(bytes);
  const cut = text.lastIndexOf(" ");
  if (cut < 0) return { value: text, unit: "" };
  return { value: text.slice(0, cut), unit: text.slice(cut + 1) };
}

/** 24 小时流量卡：图表高度由卡片实际高度决定，所以 useMeasure 必须和图表同生共死。 */
function FlowChart({ points, subtitle, emptyHint }: { points: AreaChartPoint[]; subtitle: string; emptyHint: string }) {
  const [chartRef, chartSize] = useMeasure<HTMLDivElement>();
  const chartHeight = Math.max(Math.round(chartSize.height), 200);

  return (
    <Card
      title="24 小时流量"
      subtitle={subtitle}
      action={<ChartLegend series={SERIES} />}
      className="fill"
      bodyClassName="ov-chart-body"
    >
      <div className="ov-chart" ref={chartRef}>
        <AreaChart
          points={points}
          series={SERIES}
          height={chartHeight}
          formatValue={formatRate}
          formatAxis={byteAxisLabel}
          formatTime={(at) => formatTimeShort(new Date(at).toISOString())}
          emptyHint={emptyHint}
          label="24 小时流量趋势：下行与上行"
        />
      </div>
    </Card>
  );
}

export function OverviewPage() {
  const snapshot = useDataStore((state) => state.snapshot);
  const snapshotStatus = useDataStore((state) => state.snapshotStatus);
  const nodes = useDataStore((state) => state.nodes);
  const delays = useDataStore((state) => state.delays);
  const testing = useDataStore((state) => state.testing);
  const rates = useDataStore((state) => state.rates);
  const rateHistory = useDataStore((state) => state.rateHistory);
  const traffic = useDataStore((state) => state.traffic);
  const trafficStatus = useDataStore((state) => state.trafficStatus);
  const doctor = useDataStore((state) => state.doctor);
  const doctorStatus = useDataStore((state) => state.doctorStatus);
  const busy = useDataStore((state) => state.busy);

  const runPriv = useDataStore((state) => state.runPriv);
  const testNodes = useDataStore((state) => state.testNodes);
  const loadTraffic = useDataStore((state) => state.loadTraffic);
  const loadDoctor = useDataStore((state) => state.loadDoctor);
  const navigate = useUiStore((state) => state.navigate);

  const running = snapshot?.running ?? false;
  const helper = snapshot?.helper ?? null;
  const activeName = nodes?.active ?? snapshot?.active ?? null;
  const activeNode = nodes?.nodes.find((node) => node.name === activeName) ?? null;
  const activeType = activeNode?.type ?? snapshot?.active_type ?? null;
  const activeDelay = activeName ? (delays[activeName] ?? null) : null;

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
    if (samples.length === 0) {
      return {
        downTotal: 0,
        upTotal: 0,
        peakDown: 0,
        peakUp: 0,
        avgDown: 0,
        avgUp: 0,
        conns: null as number | null,
        peakConns: 0,
      };
    }
    const last = samples[samples.length - 1];
    // 内核重启会让累计计数器归零，逐段累加比 last - first 可靠（见 sumCounterDeltas）
    const totals = sumCounterDeltas(samples);
    return {
      downTotal: totals.down,
      upTotal: totals.up,
      peakDown: Math.max(...samples.map((sample) => sample.down_rate)),
      peakUp: Math.max(...samples.map((sample) => sample.up_rate)),
      avgDown: samples.reduce((sum, sample) => sum + sample.down_rate, 0) / samples.length,
      avgUp: samples.reduce((sum, sample) => sum + sample.up_rate, 0) / samples.length,
      conns: last.conns,
      peakConns: Math.max(...samples.map((sample) => sample.conns)),
    };
  }, [samples]);

  const avgDelay = useMemo(() => {
    const values = Object.values(delays).filter((value): value is number => value != null);
    if (values.length === 0) return null;
    return Math.round(values.reduce((sum, value) => sum + value, 0) / values.length);
  }, [delays]);

  const sparkData = useMemo(() => rateHistory.map((point) => point.down), [rateHistory]);

  const sysproxyOn = snapshot
    ? Object.entries(snapshot.sysproxy)
        .filter(([, value]) => value.enabled)
        .map(([name, value]) => ({ name, server: value.server, port: value.port }))
    : [];

  // 内核停止时 TUN / DNS 都不再由内核接管，别让 chips 与顶栏「TUN 未就绪」自相矛盾
  const tunValue = !running
    ? "未运行"
    : (snapshot?.tun_iface ?? (snapshot?.tun_enabled ? "已启用" : "未启用"));
  const tunTone = !running ? "off" : snapshot?.tun_ready ? "ok" : snapshot?.tun_enabled ? "warn" : "off";
  const sysproxyValue =
    sysproxyOn.length === 0
      ? "未开启"
      : sysproxyOn.length === 1
        ? sysproxyOn[0].name
        : `${sysproxyOn[0].name} 等 ${sysproxyOn.length} 个`;
  const dnsValue = !running
    ? "未接管"
    : snapshot?.dns.length
      ? `加密 · ${snapshot.dns.length} 个上游`
      : "系统默认";
  const dnsTone = !running
    ? "off"
    : snapshot?.dns_misconfigured.length
      ? "warn"
      : snapshot?.dns.length
        ? "ok"
        : "off";
  const helperValue = helper ? (helper.running ? "就绪" : helper.installed ? "已安装未运行" : "未安装") : "未安装";
  const helperTone = helper?.running ? "ok" : helper?.installed ? "warn" : "off";

  const downBytes = bytesParts(stats.downTotal);
  const upBytes = bytesParts(stats.upTotal);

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

  if (snapshotStatus === "loading" && !snapshot) {
    return (
      <div className="page-body overview-page">
        <PageHeader title="概览" desc="正在读取运行状态…" />
        <Skeleton rows={5} />
      </div>
    );
  }

  if (snapshotStatus === "error" && !snapshot) {
    return (
      <div className="page-body overview-page">
        <PageHeader title="概览" />
        <ErrorState
          message="无法读取运行状态，请确认内核与特权助手是否正常。"
          onRetry={() => void useDataStore.getState().loadSnapshot()}
        />
      </div>
    );
  }

  return (
    <div className="page-body fill overview-page">
      <PageHeader
        title="概览"
        desc={
          !snapshot
            ? "正在读取运行状态…"
            : running
              ? `运行中 · 出口 ${activeName ?? "—"} · ${activeType ?? "未知类型"}`
              : "已停止 · 启动后自动接管 TUN 与系统代理"
        }
        actions={
          <>
            <button type="button" className="btn" onClick={() => void testNodes()} disabled={busy != null || testing}>
              <Gauge aria-hidden="true" />
              测速
            </button>
            <IconButton
              icon={RefreshCw}
              label="刷新流量"
              onClick={() => void loadTraffic(24)}
              disabled={trafficStatus === "loading"}
            />
          </>
        }
      />

      {/* ------------------------------------------------------ 状态卡 */}
      <Card bodyClassName="ov-status">
        <div className="ov-status-row">
          <div className="ov-state">
            <div className="ov-state-line">
              <StatusDot tone={running ? (snapshot?.tun_ready ? "ok" : "warn") : "muted"} />
              <span className="ov-state-title">{running ? "运行中" : "已停止"}</span>
              <span className="ov-state-meta">
                {running ? `已运行 ${formatDuration(snapshot?.uptime_sec ?? null)}` : "内核未运行"}
              </span>
            </div>
            <div className="ov-state-sub">
              {running && snapshot ? (
                <>
                  <span className="truncate">
                    PID {snapshot.pid ?? "—"} · 端口 {snapshot.port ?? "—"}
                  </span>
                  <IconButton
                    icon={Copy}
                    label="复制代理地址"
                    className="ov-copy"
                    onClick={() => void handleCopy()}
                  />
                </>
              ) : (
                <span className="ov-state-hint">启动后自动接管 TUN 与系统代理</span>
              )}
            </div>
          </div>

          <div className="ov-exit">
            <span className="ov-label">当前出口</span>
            <div className="ov-exit-line">
              <b className="ov-exit-name" data-muted={activeName ? "false" : "true"} title={activeName ?? undefined}>
                {activeName ?? "未选择节点"}
              </b>
              <span className="ov-exit-meta">
                {activeType ?? "—"}
                <span aria-hidden="true">·</span>
                <DelayPill delay={activeDelay} pending={testing} title="当前出口延迟" />
              </span>
              <button
                type="button"
                className="btn btn-sm btn-ghost"
                onClick={() => navigate("nodes")}
                title="前往节点页切换出口"
              >
                <ArrowRightLeft aria-hidden="true" />
                切换
              </button>
            </div>
          </div>

          <div className="ov-rates">
            <div className="rate-pair">
              <RateNumber direction="down" value={rates.down} />
              <RateNumber direction="up" value={rates.up} />
            </div>
            <div className="ov-spark">
              <span className="ov-label">近 60 秒下行</span>
              <div className="ov-spark-plot">
                <Sparkline data={sparkData} width={128} height={26} tone="down" />
              </div>
            </div>
          </div>
        </div>

        <div className="ov-status-row ov-status-row2">
          <div className="status-chips">
            <StatusChip
              icon={Wrench}
              label="TUN"
              value={tunValue}
              tone={tunTone}
              title={snapshot?.tun_iface ? `TUN 接口 ${snapshot.tun_iface}` : "TUN 未就绪"}
            />
            <StatusChip
              icon={Globe}
              label="系统代理"
              value={sysproxyValue}
              tone={sysproxyOn.length ? "ok" : "off"}
              title={
                sysproxyOn.length
                  ? sysproxyOn.map((item) => `${item.name} · ${item.server}:${item.port}`).join("\n")
                  : "系统代理未开启"
              }
            />
            <StatusChip
              icon={Info}
              label="DNS"
              value={dnsValue}
              tone={dnsTone}
              title={
                snapshot
                  ? [
                      snapshot.dns.length ? `DoH：${snapshot.dns.join("\n")}` : "系统默认 DNS",
                      snapshot.dns_misconfigured.length
                        ? `异常：${snapshot.dns_misconfigured.join(", ")}`
                        : "",
                    ]
                      .filter(Boolean)
                      .join("\n")
                  : undefined
              }
            />
            <StatusChip
              icon={ShieldCheck}
              label="特权助手"
              value={helperValue}
              tone={helperTone}
              title={helper?.version ? `特权助手 v${helper.version}` : (helper?.error ?? "特权助手状态未知")}
            />
          </div>
          <div className="ov-status-actions">
            {running && (
              <button
                type="button"
                className="btn"
                onClick={() => void runPriv("restartTun")}
                disabled={busy != null}
              >
                <RotateCw aria-hidden="true" />
                重启
              </button>
            )}
            <button
              type="button"
              className={cx("btn", running ? "btn-danger" : "btn-primary")}
              onClick={handlePower}
              disabled={busy != null}
            >
              <Power aria-hidden="true" />
              {running ? "停止" : "启动"}
            </button>
          </div>
        </div>
      </Card>

      {/* ------------------------------------------------------ 指标条 */}
      <StatStrip>
        <Stat
          label="24 小时下行"
          value={downBytes.value}
          unit={downBytes.unit}
          foot={`峰值 ${formatRate(stats.peakDown)}`}
        />
        <Stat
          label="24 小时上行"
          value={upBytes.value}
          unit={upBytes.unit}
          foot={`峰值 ${formatRate(stats.peakUp)}`}
        />
        <Stat
          label="平均延迟"
          value={avgDelay == null ? "—" : String(avgDelay)}
          unit={avgDelay == null ? undefined : "ms"}
          foot={
            <span>
              当前 <DelayPill delay={activeDelay} pending={testing} />
            </span>
          }
        />
        <Stat
          label="连接数"
          value={stats.conns == null ? "—" : formatCount(stats.conns)}
          unit={stats.conns == null ? undefined : "个"}
          foot={stats.conns == null ? "暂无采样" : `峰值 ${formatCount(stats.peakConns)} 个`}
        />
        <Stat
          label="运行时长"
          value={running ? formatDuration(snapshot?.uptime_sec ?? null) : "—"}
          foot={
            running && snapshot
              ? `更新于 ${formatTimeShort(new Date(snapshot.updated_at * 1000).toISOString())}`
              : "内核未运行"
          }
        />
      </StatStrip>

      {/* ------------------------------------------------ 24h 流量 + 体检 */}
      <div className="grid-2-1 fill">
        <FlowChart
          points={points}
          subtitle={`均值 ↓${formatRate(stats.avgDown)} ↑${formatRate(stats.avgUp)} · ${samples.length} 采样点`}
          emptyHint={trafficStatus === "loading" ? "正在读取流量历史…" : "暂无流量采样"}
        />

        <Card
          className="ov-doctor-card fill"
          bodyClassName="ov-doctor-body"
          title="体检"
          subtitle={
            doctor
              ? doctor.ok
                ? "未发现异常"
                : `${doctor.problems.length} 项待处理`
              : doctorStatus === "loading"
                ? "正在体检…"
                : "暂无体检数据"
          }
        >
          {doctorStatus === "loading" && !doctor ? (
            <div className="ov-doctor-list">
              <Skeleton rows={5} />
            </div>
          ) : doctor ? (
            doctor.checks.length === 0 ? (
              <div className="ov-doctor-list">
                <EmptyState icon={Info} title="暂无体检项" description="可点击右下角重新体检。" />
              </div>
            ) : (
              <div className="ov-doctor-list">
                {doctor.checks.map((check, index) => {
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
              </div>
            )
          ) : (
            <div className="ov-doctor-list">
              <ErrorState message="体检数据不可用" onRetry={() => void loadDoctor()} />
            </div>
          )}
          <div className="ov-doctor-foot">
            <span className="ov-doctor-hint">
              {doctor
                ? doctor.fixable.length
                  ? `${doctor.fixable.length} 项可自动修复`
                  : `共 ${doctor.checks.length} 项检查`
                : "—"}
            </span>
            <button
              type="button"
              className="btn btn-sm btn-primary"
              onClick={() => void runPriv("doctorFix")}
              disabled={busy != null || doctorStatus === "loading"}
            >
              <Wrench aria-hidden="true" />
              体检并修复
            </button>
          </div>
        </Card>
      </div>
    </div>
  );
}
