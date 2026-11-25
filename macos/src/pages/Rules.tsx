// 分流规则：域名探测 + 强制代理 / 强制直连域名列表增删清空。
// 规则列表是页面局部状态（data store 不托管路由表），每次写操作后重新拉取以保证一致。
// 探测结果保留最近 5 条，重复域名以最新一次为准（置顶）。
import { useCallback, useEffect, useMemo, useState } from "react";
import { Compass, Plus, RefreshCw, Search, Trash2 } from "lucide-react";
import { backend } from "@/lib/backend";
import { toastError, toastInfo, toastOk } from "@/lib/errors";
import type { ExplainResult, RouteLists } from "@/lib/types";
import { Card, ErrorState, PageHeader, Skeleton, Toolbar } from "@/components/primitives";
import { Modal } from "@/components/Modal";
import { RuleCard } from "@/components/RuleCard";
import "@/styles/pages/rules.css";

type Kind = "proxy" | "direct";

const KIND_LABEL: Record<Kind, string> = { proxy: "代理", direct: "直连" };
const MAX_PROBES = 5;

/** 探测表格的一行：把 ExplainResult 收敛成单行可读的三列。 */
interface ProbeRow {
  key: string;
  domain: string;
  matched: boolean;
  ruleIndex: number | null;
  reason: string;
  action: string;
  outbound: string;
  verdict: string;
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
  }));
}

function verdictOf(row: ProbeRow): { label: string; className: string } {
  if (row.action === "proxy") return { label: "走代理", className: "pill pill-accent" };
  if (row.action === "direct") return { label: "直连", className: "pill" };
  return { label: "默认", className: "pill pill-muted" };
}

export function RulesPage() {
  const [route, setRoute] = useState<RouteLists | null>(null);
  const [status, setStatus] = useState<"loading" | "ready" | "error">("loading");
  const [busy, setBusy] = useState<string | null>(null);

  const [domain, setDomain] = useState("");
  const [explaining, setExplaining] = useState(false);
  const [probes, setProbes] = useState<ProbeRow[]>([]);
  const [probed, setProbed] = useState(false);

  const [proxyDraft, setProxyDraft] = useState("");
  const [directDraft, setDirectDraft] = useState("");
  const [clearing, setClearing] = useState<Kind | null>(null);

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
    }),
    [route],
  );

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
      // 三种真实结局分开说：热生效 / 已写盘但要重启 / 内核没跑只写了盘。
      // changed 为 0 时没有实际动作，不加任何「已生效」尾巴。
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
          else setDirectDraft("");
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

  async function runExplain() {
    // 用户可能粘贴 FQDN（末尾带点）：geosite 规则按名字匹配，带点会全部落空。
    const target = domain.trim().replace(/\.+$/, "");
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
        desc={`强制代理 ${totals.proxy} · 强制直连 ${totals.direct} · 探测实时`}
        actions={
          <button type="button" className="btn" onClick={() => void load()} disabled={status === "loading"}>
            <RefreshCw aria-hidden="true" />
            刷新
          </button>
        }
      />

      <Card
        title="域名分流探测"
        action={
          <span className="probe-totals">
            <span className="chip chip-accent" title="强制代理域名数">
              代理 <b>{totals.proxy}</b>
            </span>
            <span className="chip" title="强制直连域名数">
              直连 <b>{totals.direct}</b>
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
              placeholder="域名或 URL，例如 api.openai.com"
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
              <span>{probed ? "没有解析结果，换一个域名或检查内核是否在运行。" : "输入域名后回车，查看命中的规则与最终去向。"}</span>
            </div>
          ) : (
            <table className="table probe-table">
              <colgroup>
                <col style={{ width: "34%" }} />
                <col style={{ width: "50%" }} />
                <col style={{ width: "16%" }} />
              </colgroup>
              <thead>
                <tr>
                  <th>域名</th>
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
                      <td>
                        {row.matched ? (
                          <span className="probe-rule" title={row.verdict}>
                            <span className="probe-rule-id mono">#{row.ruleIndex ?? "?"}</span>
                            <span>{row.reason}</span>
                            <span className="probe-rule-out mono">{row.outbound}</span>
                          </span>
                        ) : (
                          <span className="probe-rule-empty">未命中 · 走默认策略</span>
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
              {/* 列表被填满时，卡底用一句真实行为说明收尾，避免大片空白像未完成 */}
              <p className="rule-note">
                {kind === "proxy"
                  ? "命中后优先走代理，并用远程 DNS 解析；与强制直连名单互斥。"
                  : "排在规则集之前：被广告拦截误杀的域名可在这里放行；与强制代理名单互斥。"}
              </p>
            </Card>
          );
        })}
      </div>

      <Card title="判定顺序" subtitle="按从上到下匹配，命中即停">
        <ol className="rule-order">
          <li className="rule-order-item">
            <b>1. 强制代理</b>
            <span>显式名单，命中后优先走代理出口，并用远程 DNS 解析。</span>
          </li>
          <li className="rule-order-item">
            <b>2. 强制直连</b>
            <span>显式名单，排在订阅规则集之前，可放行被误杀的域名。</span>
          </li>
          <li className="rule-order-item">
            <b>3. 规则集与广告拦截</b>
            <span>geosite、geoip 与广告拦截按订阅顺序生效。</span>
          </li>
          <li className="rule-order-item">
            <b>4. 默认出口</b>
            <span>都没命中时，由当前节点与分流模式决定去向。</span>
          </li>
        </ol>
      </Card>

      <Modal
        open={clearing != null}
        onClose={() => setClearing(null)}
        title="清空域名列表"
        subtitle={clearing ? `清空后这些域名回到默认分流逻辑，此操作不可撤销。` : undefined}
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
          当前共有 {clearing === "proxy" ? totals.proxy : totals.direct} 个域名。
        </p>
      </Modal>
    </div>
  );
}
