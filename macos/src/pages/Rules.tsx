// 分流规则：域名探测（DNS+路由+GeoIP）+ AI 分流顾问 + 强制代理 / 强制直连 / AI 专用 / 进程分流。
import { useCallback, useEffect, useMemo, useState } from "react";
import { Check, Compass, Cpu, Download, Plus, RefreshCw, Search, Sparkles, Trash2 } from "lucide-react";
import { backend } from "@/lib/backend";
import { toastError, toastInfo, toastOk } from "@/lib/errors";
import type { AdviseReport, AdviseSuggestion, ExplainResult, RouteLists } from "@/lib/types";
import { useDataStore } from "@/stores/data";
import { Card, ErrorState, PageHeader, Skeleton, Toolbar } from "@/components/primitives";
import { Modal } from "@/components/Modal";
import { RuleCard } from "@/components/RuleCard";
import "@/styles/pages/rules.css";

type Kind = "proxy" | "direct" | "ai";
type ProcKind = "proxy" | "direct";

const KIND_LABEL: Record<Kind, string> = { proxy: "代理", direct: "直连", ai: "AI 专用" };
const MAX_PROBES = 5;

interface ProbeRow {
  key: string;
  domain: string;
  matched: boolean;
  ruleIndex: number | null;
  reason: string;
  action: string;
  outbound: string;
  verdict: string;
  dnsServer: string;
  dnsReason: string;
  resolvedIps: string[];
}

function toProbeRows(results: ExplainResult[]): ProbeRow[] {
  return results.map((item, index) => ({
    key: `${item.domain}-${index}`,
    domain: item.domain,
    matched: item.matched,
    ruleIndex: item.rule_index,
    reason: item.reason,
    action: item.action,
    outbound: item.outbound,
    verdict: item.verdict,
    dnsServer: item.dns_server ?? "",
    dnsReason: item.dns_reason ?? "",
    resolvedIps: item.resolved_ips ?? [],
  }));
}

/** 修复原 Bug：CLI 把 proxy/direct/ai 放在 outbound 字段，action 只在 reject/hijack-dns 时非空。 */
function verdictOf(row: ProbeRow): { label: string; className: string } {
  if (row.action === "reject") return { label: "已拦截", className: "pill pill-danger" };
  if (row.outbound === "ai") return { label: "AI 分组", className: "pill pill-accent" };
  if (row.outbound === "proxy" || row.action === "proxy") return { label: "走代理", className: "pill pill-accent" };
  if (row.outbound === "direct" || row.action === "direct") return { label: "直连", className: "pill" };
  return { label: "默认代理", className: "pill pill-muted" };
}

export function RulesPage() {
  const nodes = useDataStore((s) => s.nodes);
  const switchNode = useDataStore((s) => s.switchNode);

  const [route, setRoute] = useState<RouteLists | null>(null);
  const [status, setStatus] = useState<"loading" | "ready" | "error">("loading");
  const [busy, setBusy] = useState<string | null>(null);

  const [domain, setDomain] = useState("");
  const [explaining, setExplaining] = useState(false);
  const [probes, setProbes] = useState<ProbeRow[]>([]);
  const [probed, setProbed] = useState(false);

  const [proxyDraft, setProxyDraft] = useState("");
  const [directDraft, setDirectDraft] = useState("");
  const [aiDraft, setAiDraft] = useState("");
  const [procDirectDraft, setProcDirectDraft] = useState("");
  const [procProxyDraft, setProcProxyDraft] = useState("");
  const [clearing, setClearing] = useState<Kind | null>(null);

  const [updatingRules, setUpdatingRules] = useState(false);
  const [advising, setAdvising] = useState(false);
  const [advice, setAdvice] = useState<AdviseReport | null>(null);
  const [acceptedIds, setAcceptedIds] = useState<Record<string, boolean>>({});

  const load = useCallback(async () => {
    setStatus((current) => (current === "ready" ? "ready" : "loading"));
    try {
      const next = await backend.route();
      setRoute(next);
      setStatus("ready");
    } catch (error) {
      toastError(error, "读取分流规则失败");
      setStatus("error");
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const totals = useMemo(
    () => ({
      proxy: route?.proxy_domains.length ?? 0,
      direct: route?.direct_domains.length ?? 0,
      ai: route?.ai_domains?.length ?? 0,
      procDirect: route?.direct_processes?.length ?? 0,
      procProxy: route?.proxy_processes?.length ?? 0,
    }),
    [route],
  );

  const aiNodeChoices = useMemo(() => {
    const enabled = (nodes?.nodes ?? []).filter((n) => !n.disabled).map((n) => n.name);
    const list = ["proxy"];
    if (route?.auto_group && enabled.length >= 2) list.push("auto");
    list.push(...enabled);
    return list;
  }, [nodes, route]);

  async function mutate(kind: Kind, action: "add" | "remove" | "clear", domains: string[]) {
    const trimmed = domains.map((item) => item.trim()).filter(Boolean);
    if (action === "add" && trimmed.length === 0) return;
    setBusy(`${kind}:${action}:${trimmed.join(",")}`);
    try {
      const result = await backend.setRoute(kind, action, trimmed);
      if (!result.ok) {
        toastError({
          code: "route_failed",
          message: result.detail.trim() || "修改分流规则失败",
          hint: "看「日志」页的报错，或检查 nodes.json 是否可写",
        });
        return;
      }
      const count =
        action === "add"
          ? result.changed.length
          : action === "remove"
            ? result.removed.length || result.changed.length
            : result.removed.length;
      const tail =
        count === 0
          ? ""
          : result.hot
            ? "（已生效，内核没重启）"
            : result.needs_restart
              ? "（已写入，另有改动待重启）"
              : "（内核未运行，下次启动生效）";
      if (action === "add") {
        if (result.changed.length > 0) {
          toastOk(`已加入${KIND_LABEL[kind]}列表${tail}`, result.changed.join("、"));
          if (kind === "proxy") setProxyDraft("");
          else if (kind === "direct") setDirectDraft("");
          else setAiDraft("");
        } else {
          toastInfo("域名已在列表中", trimmed.join("、"));
        }
      } else if (action === "remove") {
        if (count > 0) {
          toastOk(`已从${KIND_LABEL[kind]}列表移除${tail}`, result.removed.join("、") || trimmed.join("、"));
        } else {
          toastInfo("名单里没有这些域名", trimmed.join("、"));
        }
      } else if (count > 0) {
        toastOk(`已清空${KIND_LABEL[kind]}列表${tail}`, `${count} 个域名`);
      } else {
        toastInfo("分流名单本就为空", "没有需要清空的域名");
      }
      if (result.needs_restart) {
        toastInfo("另有改动需要重启内核才生效", "设置页 →「重启内核」");
      }
      await load();
    } catch (error) {
      toastError(error, `${KIND_LABEL[kind]}列表更新失败`);
    } finally {
      setBusy(null);
    }
  }

  async function mutateProcess(kind: ProcKind, action: "add" | "remove" | "clear", names: string[]) {
    const trimmed = names.map((s) => s.trim()).filter(Boolean);
    if (action === "add" && trimmed.length === 0) return;
    setBusy(`proc:${kind}:${action}`);
    try {
      const result = await backend.setProcessRoute(kind, action, trimmed);
      if (action === "add") {
        toastOk(`已加入${kind === "proxy" ? "代理" : "直连"}进程`, result.changed.join("、") || trimmed.join("、"));
        if (kind === "proxy") setProcProxyDraft("");
        else setProcDirectDraft("");
      } else if (action === "remove") {
        toastOk("已移除进程规则", trimmed.join("、"));
      } else {
        toastOk("已清空进程规则");
      }
      await load();
    } catch (error) {
      toastError(error, "进程分流更新失败");
    } finally {
      setBusy(null);
    }
  }

  async function runExplain() {
    const target = domain.trim();
    if (!target) return;
    setExplaining(true);
    try {
      const results = await backend.explain(target);
      const next = toProbeRows(results);
      setProbes((current) => {
        const fresh = next.filter((row, index, all) => all.findIndex((item) => item.domain === row.domain) === index);
        const merged = [...fresh, ...current.filter((row) => !fresh.some((item) => item.domain === row.domain))];
        return merged.slice(0, MAX_PROBES);
      });
      setProbed(true);
    } catch (error) {
      toastError(error, "解析分流结果失败");
      setProbes([]);
      setProbed(true);
    } finally {
      setExplaining(false);
    }
  }

  async function runUpdateRules() {
    if (updatingRules) return;
    setUpdatingRules(true);
    try {
      const res = await backend.rulesUpdate();
      if (res.updated.length > 0) {
        toastOk(
          res.reloaded ? "规则集已热更新" : "规则集已下载",
          `${res.updated.join("、")}${res.failed.length ? `（未更新：${res.failed.join("、")}）` : ""}`,
        );
      } else {
        toastError({ code: "rules_update_empty", message: "没有规则集被更新", hint: "检查网络连通性" });
      }
    } catch (error) {
      toastError(error, "规则集更新失败");
    } finally {
      setUpdatingRules(false);
    }
  }

  async function runAdvise(useLlm: boolean) {
    if (advising) return;
    setAdvising(true);
    setAcceptedIds({});
    try {
      const report = await backend.advise(useLlm);
      setAdvice(report);
      if (report.suggestions.length === 0) {
        toastInfo("当前连接分流良好", `共分析 ${report.total_connections} 条连接，暂无待调整域名`);
      }
    } catch (error) {
      toastError(error, "AI 分流分析失败");
    } finally {
      setAdvising(false);
    }
  }

  async function acceptSuggestion(sug: AdviseSuggestion) {
    const kind: Kind =
      sug.recommended_action === "direct" ? "direct" : sug.recommended_action === "ai" ? "ai" : "proxy";
    await mutate(kind, "add", [sug.domain]);
    setAcceptedIds((prev) => ({ ...prev, [sug.id]: true }));
  }

  if (status === "error" && !route) {
    return (
      <div className="page-body fill rules-page">
        <PageHeader title="分流规则" />
        <ErrorState message="分流规则读取失败，请检查内核配置文件权限。" onRetry={() => void load()} />
      </div>
    );
  }

  return (
    <div className="page-body fill rules-page">
      <PageHeader
        title="分流规则"
        desc={`强制代理 ${totals.proxy} · 强制直连 ${totals.direct} · AI 专用 ${totals.ai} · 进程 ${totals.procDirect + totals.procProxy}`}
        actions={
          <>
            <button type="button" className="btn" onClick={() => void runUpdateRules()} disabled={updatingRules}>
              <Download aria-hidden="true" />
              {updatingRules ? "更新中…" : "更新规则集"}
            </button>
            <button type="button" className="btn" onClick={() => void load()} disabled={status === "loading"}>
              <RefreshCw aria-hidden="true" />
              刷新
            </button>
          </>
        }
      />

      <Card
        title="域名分流探测"
        subtitle="同时展示 DNS 分流、解析 IP 与路由命中"
        action={
          <span className="probe-totals">
            <span className="chip chip-accent" title="强制代理域名数">
              代理 <b>{totals.proxy}</b>
            </span>
            <span className="chip" title="强制直连域名数">
              直连 <b>{totals.direct}</b>
            </span>
            <span className="chip" title="AI 专用域名数">
              AI <b>{totals.ai}</b>
            </span>
          </span>
        }
      >
        <Toolbar className="probe-toolbar">
          <div className="input-group probe-input">
            <Search aria-hidden="true" />
            <input
              className="input"
              type="text"
              aria-label="测试域名"
              placeholder="域名或 URL，例如 https://api.openai.com/v1"
              value={domain}
              onChange={(event) => setDomain(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter") void runExplain();
              }}
            />
          </div>
          <button
            type="button"
            className="btn btn-primary"
            onClick={() => void runExplain()}
            disabled={explaining || !domain.trim()}
          >
            <Compass aria-hidden="true" />
            {explaining ? "探测中…" : "探测"}
          </button>
        </Toolbar>

        <div className="probe-results">
          {probes.length === 0 ? (
            <div className="probe-empty">
              <Compass aria-hidden="true" />
              <span>{probed ? "没有解析结果，换一个域名或检查内核是否在运行。" : "输入域名或 URL 后回车，查看 DNS 分流、解析 IP 与路由去向。"}</span>
            </div>
          ) : (
            <table className="table probe-table">
              <colgroup>
                <col style={{ width: "26%" }} />
                <col style={{ width: "22%" }} />
                <col style={{ width: "36%" }} />
                <col style={{ width: "16%" }} />
              </colgroup>
              <thead>
                <tr>
                  <th>域名</th>
                  <th>DNS / 解析</th>
                  <th>命中规则</th>
                  <th className="probe-cell-verdict">结论</th>
                </tr>
              </thead>
              <tbody>
                {probes.map((row) => {
                  const verdict = verdictOf(row);
                  return (
                    <tr key={row.key} title={row.verdict}>
                      <td className="probe-cell-domain" title={row.domain}>
                        {row.domain}
                      </td>
                      <td
                        className="mono"
                        style={{ fontSize: 11, color: "var(--text-2)" }}
                        title={row.resolvedIps.join(", ") || row.dnsReason}
                      >
                        {row.dnsServer || "—"}
                        {row.resolvedIps.length > 0 ? ` · ${row.resolvedIps[0]}` : ""}
                      </td>
                      <td>
                        {row.matched ? (
                          <span className="probe-rule" title={row.verdict}>
                            <span className="probe-rule-id mono">#{row.ruleIndex ?? "?"}</span>
                            <span>{row.reason}</span>
                            {row.outbound ? <span className="probe-rule-out mono">→ {row.outbound}</span> : null}
                          </span>
                        ) : (
                          <span className="probe-rule-empty">未命中 · 走默认 final</span>
                        )}
                      </td>
                      <td className="probe-cell-verdict">
                        <span className={verdict.className} title={row.verdict}>
                          {verdict.label}
                        </span>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          )}
        </div>
      </Card>

      <Card
        title="AI 智能分流顾问"
        subtitle={
          advice
            ? `已分析 ${advice.total_connections} 条活动连接（${advice.final_connections} 条落入默认 final）${advice.used_llm ? " · LLM 增强" : ""}`
            : "分析当前活动连接与日志报错，发现误绕海外的国内/CDN 域名与 AI 服务"
        }
        action={
          <div style={{ display: "flex", gap: 6 }}>
            <button type="button" className="btn btn-sm" disabled={advising} onClick={() => void runAdvise(false)}>
              <Sparkles aria-hidden="true" />
              {advising ? "分析中…" : "分析当前流量"}
            </button>
            <button
              type="button"
              className="btn btn-sm btn-ghost"
              disabled={advising}
              onClick={() => void runAdvise(true)}
              title="使用设置页中配置的 LLM 接口做进一步语义分类"
            >
              LLM 深度分析
            </button>
          </div>
        }
      >
        {!advice ? (
          <div className="probe-empty">
            <Sparkles aria-hidden="true" />
            <span>点击「分析当前流量」扫描活动连接与内核报错，所有建议可一键热生效、不重启内核。</span>
          </div>
        ) : (
          <div style={{ display: "flex", flexDirection: "column", gap: 8 }}>
            {advice.diagnostics.map((d) => (
              <div
                key={d}
                style={{
                  fontSize: 11.5,
                  color: "var(--text-2)",
                  padding: "6px 10px",
                  background: "var(--surface-2)",
                  borderRadius: "var(--radius-md)",
                  border: "1px solid var(--line-soft)",
                }}
              >
                {d}
              </div>
            ))}
            {advice.suggestions.length === 0 ? (
              <div className="probe-empty">当前分流状态良好，没有发现需要调整的域名。</div>
            ) : (
              <div style={{ display: "flex", flexDirection: "column", gap: 4 }}>
                {advice.suggestions.map((sug) => {
                  const done = Boolean(acceptedIds[sug.id]);
                  const actionLabel =
                    sug.recommended_action === "direct"
                      ? "加直连"
                      : sug.recommended_action === "ai"
                        ? "加 AI 组"
                        : "加代理";
                  return (
                    <div
                      key={sug.id}
                      style={{
                        display: "flex",
                        alignItems: "center",
                        justifyContent: "space-between",
                        gap: 10,
                        padding: "6px 10px",
                        border: "1px solid var(--line-soft)",
                        borderRadius: "var(--radius-md)",
                      }}
                    >
                      <div style={{ minWidth: 0 }}>
                        <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                          <span className="mono" style={{ fontSize: 12, fontWeight: 500, color: "var(--text)" }}>
                            {sug.domain}
                          </span>
                          <span className="chip" style={{ fontSize: 10 }}>
                            {sug.confidence}
                          </span>
                          {sug.count > 0 && (
                            <span style={{ fontSize: 10.5, color: "var(--text-3)" }}>{sug.count} 条连接</span>
                          )}
                        </div>
                        <div style={{ fontSize: 11.5, color: "var(--text-3)", marginTop: 2 }}>{sug.reason}</div>
                      </div>
                      <button
                        type="button"
                        className={done ? "btn btn-sm btn-ghost" : "btn btn-sm btn-primary"}
                        disabled={done || busy != null}
                        onClick={() => void acceptSuggestion(sug)}
                      >
                        {done ? (
                          <>
                            <Check aria-hidden="true" />
                            已采纳
                          </>
                        ) : (
                          actionLabel
                        )}
                      </button>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        )}
      </Card>

      <div className="grid-2 fill">
        {(["proxy", "direct"] as const).map((kind) => {
          const domains = kind === "proxy" ? (route?.proxy_domains ?? []) : (route?.direct_domains ?? []);
          const draft = kind === "proxy" ? proxyDraft : directDraft;
          const setDraft = kind === "proxy" ? setProxyDraft : setDirectDraft;
          return (
            <Card
              key={kind}
              className="fill"
              title={`强制${KIND_LABEL[kind]}`}
              action={
                <>
                  <span className="rule-hd-count">{domains.length} 个</span>
                  <button
                    type="button"
                    className="btn btn-sm btn-ghost"
                    disabled={domains.length === 0 || busy != null}
                    onClick={() => setClearing(kind)}
                  >
                    <Trash2 aria-hidden="true" />
                    清空
                  </button>
                </>
              }
            >
              <div className="rule-add-row">
                <div className="input-group">
                  <Plus aria-hidden="true" />
                  <input
                    className="input"
                    type="text"
                    aria-label={`加入强制${KIND_LABEL[kind]}域名`}
                    placeholder={`加入强制${KIND_LABEL[kind]}域名`}
                    value={draft}
                    onChange={(event) => setDraft(event.target.value)}
                    onKeyDown={(event) => {
                      if (event.key === "Enter") void mutate(kind, "add", [draft]);
                    }}
                  />
                </div>
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={busy != null || !draft.trim()}
                  onClick={() => void mutate(kind, "add", [draft])}
                >
                  添加
                </button>
              </div>

              {status === "loading" && !route ? (
                <div className="rule-list fill">
                  <Skeleton rows={3} />
                </div>
              ) : domains.length === 0 ? (
                <div className="rule-empty">
                  {kind === "proxy"
                    ? "还没有强制代理域名。加入后这些域名始终走代理出口。"
                    : "还没有强制直连域名。加入后这些域名始终直连，不经过代理。"}
                </div>
              ) : (
                <div className="rule-list fill">
                  {domains.map((item) => (
                    <RuleCard
                      key={item}
                      domain={item}
                      busy={busy != null}
                      onRemove={() => void mutate(kind, "remove", [item])}
                    />
                  ))}
                </div>
              )}
              <p className="rule-note">
                {kind === "proxy"
                  ? "命中后优先走代理，并用远程 DNS 解析；与直连 / AI 名单互斥。"
                  : "排在规则集之前：被广告拦截误杀或国内 AI/业务域名可在此放行。"}
              </p>
            </Card>
          );
        })}
      </div>

      <div className="grid-2 fill">
        <Card
          className="fill"
          title="AI 专用分流"
          subtitle="可绑定独立纯净节点（防止 OpenAI / Claude 风控）"
          action={
            <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
              <select
                className="input"
                aria-label="AI 策略组出口节点"
                style={{ height: 26, fontSize: 11.5, padding: "0 8px", width: "auto" }}
                value={route?.ai_node ?? "proxy"}
                onChange={(e) => {
                  const next = e.target.value;
                  void switchNode(next, "ai").then(() => load());
                }}
              >
                {aiNodeChoices.map((n) => (
                  <option key={n} value={n}>
                    {n === "proxy" ? "跟随主出口 (proxy)" : n === "auto" ? "自动择优 (auto)" : n}
                  </option>
                ))}
              </select>
              <button
                type="button"
                className="btn btn-sm btn-ghost"
                disabled={totals.ai === 0 || busy != null}
                onClick={() => setClearing("ai")}
              >
                <Trash2 aria-hidden="true" />
              </button>
            </div>
          }
        >
          <div className="rule-add-row">
            <div className="input-group">
              <Plus aria-hidden="true" />
              <input
                className="input"
                type="text"
                aria-label="加入 AI 专用域名"
                placeholder="例如 claude.ai / openai.com"
                value={aiDraft}
                onChange={(e) => setAiDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") void mutate("ai", "add", [aiDraft]);
                }}
              />
            </div>
            <button
              type="button"
              className="btn btn-sm"
              disabled={busy != null || !aiDraft.trim()}
              onClick={() => void mutate("ai", "add", [aiDraft])}
            >
              添加
            </button>
          </div>
          {(route?.ai_domains ?? []).length === 0 ? (
            <div className="rule-empty">暂无 AI 专用域名。</div>
          ) : (
            <div className="rule-list fill">
              {(route?.ai_domains ?? []).map((item) => (
                <RuleCard
                  key={item}
                  domain={item}
                  busy={busy != null}
                  onRemove={() => void mutate("ai", "remove", [item])}
                />
              ))}
            </div>
          )}
          <p className="rule-note">走独立 ai 策略组并用远程 DoH 解析；与强制直连/代理互斥，热生效。</p>
        </Card>

        <Card
          className="fill"
          title="按进程分流"
          subtitle="输入可执行文件名（如 WeChat / DingTalk / Cursor），零重启热生效"
          action={
            <span className="rule-hd-count">
              <Cpu aria-hidden="true" style={{ width: 12, height: 12, verticalAlign: -2, marginRight: 4 }} />
              {totals.procDirect + totals.procProxy} 个
            </span>
          }
        >
          <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
            <div>
              <div style={{ fontSize: 11, color: "var(--text-3)", marginBottom: 4 }}>直连进程（不走代理）</div>
              <div className="rule-add-row">
                <div className="input-group">
                  <Plus aria-hidden="true" />
                  <input
                    className="input"
                    type="text"
                    placeholder="例如 WeChat / DingTalk"
                    value={procDirectDraft}
                    onChange={(e) => setProcDirectDraft(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") void mutateProcess("direct", "add", [procDirectDraft]);
                    }}
                  />
                </div>
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={busy != null || !procDirectDraft.trim()}
                  onClick={() => void mutateProcess("direct", "add", [procDirectDraft])}
                >
                  加直连
                </button>
              </div>
              {(route?.direct_processes ?? []).length > 0 && (
                <div className="rule-list" style={{ maxHeight: 96 }}>
                  {(route?.direct_processes ?? []).map((p) => (
                    <RuleCard
                      key={`dp:${p}`}
                      domain={p}
                      busy={busy != null}
                      onRemove={() => void mutateProcess("direct", "remove", [p])}
                    />
                  ))}
                </div>
              )}
            </div>

            <div>
              <div style={{ fontSize: 11, color: "var(--text-3)", marginBottom: 4 }}>强制代理进程</div>
              <div className="rule-add-row">
                <div className="input-group">
                  <Plus aria-hidden="true" />
                  <input
                    className="input"
                    type="text"
                    placeholder="例如 git / curl / Cursor"
                    value={procProxyDraft}
                    onChange={(e) => setProcProxyDraft(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") void mutateProcess("proxy", "add", [procProxyDraft]);
                    }}
                  />
                </div>
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={busy != null || !procProxyDraft.trim()}
                  onClick={() => void mutateProcess("proxy", "add", [procProxyDraft])}
                >
                  加代理
                </button>
              </div>
              {(route?.proxy_processes ?? []).length > 0 && (
                <div className="rule-list" style={{ maxHeight: 96 }}>
                  {(route?.proxy_processes ?? []).map((p) => (
                    <RuleCard
                      key={`pp:${p}`}
                      domain={p}
                      busy={busy != null}
                      onRemove={() => void mutateProcess("proxy", "remove", [p])}
                    />
                  ))}
                </div>
              )}
            </div>
          </div>
          <p className="rule-note">按进程分流排在域名规则之前，需在 TUN 模式下由内核自动识别进程。</p>
        </Card>
      </div>

      <Card title="判定顺序" subtitle="按从上到下匹配，命中即停">
        <ol className="rule-order">
          <li className="rule-order-item">
            <b>1. 局域网与节点自身</b>
            <span>私有地址、节点服务器 IP 永远直连，防止 Global 断网与测速套娃。</span>
          </li>
          <li className="rule-order-item">
            <b>2. 分流模式 & 进程 & 显式名单</b>
            <span>Direct/Global 模式、按进程名单、强制代理/直连/AI 专用名单（均支持热更新）。</span>
          </li>
          <li className="rule-order-item">
            <b>3. 规则集与 Apple CN</b>
            <span>广告拦截 → geosite-gfw → Apple/iCloud 国内 CDN → geosite-cn → geoip-cn。</span>
          </li>
          <li className="rule-order-item">
            <b>4. 默认出口</b>
            <span>均未命中时走主出口（可选自动择优 auto 或指定节点）。</span>
          </li>
        </ol>
      </Card>

      <Modal
        open={clearing != null}
        onClose={() => setClearing(null)}
        title={`清空${clearing ? KIND_LABEL[clearing] : ""}域名列表`}
        subtitle="只清空当前选中的列表，不会影响其他名单；此操作不可撤销。"
        footer={
          <>
            <button type="button" className="btn btn-ghost" onClick={() => setClearing(null)}>
              取消
            </button>
            <button
              type="button"
              className="btn btn-danger"
              disabled={busy != null}
              onClick={() => {
                if (!clearing) return;
                const kind = clearing;
                setClearing(null);
                void mutate(kind, "clear", []);
              }}
            >
              确认清空
            </button>
          </>
        }
      >
        <p className="modal-note">
          当前共有{" "}
          {clearing === "proxy" ? totals.proxy : clearing === "direct" ? totals.direct : totals.ai} 个域名。
        </p>
      </Modal>
    </div>
  );
}
