// 连接：汇总 + 明细表格 + 过滤。本页是唯一做 2 秒轮询的地方，卸载即停。
import { useMemo, useState } from "react";
import { Cable, RefreshCw, Search, ArrowDownToLine, ArrowUpFromLine, Timer, Wifi } from "lucide-react";
import { useBackendEvent, useNow, usePolling } from "@/lib/hooks";
import { cx, formatBytes, formatCount, formatDuration, formatRelative } from "@/lib/format";
import { useDataStore } from "@/stores/data";
import { useUiStore, type ConnNetwork, type ConnRoute } from "@/stores/ui";
import type { Connection } from "@/lib/types";
import {
  Card,
  EmptyState,
  ErrorState,
  Metric,
  PageHeader,
  Segmented,
  Skeleton,
  Switch,
  Toolbar,
  ToolbarSpacer,
} from "@/components/primitives";

const NETWORK_OPTIONS: Array<{ value: ConnNetwork; label: string }> = [
  { value: "all", label: "全部" },
  { value: "tcp", label: "TCP" },
  { value: "udp", label: "UDP" },
];

const ROUTE_OPTIONS: Array<{ value: ConnRoute; label: string }> = [
  { value: "all", label: "全部" },
  { value: "proxy", label: "代理" },
  { value: "direct", label: "直连" },
];

function isDirect(connection: Connection): boolean {
  return connection.chains.some((chain) => chain.toLowerCase() === "direct");
}

export function ConnectionsPage() {
  const payload = useDataStore((state) => state.connections);
  const status = useDataStore((state) => state.connStatus);
  const updatedAt = useDataStore((state) => state.connUpdatedAt);
  const loadConnections = useDataStore((state) => state.loadConnections);
  const applyConnections = useDataStore((state) => state.applyConnections);

  const query = useUiStore((state) => state.connQuery);
  const network = useUiStore((state) => state.connNetwork);
  const route = useUiStore((state) => state.connRoute);
  const setQuery = useUiStore((state) => state.setConnQuery);
  const setNetwork = useUiStore((state) => state.setConnNetwork);
  const setRoute = useUiStore((state) => state.setConnRoute);

  const [autoRefresh, setAutoRefresh] = useState(true);
  const now = useNow(1000);

  usePolling(loadConnections, 2000, autoRefresh);
  useBackendEvent("connections", applyConnections);

  const rows = useMemo(() => {
    const all = payload?.connections ?? [];
    const keyword = query.trim().toLowerCase();
    return all.filter((connection) => {
      if (network !== "all" && connection.network.toLowerCase() !== network) return false;
      if (route !== "all" && (route === "direct") !== isDirect(connection)) return false;
      if (!keyword) return true;
      return [
        connection.host,
        connection.destination_ip,
        connection.rule,
        connection.chains.join(" "),
        connection.process_path ?? "",
      ]
        .join(" ")
        .toLowerCase()
        .includes(keyword);
    });
  }, [payload, query, network, route]);

  const summary = useMemo(() => {
    const all = payload?.connections ?? [];
    return {
      count: all.length,
      proxied: all.filter((connection) => !isDirect(connection)).length,
      direct: all.filter((connection) => isDirect(connection)).length,
    };
  }, [payload]);

  if (status === "error" && !payload) {
    return (
      <div className="page-body">
        <PageHeader eyebrow="CONNECTIONS" title="连接" />
        <ErrorState message="连接列表读取失败，请确认内核 API 端口是否可访问。" onRetry={() => void loadConnections()} />
      </div>
    );
  }

  return (
    <div className="page-body">
      <PageHeader
        eyebrow="CONNECTIONS"
        title="连接"
        desc="当前活跃连接与累计流量。本页每 2 秒轮询一次，离开页面自动停止。"
        actions={
          <button type="button" className="btn" onClick={() => void loadConnections()} disabled={status === "loading"}>
            <RefreshCw aria-hidden="true" />
            立即刷新
          </button>
        }
      />

      <div className="metric-grid">
        <Metric
          icon={Cable}
          label="活动连接"
          value={formatCount(summary.count)}
          foot={<span>代理 {summary.proxied} · 直连 {summary.direct}</span>}
        />
        <Metric
          icon={ArrowDownToLine}
          label="累计下行"
          value={formatBytes(payload?.download_total ?? 0)}
          foot={<span>本次运行累计</span>}
        />
        <Metric
          icon={ArrowUpFromLine}
          label="累计上行"
          value={formatBytes(payload?.upload_total ?? 0)}
          foot={<span>本次运行累计</span>}
        />
        <Metric
          icon={Timer}
          label="最近刷新"
          value={updatedAt ? formatRelative(new Date(updatedAt).toISOString(), now) : "—"}
          foot={<span>{autoRefresh ? "每 2 秒自动刷新" : "已暂停自动刷新"}</span>}
        />
      </div>

      <Card
        title="连接明细"
        subtitle={`${rows.length} / ${summary.count} 条`}
        action={
          <Toolbar>
            <div className="input-group search-input">
              <Search aria-hidden="true" />
              <input
                className="input"
                type="search"
                aria-label="搜索连接"
                placeholder="搜索主机、规则、进程"
                value={query}
                onChange={(event) => setQuery(event.target.value)}
              />
            </div>
            <Segmented value={network} options={NETWORK_OPTIONS} onChange={setNetwork} size="sm" ariaLabel="网络类型" />
            <Segmented value={route} options={ROUTE_OPTIONS} onChange={setRoute} size="sm" ariaLabel="路由去向" />
            <ToolbarSpacer />
            <label className="inline-switch">
              <Switch checked={autoRefresh} onChange={setAutoRefresh} label="自动刷新" />
              <span>自动刷新</span>
            </label>
          </Toolbar>
        }
      >
        {status === "loading" && !payload ? (
          <Skeleton rows={6} />
        ) : rows.length === 0 ? (
          <EmptyState
            icon={Wifi}
            title={summary.count === 0 ? "当前没有活动连接" : "没有符合条件的连接"}
            description={
              summary.count === 0
                ? "发起任意网络请求后，这里会实时出现连接记录。"
                : "试试切换网络类型或清空搜索关键词。"
            }
            action={
              summary.count > 0 ? (
                <button
                  type="button"
                  className="btn btn-sm"
                  onClick={() => {
                    setQuery("");
                    setNetwork("all");
                    setRoute("all");
                  }}
                >
                  清空过滤
                </button>
              ) : undefined
            }
          />
        ) : (
          <div className="table-wrap scroll" tabIndex={0} role="region" aria-label="连接列表">
            <table className="table">
              <caption className="sr-only">连接列表：主机、命中规则、链路、网络、上下行速率与持续时长</caption>
              {/* 列多且内容长：固定列宽 + nowrap，避免「持续」表头、链路徽章、时长被挤到折行/裁切 */}
              <colgroup>
                {/* 域名列给个下限：960 单列时它曾被压到 26px（约 2 字符），表格靠 .table-wrap 横向滚动兜底 */}
                <col style={{ width: 180 }} />
                <col style={{ width: 200 }} />
                <col style={{ width: 96 }} />
                <col style={{ width: 56 }} />
                <col style={{ width: 84 }} />
                <col style={{ width: 84 }} />
                <col style={{ width: 88 }} />
              </colgroup>
              <thead>
                <tr>
                  <th scope="col">主机</th>
                  <th scope="col">规则</th>
                  <th scope="col">链路</th>
                  <th scope="col">网络</th>
                  <th scope="col" className="right">上行</th>
                  <th scope="col" className="right">下行</th>
                  <th scope="col" className="right">持续</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((connection) => {
                  const direct = isDirect(connection);
                  const startedAt = new Date(connection.start).getTime();
                  const seconds = Number.isNaN(startedAt) ? null : Math.max(0, (now - startedAt) / 1000);
                  return (
                    <tr key={connection.id}>
                      <td>
                        <div className="cell-main">
                          <span className="cell-title">{connection.host}</span>
                          <span className="cell-sub mono">
                            {connection.destination_ip}:{connection.destination_port}
                            {connection.process_path ? ` · ${connection.process_path.split("/").pop()}` : ""}
                          </span>
                        </div>
                      </td>
                      <td>
                        <span className="chip cell-rule" title={connection.rule || "default"}>
                          {connection.rule || "default"}
                        </span>
                      </td>
                      <td>
                        {/* 链路只显示第一个 outbound（vps-hy2 / direct）；完整链路进 title，
                            列宽固定 96px，多了会挤到「网络」列上。 */}
                        <span
                          className={cx("chain", direct && "chain-direct")}
                          title={connection.chains.join(" → ") || "direct"}
                        >
                          {connection.chains[0] ?? "direct"}
                        </span>
                      </td>
                      <td>
                        <span className={cx("net-tag", direct && "net-tag-direct")}>
                          {connection.network.toUpperCase()}
                        </span>
                      </td>
                      <td className="right mono">{formatBytes(connection.upload)}</td>
                      <td className="right mono">{formatBytes(connection.download)}</td>
                      <td className="right mono">{formatDuration(seconds)}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </Card>
    </div>
  );
}
