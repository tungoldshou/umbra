// 节点：搜索 / 排序 / 测速 / 启停 / 详情展开。
// 说明：节点启停走 Rust 的 set_node_enabled（proxyctl enable/disable，用户级命令，不需要助手）。
import { useMemo, useState } from "react";
import {
  Gauge,
  RefreshCw,
  Search,
  Server,
  CheckCircle2,
  PowerOff,
  RotateCw,
  Play,
} from "lucide-react";
import { formatCount, formatRate, delayTone } from "@/lib/format";
import { useDataStore } from "@/stores/data";
import { useUiStore, type NodeFilter, type NodeSort } from "@/stores/ui";
import {
  Card,
  DelayPill,
  EmptyState,
  ErrorState,
  Metric,
  PageHeader,
  Segmented,
  Skeleton,
  Toolbar,
  ToolbarSpacer,
} from "@/components/primitives";
import { NodeRow } from "@/components/NodeRow";

const FILTER_OPTIONS: Array<{ value: NodeFilter; label: string }> = [
  { value: "all", label: "全部" },
  { value: "enabled", label: "已启用" },
  { value: "disabled", label: "已停用" },
];

const SORT_OPTIONS: Array<{ value: NodeSort; label: string }> = [
  { value: "default", label: "默认" },
  { value: "delay", label: "延迟" },
  { value: "name", label: "名称" },
  { value: "type", label: "协议" },
];

export function NodesPage() {
  const nodes = useDataStore((state) => state.nodes);
  const nodesStatus = useDataStore((state) => state.nodesStatus);
  const delays = useDataStore((state) => state.delays);
  const testing = useDataStore((state) => state.testing);
  const busy = useDataStore((state) => state.busy);

  const loadNodes = useDataStore((state) => state.loadNodes);
  const testNodes = useDataStore((state) => state.testNodes);
  const testOne = useDataStore((state) => state.testOne);
  const switchNode = useDataStore((state) => state.switchNode);
  const toggleNode = useDataStore((state) => state.toggleNode);

  const query = useUiStore((state) => state.nodesQuery);
  const sort = useUiStore((state) => state.nodesSort);
  const filter = useUiStore((state) => state.nodesFilter);
  const setQuery = useUiStore((state) => state.setNodesQuery);
  const setSort = useUiStore((state) => state.setNodesSort);
  const setFilter = useUiStore((state) => state.setNodesFilter);

  const [expanded, setExpanded] = useState<string | null>(null);

  const list = useMemo(() => {
    if (!nodes) return [];
    const keyword = query.trim().toLowerCase();
    const filtered = nodes.nodes.filter((node) => {
      if (filter === "enabled" && node.disabled) return false;
      if (filter === "disabled" && !node.disabled) return false;
      if (!keyword) return true;
      return [node.name, node.type, node.server, node.remark].some((field) => field.toLowerCase().includes(keyword));
    });
    const sorted = [...filtered];
    sorted.sort((a, b) => {
      switch (sort) {
        case "delay": {
          const av = delays[a.name];
          const bv = delays[b.name];
          if (av == null && bv == null) return a.name.localeCompare(b.name);
          if (av == null) return 1;
          if (bv == null) return -1;
          return av - bv;
        }
        case "name":
          return a.name.localeCompare(b.name);
        case "type":
          return a.type.localeCompare(b.type) || a.name.localeCompare(b.name);
        default:
          return 0;
      }
    });
    return sorted;
  }, [nodes, query, sort, filter, delays]);

  const stats = useMemo(() => {
    const all = nodes?.nodes ?? [];
    const enabled = all.filter((node) => !node.disabled).length;
    const values = all.map((node) => delays[node.name]).filter((value): value is number => value != null);
    const avg = values.length ? Math.round(values.reduce((sum, value) => sum + value, 0) / values.length) : null;
    return { total: all.length, enabled, avg };
  }, [nodes, delays]);

  const activeNode = nodes?.nodes.find((node) => node.name === nodes.active) ?? null;

  if (nodesStatus === "error" && !nodes) {
    return (
      <div className="page-body">
        <PageHeader eyebrow="NODES" title="节点" />
        <ErrorState message="节点列表读取失败，请确认内核配置文件是否存在。" onRetry={() => void loadNodes(false)} />
      </div>
    );
  }

  return (
    <div className="page-body">
      <PageHeader
        eyebrow="NODES"
        title="节点"
        desc="切换出口、查看延迟色阶与带宽上限。测速会向所有已启用节点发起探测。"
        actions={
          <>
            <button type="button" className="btn" onClick={() => void loadNodes(true)} disabled={nodesStatus === "loading"}>
              <RefreshCw aria-hidden="true" />
              刷新
            </button>
            <button type="button" className="btn btn-primary" onClick={() => void testNodes()} disabled={testing || busy != null}>
              <Gauge aria-hidden="true" />
              {testing ? "测速中…" : "全部测速"}
            </button>
          </>
        }
      />

      <div className="metric-grid">
        <Metric icon={Server} label="节点总数" value={formatCount(stats.total)} foot={<span>含已停用节点</span>} />
        <Metric icon={CheckCircle2} label="已启用" value={formatCount(stats.enabled)} foot={<span>可参与自动选择</span>} />
        <Metric
          icon={Play}
          label="当前出口"
          value={activeNode ? activeNode.name : "—"}
          foot={<span>{activeNode ? `${activeNode.type} · ${activeNode.server}` : "尚未选择节点"}</span>}
        />
        <Metric
          icon={Gauge}
          label="平均延迟"
          value={stats.avg == null ? "—" : String(stats.avg)}
          unit={stats.avg == null ? undefined : "ms"}
          foot={<span>基于已测速节点</span>}
        />
      </div>

      <Card
        title="节点列表"
        subtitle={nodes ? `${list.length} / ${nodes.nodes.length} 个节点` : "读取中…"}
        action={
          <Toolbar>
            <div className="input-group search-input">
              <Search aria-hidden="true" />
              <input
                className="input"
                type="search"
                aria-label="搜索节点"
                placeholder="搜索名称、协议、地址"
                value={query}
                onChange={(event) => setQuery(event.target.value)}
              />
            </div>
            <Segmented value={filter} options={FILTER_OPTIONS} onChange={setFilter} size="sm" ariaLabel="启用状态" />
            <Segmented value={sort} options={SORT_OPTIONS} onChange={setSort} size="sm" ariaLabel="排序方式" />
          </Toolbar>
        }
      >
        {nodesStatus === "loading" && !nodes ? (
          <Skeleton rows={5} />
        ) : list.length === 0 ? (
          <EmptyState
            icon={Search}
            title={query ? "没有匹配的节点" : "还没有节点"}
            description={query ? "换个关键词试试，或清空搜索。" : "在设置里导入订阅后即可看到节点。"}
            action={
              query ? (
                <button type="button" className="btn btn-sm" onClick={() => setQuery("")}>
                  清空搜索
                </button>
              ) : undefined
            }
          />
        ) : (
          <div className="row-list node-list">
            {list.map((node) => (
              <NodeRow
                key={node.name}
                node={node}
                active={node.name === nodes?.active}
                delay={delays[node.name] ?? null}
                pending={testing && !node.disabled}
                busy={busy != null}
                onSwitch={() => void switchNode(node.name)}
                onToggleEnabled={(enabled) => void toggleNode(node.name, enabled)}
                expanded={expanded === node.name}
                onExpand={() => setExpanded((current) => (current === node.name ? null : node.name))}
                detail={
                  <div className="node-detail-inner">
                    <div className="node-detail-grid">
                      <div className="kv">
                        <span className="kv-k">协议</span>
                        <span className="kv-v">{node.type}</span>
                      </div>
                      <div className="kv">
                        <span className="kv-k">服务器</span>
                        <span className="kv-v" title={`${node.server}:${node.port}`}>
                          {node.server}:{node.port}
                        </span>
                      </div>
                      <div className="kv">
                        <span className="kv-k">下行带宽</span>
                        <span className="kv-v">{node.down_mbps != null ? formatRate(node.down_mbps * 1024 * 1024) : "—"}</span>
                      </div>
                      <div className="kv">
                        <span className="kv-k">上行带宽</span>
                        <span className="kv-v">{node.up_mbps != null ? formatRate(node.up_mbps * 1024 * 1024) : "—"}</span>
                      </div>
                      <div className="kv">
                        <span className="kv-k">延迟</span>
                        <span className="kv-v">
                          <DelayPill delay={delays[node.name] ?? null} pending={testing && !node.disabled} />
                        </span>
                      </div>
                      <div className="kv">
                        <span className="kv-k">状态</span>
                        <span className="kv-v">
                          {node.disabled ? "已停用" : delayTone(delays[node.name] ?? null) === "muted" ? "未测速" : "可用"}
                        </span>
                      </div>
                    </div>
                    <div className="node-detail-actions">
                      <button
                        type="button"
                        className="btn btn-sm btn-primary"
                        disabled={node.disabled || node.name === nodes?.active || busy != null}
                        onClick={() => void switchNode(node.name)}
                      >
                        <Play aria-hidden="true" />
                        {node.name === nodes?.active ? "当前节点" : "切换到该节点"}
                      </button>
                      <button
                        type="button"
                        className="btn btn-sm"
                        disabled={testing || node.disabled}
                        onClick={() => void testOne(node.name)}
                      >
                        <RotateCw aria-hidden="true" />
                        测速
                      </button>
                      <button
                        type="button"
                        className="btn btn-sm"
                        disabled={busy != null}
                        onClick={() => void toggleNode(node.name, node.disabled)}
                      >
                        <PowerOff aria-hidden="true" />
                        {node.disabled ? "启用节点" : "停用节点"}
                      </button>
                      <ToolbarSpacer />
                      {node.remark && (
                        <span className="node-detail-remark" title={node.remark}>
                          {node.remark}
                        </span>
                      )}
                    </div>
                  </div>
                }
              />
            ))}
          </div>
        )}
      </Card>
    </div>
  );
}
