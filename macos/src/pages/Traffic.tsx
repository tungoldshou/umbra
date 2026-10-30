// 流量：1h / 6h / 24h 面积图 + 峰值 / 均值 / 总量。
import { useEffect, useMemo } from "react";
import { ArrowDownToLine, ArrowUpFromLine, Activity, Gauge } from "lucide-react";
import { AreaChart, ChartLegend, type AreaChartPoint, type AreaChartSeries } from "@/components/charts";
import { Card, EmptyState, ErrorState, Metric, PageHeader, Segmented, Skeleton, Kv } from "@/components/primitives";
import { formatBytes, formatCount, formatRate, formatTimeShort } from "@/lib/format";
import { useDataStore } from "@/stores/data";
import { useUiStore, type TrafficRange } from "@/stores/ui";

const RANGE_OPTIONS: Array<{ value: TrafficRange; label: string }> = [
  { value: 1, label: "1 小时" },
  { value: 6, label: "6 小时" },
  { value: 24, label: "24 小时" },
];

const SERIES: AreaChartSeries[] = [
  { key: "down", label: "下行", tone: "down" },
  { key: "up", label: "上行", tone: "up" },
];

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
    const first = samples[0];
    const last = samples[samples.length - 1];
    return {
      peakDown,
      peakUp,
      avgDown: sumDown / samples.length,
      avgUp: sumUp / samples.length,
      totalDown: Math.max(0, last.down - first.down),
      totalUp: Math.max(0, last.up - first.up),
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

  const legendValues = {
    down: formatRate(stats.avgDown),
    up: formatRate(stats.avgUp),
  };

  if (status === "error" && !traffic) {
    return (
      <div className="page-body">
        <PageHeader eyebrow="TRAFFIC" title="流量" />
        <ErrorState message="历史流量读取失败，请确认内核统计接口可用。" onRetry={() => void loadTraffic(range)} />
      </div>
    );
  }

  return (
    <div className="page-body">
      <PageHeader
        eyebrow="TRAFFIC"
        title="流量"
        desc="按 5 分钟采样聚合的上下行速率与累计用量。切换区间会重新拉取历史。"
        actions={<Segmented value={range} options={RANGE_OPTIONS} onChange={setRange} ariaLabel="时间区间" />}
      />

      <div className="metric-grid">
        <Metric
          icon={ArrowDownToLine}
          label="峰值下行"
          value={formatRate(stats.peakDown)}
          foot={<span>区间内最高瞬时速率</span>}
        />
        <Metric
          icon={Gauge}
          label="平均下行"
          value={formatRate(stats.avgDown)}
          foot={<span>{formatCount(stats.samples)} 个采样点</span>}
        />
        <Metric
          icon={Activity}
          label="区间下行"
          value={formatBytes(stats.totalDown)}
          foot={<span>{range} 小时内累计</span>}
        />
        <Metric
          icon={ArrowUpFromLine}
          label="区间上行"
          value={formatBytes(stats.totalUp)}
          foot={<span>峰值 {formatRate(stats.peakUp)}</span>}
        />
      </div>

      <div className="grid-2-1">
        <Card
          title="速率曲线"
          subtitle={`近 ${range} 小时 · 每 5 分钟采样`}
          action={<ChartLegend series={SERIES} values={legendValues} />}
        >
          {status === "loading" && !traffic ? (
            <Skeleton rows={5} />
          ) : points.length < 2 ? (
            <EmptyState icon={Activity} title="还没有流量数据" description="保持内核运行一段时间后再回来查看曲线。" />
          ) : (
            <AreaChart
              points={points}
              series={SERIES}
              height={260}
              formatValue={formatRate}
              formatAxis={formatBytes}
              formatTime={(at) => formatTimeShort(new Date(at).toISOString())}
              emptyHint="暂无采样"
              label="实时流量趋势：下行与上行"
            />
          )}
        </Card>

        <Card title="区间摘要" subtitle="本次区间统计">
          <Kv k="采样点" v={formatCount(stats.samples)} />
          <Kv k="采样间隔" v="5 分钟" />
          <Kv k="峰值下行" v={formatRate(stats.peakDown)} />
          <Kv k="峰值上行" v={formatRate(stats.peakUp)} />
          <Kv k="峰值连接数" v={formatCount(stats.peakConns)} />
          <Kv k="区间下行" v={formatBytes(stats.totalDown)} />
          <Kv k="区间上行" v={formatBytes(stats.totalUp)} />
        </Card>
      </div>
    </div>
  );
}
