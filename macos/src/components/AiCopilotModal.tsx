// AI 分流助手（⌘K）：自然语言分流排障、规则修改与一键执行安全动作。
// 遵循 v0.4 近单色设计：纯色底、1px 发丝线、单蓝强调，无装饰渐变。
import { useEffect, useRef, useState } from "react";
import { Check, CornerDownLeft, Loader2, Sparkles, X } from "lucide-react";
import { backend } from "@/lib/backend";
import { toastError, toastOk } from "@/lib/errors";
import type { AskAction, AskResult } from "@/lib/types";
import { useDataStore } from "@/stores/data";

interface Props {
  open: boolean;
  onClose: () => void;
}

const EXAMPLES = [
  "为什么最近打开网页很慢？帮我排查",
  "查一下 icloud.com 和 api.openai.com 走哪条规则",
  "把 github.com 加入代理",
  "切换到全局模式",
];

export function AiCopilotModal({ open, onClose }: Props) {
  const switchNode = useDataStore((s) => s.switchNode);
  const setMode = useDataStore((s) => s.setMode);
  const loadSnapshot = useDataStore((s) => s.loadSnapshot);

  const [query, setQuery] = useState("");
  const [loading, setLoading] = useState(false);
  const [result, setResult] = useState<AskResult | null>(null);
  const [applied, setApplied] = useState<Record<string, boolean>>({});
  const [runningKey, setRunningKey] = useState<string | null>(null);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!open) return;
    const t = setTimeout(() => inputRef.current?.focus(), 40);
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => {
      clearTimeout(t);
      window.removeEventListener("keydown", onKey);
    };
  }, [open, onClose]);

  if (!open) return null;

  async function submit(text?: string) {
    const q = (text ?? query).trim();
    if (!q || loading) return;
    if (text) setQuery(text);
    setLoading(true);
    setApplied({});
    try {
      const res = await backend.askAi(q);
      setResult(res);
    } catch (error) {
      toastError(error, "AI 助手查询失败");
    } finally {
      setLoading(false);
    }
  }

  async function runAction(action: AskAction, idx: number) {
    const key = `${action.type}:${action.target}:${idx}`;
    if (runningKey) return;
    setRunningKey(key);
    try {
      if (action.type === "allow") {
        await backend.setRoute("proxy", "add", [action.target]);
        toastOk(`已加入强制代理：${action.target}`);
      } else if (action.type === "deny") {
        await backend.setRoute("direct", "add", [action.target]);
        toastOk(`已加入强制直连：${action.target}`);
      } else if (action.type === "ai_domain") {
        await backend.setRoute("ai", "add", [action.target]);
        toastOk(`已加入 AI 分组：${action.target}`);
      } else if (action.type === "switch") {
        await switchNode(action.target, "proxy");
      } else if (action.type === "switch_ai") {
        await switchNode(action.target, "ai");
      } else if (action.type === "mode") {
        const m = action.target === "Global" || action.target === "Direct" ? action.target : "Rule";
        await setMode(m);
      } else {
        toastError({ code: "unsupported", message: `暂不支持直接执行：${action.type}`, hint: null });
        return;
      }
      setApplied((prev) => ({ ...prev, [key]: true }));
      void loadSnapshot();
    } catch (error) {
      toastError(error, "执行动作失败");
    } finally {
      setRunningKey(null);
    }
  }

  return (
    <div
      className="modal-backdrop"
      role="presentation"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="modal"
        role="dialog"
        aria-modal="true"
        aria-label="AI 分流助手"
        style={{ width: 560, maxWidth: "calc(100vw - 32px)" }}
      >
        <div className="modal-hd">
          <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
            <Sparkles aria-hidden="true" style={{ width: 14, height: 14, color: "var(--accent)" }} />
            <span className="modal-title">AI 分流与排障助手</span>
            <span className="chip" style={{ fontSize: 10.5 }}>
              {result?.used_llm ? "LLM 增强" : "本地引擎"}
            </span>
          </div>
          <button type="button" className="btn btn-icon btn-ghost" aria-label="关闭" onClick={onClose}>
            <X aria-hidden="true" />
          </button>
        </div>

        <div className="modal-body" style={{ display: "flex", flexDirection: "column", gap: 10 }}>
          <div style={{ display: "flex", gap: 6 }}>
            <div className="input-group" style={{ flex: 1 }}>
              <input
                ref={inputRef}
                className="input"
                type="text"
                placeholder="输入问题或指令，例如「为什么 icloud.com 走代理」「把 foo.cn 直连」"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter") void submit();
                }}
              />
            </div>
            <button
              type="button"
              className="btn btn-primary"
              disabled={loading || !query.trim()}
              onClick={() => void submit()}
            >
              {loading ? <Loader2 className="spin" aria-hidden="true" /> : <CornerDownLeft aria-hidden="true" />}
              {loading ? "分析中…" : "发送"}
            </button>
          </div>

          {!result && !loading && (
            <div style={{ display: "flex", flexWrap: "wrap", gap: 6 }}>
              {EXAMPLES.map((ex) => (
                <button key={ex} type="button" className="btn btn-sm btn-ghost" onClick={() => void submit(ex)}>
                  {ex}
                </button>
              ))}
            </div>
          )}

          {result && (
            <div
              style={{
                padding: "10px 12px",
                background: "var(--surface-2)",
                border: "1px solid var(--line-soft)",
                borderRadius: "var(--radius-md)",
                fontSize: 12,
                lineHeight: "19px",
                color: "var(--text)",
                whiteSpace: "pre-wrap",
                maxHeight: 240,
                overflowY: "auto",
              }}
            >
              {result.answer}
              {result.llm_error ? (
                <div style={{ marginTop: 8, fontSize: 11, color: "var(--text-3)" }}>
                  注：外部 LLM 暂不可用（{result.llm_error}），已回退到本地实测引擎。
                </div>
              ) : null}
            </div>
          )}

          {result && result.actions.length > 0 && (
            <div style={{ display: "flex", flexDirection: "column", gap: 6 }}>
              <div style={{ fontSize: 11, color: "var(--text-3)" }}>可执行建议（点击即热生效）：</div>
              {result.actions.map((act, idx) => {
                const key = `${act.type}:${act.target}:${idx}`;
                const done = Boolean(applied[key]);
                return (
                  <div
                    key={key}
                    style={{
                      display: "flex",
                      alignItems: "center",
                      justifyContent: "space-between",
                      gap: 10,
                      padding: "7px 10px",
                      background: "var(--surface-2)",
                      border: "1px solid var(--line-soft)",
                      borderRadius: "var(--radius-md)",
                    }}
                  >
                    <div style={{ minWidth: 0 }}>
                      <div style={{ fontSize: 12, fontWeight: 500, color: "var(--text)" }}>{act.label}</div>
                      {act.reason && (
                        <div style={{ fontSize: 11, color: "var(--text-3)", marginTop: 2 }}>{act.reason}</div>
                      )}
                    </div>
                    <button
                      type="button"
                      className={done ? "btn btn-sm btn-ghost" : "btn btn-sm btn-primary"}
                      disabled={done || runningKey != null}
                      onClick={() => void runAction(act, idx)}
                    >
                      {done ? (
                        <>
                          <Check aria-hidden="true" />
                          已执行
                        </>
                      ) : runningKey === key ? (
                        "执行中…"
                      ) : (
                        "一键执行"
                      )}
                    </button>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
