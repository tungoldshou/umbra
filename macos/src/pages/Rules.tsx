// 分流规则：域名 explain 时间线 + 代理/直连域名列表增删清空。
// 规则列表是页面局部状态（data store 不托管路由表），每次写操作后重新拉取以保证一致。
import { useCallback, useEffect, useMemo, useState } from "react";
import { Compass, Plus, RefreshCw, Search, Trash2, GitBranch, Globe } from "lucide-react";
import { backend } from "@/lib/backend";
import { toastError, toastOk } from "@/lib/errors";
import type { ExplainResult, RouteLists } from "@/lib/types";
import { Card, EmptyState, ErrorState, PageHeader, Skeleton, Toolbar, ToolbarSpacer } from "@/components/primitives";
import { Modal } from "@/components/Modal";
import { RuleCard } from "@/components/RuleCard";

type Kind = "proxy" | "direct";

const KIND_LABEL: Record<Kind, string> = { proxy: "代理", direct: "直连" };

export function RulesPage() {
  const [route, setRoute] = useState<RouteLists | null>(null);
  const [status, setStatus] = useState<"loading" | "ready" | "error">("loading");
  const [busy, setBusy] = useState<string | null>(null);

  const [domain, setDomain] = useState("");
  const [explaining, setExplaining] = useState(false);
  const [explainResults, setExplainResults] = useState<ExplainResult[] | null>(null);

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
      const changed = result.changed.length + result.removed.length;
      if (action === "add") {
        toastOk(changed > 0 ? `已加入${KIND_LABEL[kind]}列表` : "域名已在列表中", trimmed.join("、"));
        if (kind === "proxy") setProxyDraft("");
        else setDirectDraft("");
      } else if (action === "remove") {
        toastOk(`已从${KIND_LABEL[kind]}列表移除`, trimmed.join("、"));
      } else {
        toastOk(`已清空${KIND_LABEL[kind]}列表`, `${result.removed.length} 个域名`);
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
      setExplainResults(results);
    } catch (error) {
      toastError(error, "解析分流结果失败");
      setExplainResults([]);
    } finally {
      setExplaining(false);
    }
  }

  const explainSteps = useMemo(() => {
    if (!explainResults || explainResults.length === 0) return [];
    return explainResults.map((item, index) => ({
      key: `${item.domain}-${index}`,
      title: item.matched ? `命中规则 #${item.rule_index ?? "?"} · ${item.reason}` : "未命中任何规则 · 走默认策略",
      action: item.action,
      outbound: item.outbound,
      exit: item.exit,
      verdict: item.verdict,
    }));
  }, [explainResults]);

  if (status === "error" && !route) {
    return (
      <div className="page-body">
        <PageHeader eyebrow="RULES" title="分流规则" />
        <ErrorState message="分流规则读取失败，请检查内核配置文件权限。" onRetry={() => void load()} />
      </div>
    );
  }

  return (
    <div className="page-body">
      <PageHeader
        eyebrow="RULES"
        title="分流规则"
        desc="探测某个域名最终走代理还是直连，并维护强制代理 / 强制直连的域名列表。"
        actions={
          <button type="button" className="btn" onClick={() => void load()} disabled={status === "loading"}>
            <RefreshCw aria-hidden="true" />
            刷新
          </button>
        }
      />

      <Card
        title="域名分流探测"
        subtitle="输入域名查看命中规则、出站与出口"
        action={
          <span className="status-chips">
            <span className="status-chip" data-tone="ok">
              代理 <b>{totals.proxy}</b>
            </span>
            <span className="status-chip" data-tone="warn">
              直连 <b>{totals.direct}</b>
            </span>
          </span>
        }
      >
        <div className="explain-input-row">
          <div className="input-group search-input">
            <Search aria-hidden="true" />
            <input
              className="input"
              type="text"
              aria-label="测试域名"
              placeholder="例如 api.openai.com"
              value={domain}
              onChange={(event) => setDomain(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter") void runExplain();
              }}
            />
          </div>
          <button type="button" className="btn btn-primary" onClick={() => void runExplain()} disabled={explaining || !domain.trim()}>
            <Compass aria-hidden="true" />
            {explaining ? "解析中…" : "探测"}
          </button>
        </div>

        {explainResults == null ? (
          <div className="explain-hint">
            <GitBranch aria-hidden="true" />
            <span>输入域名后回车，会展示命中的规则链与最终出口。</span>
          </div>
        ) : explainSteps.length === 0 ? (
          <EmptyState icon={Compass} title="没有解析结果" description="换一个域名再试，或检查内核是否在运行。" />
        ) : (
          <ol className="explain-list">
            {explainSteps.map((step, index) => (
              <li key={step.key} className="explain-step" data-action={step.action}>
                <span className="explain-step-index mono">{String(index + 1).padStart(2, "0")}</span>
                <div className="explain-step-body">
                  <span className="explain-step-title">{step.title}</span>
                  <span className="explain-step-sub mono">
                    {step.outbound} → {step.exit}
                  </span>
                </div>
                {/* 左侧已经写了「出口 → 域名」，右侧只留结论；全文放 title，别把卡片撑宽 */}
                <span className="pill pill-accent explain-verdict" title={step.verdict}>
                  {/* 结论只留短词：完整 verdict 放进 title，否则会撑出卡片右缘 */}
                  {step.action === "proxy" ? "走代理" : step.action === "direct" ? "直连" : "默认"}
                </span>
              </li>
            ))}
          </ol>
        )}
      </Card>

      <div className="grid-2">
        {(["proxy", "direct"] as const).map((kind) => {
          const domains = kind === "proxy" ? (route?.proxy_domains ?? []) : (route?.direct_domains ?? []);
          const draft = kind === "proxy" ? proxyDraft : directDraft;
          const setDraft = kind === "proxy" ? setProxyDraft : setDirectDraft;
          return (
            <Card
              key={kind}
              title={`强制${KIND_LABEL[kind]}`}
              subtitle={`${domains.length} 个域名`}
              action={
                <Toolbar>
                  <ToolbarSpacer />
                  <button
                    type="button"
                    className="btn btn-sm btn-ghost"
                    disabled={domains.length === 0 || busy != null}
                    onClick={() => setClearing(kind)}
                  >
                    <Trash2 aria-hidden="true" />
                    清空
                  </button>
                </Toolbar>
              }
            >
              {status === "loading" && !route ? (
                <Skeleton rows={3} />
              ) : domains.length === 0 ? (
                <EmptyState
                  icon={Globe}
                  title={`还没有强制${KIND_LABEL[kind]}域名`}
                  description={
                    kind === "proxy" ? "加入后这些域名始终走代理出口。" : "加入后这些域名始终直连，不经过代理。"
                  }
                />
              ) : (
                <div className="rule-list">
                  {domains.map((item) => (
                    <RuleCard
                      key={item}
                      domain={item}
                      kind={kind}
                      busy={busy != null}
                      onRemove={() => void mutate(kind, "remove", [item])}
                    />
                  ))}
                </div>
              )}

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
            </Card>
          );
        })}
      </div>

      <Modal
        open={clearing != null}
        onClose={() => setClearing(null)}
        title="清空域名列表"
        subtitle={clearing ? `将移除全部强制${KIND_LABEL[clearing]}域名，此操作不可撤销。` : undefined}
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
          清空后这些域名会回到默认分流逻辑（按规则集与 geoip 判断）。
          {clearing ? ` 当前共有 ${clearing === "proxy" ? totals.proxy : totals.direct} 个域名。` : ""}
        </p>
      </Modal>
    </div>
  );
}
