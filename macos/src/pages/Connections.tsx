// 连接页（v0.4）：页头 + 单卡（工具栏 + 紧凑表格）。
// 列：主机（host + ip:port · 进程）/ 规则 / 链路 / 网络 / 上行 / 下行 / 持续；
// 保留 2 秒轮询、connections 事件、暂停刷新开关与筛选，去掉彩色标签与指标卡。
import { useEffect, useMemo, useState } from "react";
import { RefreshCw, Search, Waypoints, X } from "lucide-react";
import { backend } from "@/lib/backend";
import { toastError, toastOk } from "@/lib/errors";
import {
  Card,
  EmptyState,
  ErrorState,
  IconButton,
  PageHeader,
  Segmented,
  Skeleton,
  Switch,
  Toolbar,
  ToolbarSpacer,
} from "@/components/primitives";
import { useBackendEvent, useNow, usePolling } from "@/lib/hooks";
import { cx, formatBytes, formatClock, formatDuration } from "@/lib/format";
import type { ConnNetwork, ConnRoute } from "@/stores/ui";
import { useUiStore } from "@/stores/ui";
import { useDataStore } from "@/stores/data";
import "@/styles/pages/connections.css";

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

/** 持续时长：表格列只有 72px，长句会撑破行，这里用最短写法，完整值放 title。 */
// 规则列只显示匹配器本身：去向已经在「链路」列体现，完整表达式放在 title 里。
function shortRule(rule: string): string {
  const matcher = rule.split("=>")[0]?.trim() ?? rule;
  const stripped = matcher.replace(/^(rule_set|process|domain_suffix|domain|geoip|ip_cidr)=/, "");
  return stripped || rule;
}

function formatAge(seconds: number): string {
  if (seconds < 60) return `${Math.floor(seconds)} 秒`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)} 分`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)} 小时`;
  return `${Math.floor(seconds / 86400)} 天`;
}

export function ConnectionsPage() {
  const { connections, connStatus, connUpdatedAt, loadConnections, applyConnections } = useDataStore();
  const query = useUiStore((s) => s.connQuery);
  const network = useUiStore((s) => s.connNetwork);
  const route = useUiStore((s) => s.connRoute);
  const setQuery = useUiStore((s) => s.setConnQuery);
  const setNetwork = useUiStore((s) => s.setConnNetwork);
  const setRoute = useUiStore((s) => s.setConnRoute);
  const [autoRefresh, setAutoRefresh] = useState(true);
  const [actingId, setActingId] = useState<string | null>(null);
  const now = useNow(1000);

  async function quickRoute(host: string, kind: "direct" | "proxy" | "ai") {
    const clean = host.trim();
    if (!clean || /^(\d{1,3}\.){3}\d{1,3}$/.test(clean) || clean.includes(":")) {
      toastError({ code: "invalid_host", message: "纯 IP 连接无法按域名加规则", hint: null });
      return;
    }
    setActingId(`${kind}:${clean}`);
    try {
      await backend.setRoute(kind, "add", [clean]);
      const label = kind === "direct" ? "直连" : kind === "ai" ? "AI 组" : "代理";
      toastOk(`已将 ${clean} 加入${label}`, "热生效（新连接立即走新规则）");
    } catch (error) {
      toastError(error, "修改分流失败");
    } finally {
      setActingId(null);
    }
  }

  async function disconnect(id: string) {
    setActingId(`close:${id}`);
    try {
      await backend.closeConnection(id);
      toastOk("已断开连接");
      void loadConnections();
    } catch (error) {
      toastError(error, "断开连接失败");
    } finally {
      setActingId(null);
    }
  }

  // usePolling 第一次要等一个间隔才触发，首屏会停在 Skeleton；进页面先主动拉一次。
  useEffect(() => {
    void loadConnections();
  }, [loadConnections]);

  usePolling(loadConnections, 2000, autoRefresh);
  useBackendEvent("connections", applyConnections);

  const all = useMemo(() => connections?.connections ?? [], [connections]);

  const rows = useMemo(() => {
    const keyword = query.trim().toLowerCase();
    return all.filter((row) => {
      if (network !== "all" && row.network !== network) return false;
      if (route !== "all") {
        const direct = row.chains.includes("direct");
        if (route === "direct" && !direct) return false;
        if (route === "proxy" && direct) return false;
      }
      if (!keyword) return true;
      return [row.host, row.destination_ip, row.rule, row.chains.join(" "), row.process_path ?? ""]
        .join(" ")
        .toLowerCase()
        .includes(keyword);
    });
  }, [all, network, route, query]);

  const desc = connections
    ? `${all.length} 条连接 · ↓ ${formatBytes(connections.download_total)} ↑ ${formatBytes(
        connections.upload_total,
      )} · ${autoRefresh ? "每 2 秒" : "已暂停刷新"}`
    : "正在读取连接列表…";

  const header = (
    <PageHeader
      title="连接"
      desc={desc}
      actions={
        <IconButton
          icon={RefreshCw}
          label="刷新连接列表"
          onClick={() => void loadConnections()}
          disabled={connStatus === "loading"}
        />
      }
    />
  );

  if (connStatus === "error" && !connections) {
    return (
      <div className="page-body conn-page fill">
        {header}
        <Card className="conn-card fill" bodyClassName="conn-body">
          <ErrorState
            message="连接列表读取失败，请确认内核 API 端口是否可访问。"
            onRetry={() => void loadConnections()}
          />
        </Card>
      </div>
    );
  }

  const hasFilter = query.trim() !== "" || network !== "all" || route !== "all";

  return (
    <div className="page-body conn-page fill">
      {header}

      <Card className="conn-card fill" bodyClassName="conn-body">
        <Toolbar className="conn-toolbar">
          <div className="input-group conn-search">
            <Search aria-hidden="true" />
            <input
              className="input"
              type="search"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder="搜索主机、IP、规则、进程"
              aria-label="搜索连接"
              spellCheck={false}
            />
          </div>
          <Segmented
            value={network}
            options={NETWORK_OPTIONS}
            onChange={setNetwork}
            size="sm"
            ariaLabel="按网络类型筛选"
          />
          <Segmented value={route} options={ROUTE_OPTIONS} onChange={setRoute} size="sm" ariaLabel="按去向筛选" />
          <label className="conn-auto">
            <Switch checked={autoRefresh} onChange={setAutoRefresh} label="自动刷新（每 2 秒）" />
            <span>自动刷新</span>
          </label>
          <ToolbarSpacer />
          <span
            className="conn-count"
            title={connUpdatedAt ? `最近刷新 ${formatClock(new Date(connUpdatedAt).toISOString())}` : "还没有刷新过"}
          >
            {rows.length} / {all.length}
          </span>
        </Toolbar>

        {!connections ? (
          <Skeleton rows={6} />
        ) : rows.length === 0 ? (
          <EmptyState
            icon={Waypoints}
            title={hasFilter ? "没有符合条件的连接" : "当前没有活动连接"}
            description={
              hasFilter
                ? "换个关键词或筛选条件试试。"
                : autoRefresh
                  ? "内核还没有上报连接，流量产生后会出现在这里。"
                  : "自动刷新已暂停，打开后继续接收新连接。"
            }
            action={
              hasFilter ? (
                <button
                  type="button"
                  className="btn btn-sm"
                  onClick={() => {
                    setQuery("");
                    setNetwork("all");
                    setRoute("all");
                  }}
                >
                  清空筛选
                </button>
              ) : (
                <button type="button" className="btn btn-sm" onClick={() => void loadConnections()}>
                  <RefreshCw aria-hidden="true" />
                  立即刷新
                </button>
              )
            }
          />
        ) : (
          <div className="table-wrap scroll conn-table-wrap fill" role="region" aria-label="连接列表" tabIndex={0}>
            <table className="table conn-table">
              <caption className="sr-only">
                活动连接列表：主机、匹配规则、出站链路、网络类型、上行、下行与持续时长
              </caption>
              <colgroup>
                <col />
                <col className="conn-col-rule" />
                <col className="conn-col-chain" />
                <col className="conn-col-net" />
                <col className="conn-col-num" />
                <col className="conn-col-num" />
                <col className="conn-col-dur" />
                <col className="conn-col-act" />
              </colgroup>
              <thead>
                <tr>
                  <th scope="col">主机</th>
                  <th scope="col">规则</th>
                  <th scope="col">链路</th>
                  <th scope="col" className="conn-th-center">
                    网络
                  </th>
                  <th scope="col" className="right">
                    上行
                  </th>
                  <th scope="col" className="right">
                    下行
                  </th>
                  <th scope="col" className="right">
                    持续
                  </th>
                  <th scope="col" className="right">
                    操作
                  </th>
                </tr>
              </thead>
              <tbody>
                {rows.map((row) => {
                  const direct = row.chains.includes("direct");
                  const process = row.process_path ? row.process_path.split("/").pop() : null;
                  const startedAt = new Date(row.start).getTime();
                  const seconds = Number.isNaN(startedAt) ? null : Math.max(0, (now - startedAt) / 1000);
                  return (
                    <tr key={row.id} className="conn-row">
                      <td
                        className="conn-cell-host"
                        title={`${row.host} → ${row.destination_ip}:${row.destination_port}${
                          process ? ` · ${process}` : ""
                        }`}
                      >
                        <span className="cell-main">
                          <b>{row.host}</b>
                          <span>
                            {row.destination_ip}:{row.destination_port}
                            {process ? ` · ${process}` : ""}
                          </span>
                        </span>
                      </td>
                      <td className="conn-cell-rule" title={row.rule}>
                        <span className="conn-rule">{row.rule ? shortRule(row.rule) : "—"}</span>
                      </td>
                      <td className="conn-cell-chain" title={row.chains.join(" → ")}>
                        <span className={cx("conn-chain", direct && "conn-chain-direct")}>
                          {row.chains[0] ?? "—"}
                        </span>
                      </td>
                      <td className="conn-cell-net">
                        <span className="conn-net">{row.network.toUpperCase()}</span>
                      </td>
                      <td className="conn-cell-num right mono" title={formatBytes(row.upload)}>
                        {formatBytes(row.upload)}
                      </td>
                      <td className="conn-cell-num right mono" title={formatBytes(row.download)}>
                        {formatBytes(row.download)}
                      </td>
                      <td
                        className="conn-cell-dur right mono"
                        title={seconds == null ? "—" : `已持续 ${formatDuration(seconds)}`}
                      >
                        {seconds == null ? "—" : formatAge(seconds)}
                      </td>
                      <td className="conn-cell-act right">
                        <span className="conn-acts">
                          {row.host && row.host !== row.destination_ip && (
                            <>
                              <button
                                type="button"
                                className="btn btn-sm btn-ghost"
                                disabled={actingId != null}
                                onClick={() => void quickRoute(row.host, direct ? "proxy" : "direct")}
                                title={direct ? `将 ${row.host} 改走代理` : `将 ${row.host} 改走直连`}
                              >
                                {direct ? "代理" : "直连"}
                              </button>
                              <button
                                type="button"
                                className="btn btn-sm btn-ghost"
                                disabled={actingId != null}
                                onClick={() => void quickRoute(row.host, "ai")}
                                title={`将 ${row.host} 加入 AI 专用组`}
                              >
                                AI
                              </button>
                            </>
                          )}
                          <button
                            type="button"
                            className="btn btn-icon btn-ghost"
                            disabled={actingId != null}
                            aria-label="断开连接"
                            title="断开该连接"
                            onClick={() => void disconnect(row.id)}
                          >
                            <X aria-hidden="true" />
                          </button>
                        </span>
                      </td>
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
