// 节点页（v0.4）：页头 + 单卡（工具栏 + 紧凑表格 + 行内展开详情）。
// 结构：状态点 / 名称+备注 / 类型 / 服务器 / 带宽 / 延迟 / 启用 / 详情；
// 排序筛选搜索沿用 ui store，测速与切换沿用 data store，无重复动作按钮。
import { useEffect, useMemo, useState } from "react";
import { Check, Gauge, Power, PowerOff, RefreshCw, RotateCw, Search, Sparkles, Waypoints, Zap } from "lucide-react";
import { backend } from "@/lib/backend";
import { toastError, toastOk } from "@/lib/errors";
import type { AiNodeCheck } from "@/lib/types";
import { NodeRow } from "@/components/NodeRow";
import {
  Card,
  DelayPill,
  EmptyState,
  ErrorState,
  IconButton,
  Kv,
  PageHeader,
  Segmented,
  Skeleton,
  Toolbar,
  ToolbarSpacer,
} from "@/components/primitives";
import type { NodeFilter, NodeSort } from "@/stores/ui";
import { useUiStore } from "@/stores/ui";
import { useDataStore } from "@/stores/data";
import "@/styles/pages/nodes.css";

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
  const {
    nodes,
    nodesStatus,
    snapshot,
    delays,
    testing,
    busy,
    loadNodes,
    testNodes,
    testOne,
    switchNode,
    toggleNode,
  } = useDataStore();
  const query = useUiStore((s) => s.nodesQuery);
  const sort = useUiStore((s) => s.nodesSort);
  const filter = useUiStore((s) => s.nodesFilter);
  const setQuery = useUiStore((s) => s.setNodesQuery);
  const setSort = useUiStore((s) => s.setNodesSort);
  const setFilter = useUiStore((s) => s.setNodesFilter);
  const [expanded, setExpanded] = useState<string | null>(null);
  const [checkingAi, setCheckingAi] = useState(false);
  const [aiChecks, setAiChecks] = useState<Record<string, AiNodeCheck>>({});

  // 启动时静默读一次缓存的 AI 检测结果
  useEffect(() => {
    void backend
      .checkAi({ cached: true })
      .then((res) => {
        const map: Record<string, AiNodeCheck> = {};
        for (const r of res.results) map[r.node] = r;
        setAiChecks(map);
      })
      .catch(() => undefined);
  }, []);

  async function runCheckAi() {
    if (checkingAi) return;
    setCheckingAi(true);
    try {
      const res = await backend.checkAi({ cached: false });
      const map: Record<string, AiNodeCheck> = {};
      for (const r of res.results) map[r.node] = r;
      setAiChecks(map);
      toastOk(
        "AI 可用性体检完成",
        res.recommended ? `推荐节点：${res.recommended}` : `${res.results.length} 个节点已检测`,
      );
    } catch (error) {
      toastError(error, "AI 可用性体检失败");
    } finally {
      setCheckingAi(false);
    }
  }

  const total = nodes?.nodes.length ?? 0;
  const activeNode = nodes?.active ?? null;

  const list = useMemo(() => {
    const all = nodes?.nodes ?? [];
    const keyword = query.trim().toLowerCase();
    const filtered = all.filter((node) => {
      if (filter === "enabled" && node.disabled) return false;
      if (filter === "disabled" && !node.disabled) return false;
      if (!keyword) return true;
      return [node.name, node.type, node.server, node.remark]
        .join(" ")
        .toLowerCase()
        .includes(keyword);
    });
    const sorted = [...filtered];
    sorted.sort((a, b) => {
      if (sort === "name") return a.name.localeCompare(b.name);
      if (sort === "type") return a.type.localeCompare(b.type) || a.name.localeCompare(b.name);
      if (sort === "delay") {
        // 未测速/停用节点排在最后，避免「—」混在数值里打断比较
        const da = delays[a.name] ?? null;
        const db = delays[b.name] ?? null;
        if (da == null && db == null) return a.name.localeCompare(b.name);
        if (da == null) return 1;
        if (db == null) return -1;
        return da - db;
      }
      return 0;
    });
    return sorted;
  }, [nodes, filter, sort, query, delays]);

  const stats = useMemo(() => {
    const all = nodes?.nodes ?? [];
    const measured = all
      .map((node) => delays[node.name])
      .filter((delay): delay is number => typeof delay === "number");
    return {
      enabled: all.filter((node) => !node.disabled).length,
      avg: measured.length
        ? Math.round(measured.reduce((sum, delay) => sum + delay, 0) / measured.length)
        : null,
    };
  }, [nodes, delays]);

  // 列表刷新后展开的节点可能已被删除，收起悬空的详情行
  useEffect(() => {
    if (expanded && nodes && !nodes.nodes.some((node) => node.name === expanded)) setExpanded(null);
  }, [nodes, expanded]);

  const desc = nodes
    ? `${total} 个节点 · ${stats.enabled} 已启用 · 平均 ${stats.avg == null ? "—" : `${stats.avg} ms`}`
    : "正在读取节点列表…";

  const header = (
    <PageHeader
      title="节点"
      desc={desc}
      actions={
        <>
          <IconButton
            icon={RefreshCw}
            label="刷新节点列表"
            onClick={() => void loadNodes(true)}
            disabled={nodesStatus === "loading"}
          />
          {stats.enabled >= 2 && (
            <button
              type="button"
              className="btn"
              onClick={() => void switchNode("auto")}
              disabled={busy != null || snapshot?.active === "auto"}
              title="切换到 urltest 自动择优分组，按延迟自动选优并在节点故障时秒级切换"
            >
              <Zap aria-hidden="true" />
              {snapshot?.active === "auto" ? "自动择优中" : "自动择优"}
            </button>
          )}
          <button
            type="button"
            className="btn"
            onClick={() => void runCheckAi()}
            disabled={checkingAi || busy != null}
            title="实测各节点对 OpenAI / Claude / Gemini / Cursor / Copilot 的可用性与出口地区"
          >
            <Sparkles aria-hidden="true" />
            {checkingAi ? "体检中…" : "AI 可用性体检"}
          </button>
          <button
            type="button"
            className="btn btn-primary"
            onClick={() => void testNodes()}
            disabled={testing || busy != null}
          >
            <Gauge aria-hidden="true" />
            {testing ? "测速中…" : "全部测速"}
          </button>
        </>
      }
    />
  );

  if (nodesStatus === "error" && !nodes) {
    return (
      <div className="page-body nodes-page fill">
        {header}
        <Card className="nodes-card fill" bodyClassName="nodes-body">
          <ErrorState message="节点列表读取失败，请确认内核配置文件是否存在。" onRetry={() => void loadNodes(false)} />
        </Card>
      </div>
    );
  }

  const toggleExpanded = (name: string) => setExpanded((current) => (current === name ? null : name));

  return (
    <div className="page-body nodes-page fill">
      {header}

      <Card className="nodes-card fill" bodyClassName="nodes-body">
        <Toolbar className="nodes-toolbar">
          <div className="input-group nodes-search">
            <Search aria-hidden="true" />
            <input
              className="input"
              type="search"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder="搜索名称、协议、地址"
              aria-label="搜索节点"
              spellCheck={false}
            />
          </div>
          <Segmented
            value={filter}
            options={FILTER_OPTIONS}
            onChange={setFilter}
            size="sm"
            ariaLabel="按启用状态筛选"
          />
          <Segmented
            value={sort}
            options={SORT_OPTIONS}
            onChange={setSort}
            size="sm"
            ariaLabel="节点排序方式"
          />
          <ToolbarSpacer />
          <span className="nodes-count" title="当前显示 / 节点总数">
            {list.length} / {total}
          </span>
        </Toolbar>

        {nodesStatus === "loading" && !nodes ? (
          <Skeleton rows={6} />
        ) : list.length === 0 ? (
          <EmptyState
            icon={Waypoints}
            title={query.trim() || filter !== "all" ? "没有符合条件的节点" : "还没有节点"}
            description={
              query.trim() || filter !== "all"
                ? "换个关键词或筛选条件试试。"
                : "内核配置里没有读到节点，检查配置后刷新。"
            }
            action={
              query.trim() || filter !== "all" ? (
                <button
                  type="button"
                  className="btn btn-sm"
                  onClick={() => {
                    setQuery("");
                    setFilter("all");
                  }}
                >
                  清空筛选
                </button>
              ) : undefined
            }
          />
        ) : (
          <div className="table-wrap scroll nodes-table-wrap fill" role="region" aria-label="节点列表" tabIndex={0}>
            <table className="table nodes-table">
              <caption className="sr-only">
                节点列表：状态、名称、协议、服务器、带宽、延迟、启用开关与详情
              </caption>
              <colgroup>
                <col className="nd-col-dot" />
                <col />
                <col className="nd-col-type" />
                <col className="nd-col-server" />
                <col className="nd-col-bw" />
                <col className="nd-col-delay" />
                <col className="nd-col-switch" />
                <col className="nd-col-more" />
              </colgroup>
              <thead>
                <tr>
                  <th scope="col">
                    <span className="sr-only">状态</span>
                  </th>
                  <th scope="col">名称</th>
                  <th scope="col">类型</th>
                  <th scope="col">服务器</th>
                  <th scope="col" className="right">
                    带宽
                  </th>
                  <th scope="col" className="right">
                    延迟
                  </th>
                  <th scope="col" className="nd-th-switch">
                    启用
                  </th>
                  <th scope="col">
                    <span className="sr-only">详情</span>
                  </th>
                </tr>
              </thead>
              <tbody>
                {list.map((node) => {
                  const isActive = node.name === activeNode;
                  const isExpanded = expanded === node.name;
                  return (
                    <NodeRow
                      key={node.name}
                      node={node}
                      active={isActive}
                      delay={delays[node.name] ?? null}
                      pending={testing}
                      busy={busy != null}
                      onSwitch={() => void switchNode(node.name)}
                      onToggleEnabled={(enabled) => void toggleNode(node.name, enabled)}
                      expanded={isExpanded}
                      onExpand={() => toggleExpanded(node.name)}
                      detail={
                        <div className="nd-detail">
                          <div className="nd-detail-kv">
                            <Kv k="协议" v={node.type} />
                            <Kv
                              k="地址"
                              v={
                                <span className="mono">
                                  {node.server}:{node.port}
                                </span>
                              }
                              title={`${node.server}:${node.port}`}
                            />
                            <Kv
                              k="下行带宽"
                              v={node.down_mbps == null ? "—" : `${Math.round(node.down_mbps)} Mbps`}
                            />
                            <Kv
                              k="上行带宽"
                              v={node.up_mbps == null ? "—" : `${Math.round(node.up_mbps)} Mbps`}
                            />
                            <Kv
                              k="延迟"
                              v={
                                <DelayPill
                                  delay={delays[node.name] ?? null}
                                  pending={testing && !node.disabled}
                                />
                              }
                            />
                            <Kv k="备注" v={node.remark || "—"} />
                            {aiChecks[node.name] && (
                              <Kv
                                k="AI 解锁"
                                v={
                                  <span className="mono" style={{ fontSize: 11 }}>
                                    [{aiChecks[node.name].country}] {aiChecks[node.name].score}/{aiChecks[node.name].total} ·{" "}
                                    {Object.values(aiChecks[node.name].services)
                                      .map((s) => `${s.label}${s.ok ? "✓" : "✗"}`)
                                      .join(" ")}
                                  </span>
                                }
                              />
                            )}
                          </div>
                          <div className="nd-detail-actions">
                            {isActive ? (
                              <span className="nd-detail-current">
                                <Check aria-hidden="true" />
                                当前出口
                              </span>
                            ) : (
                              <button
                                type="button"
                                className="btn btn-sm btn-primary"
                                onClick={() => void switchNode(node.name)}
                                disabled={node.disabled || busy != null}
                              >
                                <Power aria-hidden="true" />
                                切换到该节点
                              </button>
                            )}
                            <button
                              type="button"
                              className="btn btn-sm"
                              onClick={() => void switchNode(node.name, "ai")}
                              disabled={node.disabled || busy != null || snapshot?.ai_node === node.name}
                              title="让 AI 专用分组（OpenAI / Claude / Gemini 等）固定走这个节点"
                            >
                              <Sparkles aria-hidden="true" />
                              {snapshot?.ai_node === node.name ? "当前 AI 节点" : "设为 AI 节点"}
                            </button>
                            <button
                              type="button"
                              className="btn btn-sm"
                              onClick={() => void testOne(node.name)}
                              disabled={testing || node.disabled}
                            >
                              <RotateCw aria-hidden="true" />
                              测速
                            </button>
                            <button
                              type="button"
                              className="btn btn-sm"
                              onClick={() => void toggleNode(node.name, node.disabled)}
                              disabled={busy != null}
                            >
                              {node.disabled ? <Power aria-hidden="true" /> : <PowerOff aria-hidden="true" />}
                              {node.disabled ? "启用节点" : "停用节点"}
                            </button>
                            {node.disabled && <span className="nd-detail-note">已停用，不参与自动选择</span>}
                          </div>
                        </div>
                      }
                    />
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
