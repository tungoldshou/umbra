// 流量：区间切换 + 峰值摘要 + 全宽速率曲线。
// 区间元信息（采样点 / 间隔 / 峰值连接数 / 均值）收在曲线卡底部一行，不再单开摘要卡。
import { useEffect, useMemo, useState } from "react";
import { Activity } from "lucide-react";
import { AreaChart, ChartLegend, type AreaChartPoint, type AreaChartSeries } from "@/components/charts";
import {
  Card,
  EmptyState,
  ErrorState,
  PageHeader,
  Segmented,
  Skeleton,
  Stat,
  StatStrip,
} from "@/components/primitives";
import { byteAxisLabel, formatBytes, formatCount, formatRate, formatRateParts, formatTimeShort, sumCounterDeltas } from "@/lib/format";
import { useMeasure } from "@/lib/hooks";
import { useDataStore } from "@/stores/data";
import { useUiStore, type TrafficRange } from "@/stores/ui";
import "@/styles/pages/traffic.css";

const RANGE_OPTIONS: Array<{ value: TrafficRange; label: string }> = [
  { value: 1, label: "1 小时" },
  { value: 6, label: "6 小时" },
  { value: 24, label: "24 小时" },
];

/** 页面固定开销：顶栏 + 页头 + 摘要条 + 卡片头 + 底部摘要行 + 上下页边距。仅用于首帧兜底。 */
const CHART_CHROME = 324;

/**
 * 首帧兜底用的视口高度。无头截图（--screenshot）是先把 JS 跑完、再把视口拉到窗口尺寸，
 * 这时 innerHeight 会比重排后的真实高度小一截，outerHeight 才是最终高度；真机上两者只差标题栏。
 */
function fallbackViewportHeight(): number {
  const inner = window.innerHeight;
  const outer = window.outerHeight || inner;
  return outer - inner > 60 ? outer : inner;
}

const SERIES: AreaChartSeries[] = [
  { key: "down", label: "下行", tone: "down" },
  { key: "up", label: "上行", tone: "up" },
];

/** 累计用量拆成「数值 + 单位」：KPI 里单位要小一号弱化。 */
function bytesParts(bytes: number): { value: string; unit: string } {
  const space = formatBytes(bytes).lastIndexOf(" ");
  if (space < 0) return { value: formatBytes(bytes), unit: "B" };
  return { value: formatBytes(bytes).slice(0, space), unit: formatBytes(bytes).slice(space + 1) };
}

export function TrafficPage() {
  const traffic = useDataStore((state) => state.traffic);
  const status = useDataStore((state) => state.trafficStatus);
  const loadTraffic = useDataStore((state) => state.loadTraffic);
  const range = useUiStore((state) => state.trafficRange);
  const setRange = useUiStore((state) => state.setTrafficRange);

  useEffect(() => {
    void loadTraffic(range);
  }, [range, loadTraffic]);

  // 采样按时间排序后再统计：后端返回的是时间窗内的序列，但休眠唤醒后仍可能乱序。
  const samples = useMemo(
    () => [...(traffic ?? [])].sort((a, b) => new Date(a.at).getTime() - new Date(b.at).getTime()),
    [traffic],
  );

  const stats = useMemo(() => {
    if (samples.length === 0) {
      return { peakDown: 0, peakUp: 0, avgDown: 0, avgUp: 0, totalDown: 0, totalUp: 0, peakConns: 0, samples: 0 };
    }
    let peakDown = 0;
    let peakUp = 0;
    let sumDown = 0;
    let sumUp = 0;
    let peakConns = 0;
    for (const sample of samples) {
      peakDown = Math.max(peakDown, sample.down_rate);
      peakUp = Math.max(peakUp, sample.up_rate);
      peakConns = Math.max(peakConns, sample.conns);
      sumDown += sample.down_rate;
      sumUp += sample.up_rate;
    }
    // 内核重启会让累计计数器归零，逐段累加比 last - first 可靠
    const totals = sumCounterDeltas(samples);
    return {
      peakDown,
      peakUp,
      avgDown: sumDown / samples.length,
      avgUp: sumUp / samples.length,
      totalDown: totals.down,
      totalUp: totals.up,
      peakConns,
      samples: samples.length,
    };
  }, [samples]);

  const points = useMemo<AreaChartPoint[]>(
    () =>
      samples.map((sample) => ({
        at: new Date(sample.at).getTime(),
        values: { down: sample.down_rate, up: sample.up_rate },
      })),
    [samples],
  );

  // 曲线高度 = 卡片正文的剩余高度：ResizeObserver 在真实渲染里给准确值；
  // 首帧（布局还没稳定、没有真实像素）用窗口高度估一个下限，避免曲线先画小、下方留空。
  const [chartRef, chartSize] = useMeasure<HTMLDivElement>();
  const [, remeasure] = useState(0);
  useEffect(() => {
    const id = window.setTimeout(() => remeasure((n) => n + 1), 60);
    return () => window.clearTimeout(id);
  }, [points.length]);
  const measured = Math.round(chartRef.current?.clientHeight ?? chartSize.height);
  const chartHeight = Math.max(measured, fallbackViewportHeight() - CHART_CHROME, 180);

  const hasSamples = stats.samples > 0;
  const peakDown = formatRateParts(stats.peakDown);
  const peakUp = formatRateParts(stats.peakUp);
  const totalDown = bytesParts(stats.totalDown);
  const totalUp = bytesParts(stats.totalUp);
  const summed = stats.totalDown + stats.totalUp;
  const downShare = summed > 0 ? Math.round((stats.totalDown / summed) * 100) : 0;
  const upShare = summed > 0 ? 100 - downShare : 0;
  const legendValues = { down: formatRate(stats.avgDown), up: formatRate(stats.avgUp) };
  const lastAt = samples.length > 0 ? samples[samples.length - 1].at : null;

  if (status === "error" && !traffic) {
    return (
      <div className="page-body">
        <PageHeader title="流量" desc="按 5 分钟采样聚合的上下行速率与累计用量" />
        <ErrorState message="历史流量读取失败，请确认内核统计接口可用。" onRetry={() => void loadTraffic(range)} />
      </div>
    );
  }

  return (
    <div className="page-body fill">
      <PageHeader
        title="流量"
        desc={`最近 ${range} 小时 · ${formatCount(stats.samples)} 个采样点 · 5 分钟粒度`}
        actions={<Segmented value={range} options={RANGE_OPTIONS} onChange={setRange} ariaLabel="时间区间" />}
      />

      <StatStrip>
        <Stat
          label="峰值下行"
          value={hasSamples ? peakDown.value : "—"}
          unit={hasSamples ? `${peakDown.unit}/s` : undefined}
          foot={hasSamples ? <span>均值 ↓ {formatRate(stats.avgDown)}</span> : <span>区间内最高瞬时速率</span>}
        />
        <Stat
          label="峰值上行"
          value={hasSamples ? peakUp.value : "—"}
          unit={hasSamples ? `${peakUp.unit}/s` : undefined}
          foot={hasSamples ? <span>均值 ↑ {formatRate(stats.avgUp)}</span> : <span>区间内最高瞬时速率</span>}
        />
        <Stat
          label="区间下行"
          value={hasSamples ? totalDown.value : "—"}
          unit={hasSamples ? totalDown.unit : undefined}
          foot={<span>{hasSamples ? `占总量 ${downShare}%` : "累计用量"}</span>}
        />
        <Stat
          label="区间上行"
          value={hasSamples ? totalUp.value : "—"}
          unit={hasSamples ? totalUp.unit : undefined}
          foot={<span>{hasSamples ? `占总量 ${upShare}%` : "累计用量"}</span>}
        />
      </StatStrip>

      <Card
        title="速率曲线"
        subtitle={`近 ${range} 小时 · 每 5 分钟采样`}
        action={<ChartLegend series={SERIES} values={legendValues} />}
        className="fill"
        bodyClassName="traffic-chart-body"
      >
        <div className="traffic-chart" ref={chartRef}>
          {status === "loading" && !traffic ? (
            <Skeleton rows={5} />
          ) : points.length < 2 ? (
            <EmptyState icon={Activity} title="还没有流量数据" description="保持内核运行一段时间后再回来查看曲线。" />
          ) : (
            <AreaChart
              points={points}
              series={SERIES}
              height={chartHeight}
              formatValue={formatRate}
              formatAxis={byteAxisLabel}
              formatTime={(at) => formatTimeShort(new Date(at).toISOString())}
              emptyHint="暂无采样"
              label="实时流量趋势：下行与上行"
            />
          )}
        </div>

        <div className="traffic-foot">
          <span className="traffic-fact">
            采样点 <b>{formatCount(stats.samples)}</b>
          </span>
          <span className="traffic-fact">
            采样间隔 <b>5 分钟</b>
          </span>
          <span className="traffic-fact">
            峰值连接数 <b>{formatCount(stats.peakConns)}</b>
          </span>
          <span className="traffic-fact">
            均值{" "}
            <b className="mono">
              ↓ {formatRate(stats.avgDown)} · ↑ {formatRate(stats.avgUp)}
            </b>
          </span>
          <span className="traffic-fact traffic-fact-time">
            更新于 <b className="mono">{formatTimeShort(lastAt)}</b>
          </span>
        </div>
      </Card>
    </div>
  );
}
