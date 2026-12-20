// 应用外壳：窗口类型判定、主题与动效同步、hash 路由、全局事件订阅。
// panel 窗口只渲染面板；主窗口渲染 TopBar + Sidebar + 当前页。
import { Component, useEffect, useMemo, useState, type ReactNode } from "react";
import { MotionConfig } from "framer-motion";
import { Toaster } from "sonner";
import { USE_MOCK } from "@/lib/backend";
import type { PageId, WakeOutcome } from "@/lib/types";
import { formatBytes } from "@/lib/format";
import { toastInfo, toastOk } from "@/lib/errors";
import { useBackendEvent } from "@/lib/hooks";
import { detectWindowKind, initialWindowKind } from "@/lib/window";
import { useDataStore } from "@/stores/data";
import { useUiStore } from "@/stores/ui";
import { Sidebar } from "@/components/Sidebar";
import { TopBar } from "@/components/TopBar";
import { AiCopilotModal } from "@/components/AiCopilotModal";
import { EmptyState } from "@/components/primitives";
import { OverviewPage } from "@/pages/Overview";
import { NodesPage } from "@/pages/Nodes";
import { ConnectionsPage } from "@/pages/Connections";
import { TrafficPage } from "@/pages/Traffic";
import { RulesPage } from "@/pages/Rules";
import { LogsPage } from "@/pages/Logs";
import { SettingsPage } from "@/pages/Settings";
import { Panel } from "@/pages/Panel";

const PAGES: Record<PageId, () => ReactNode> = {
  overview: OverviewPage,
  nodes: NodesPage,
  connections: ConnectionsPage,
  traffic: TrafficPage,
  rules: RulesPage,
  logs: LogsPage,
  settings: SettingsPage,
};

const PAGE_LABEL: Record<PageId, string> = {
  overview: "概览",
  nodes: "节点",
  connections: "连接",
  traffic: "流量",
  rules: "分流规则",
  logs: "日志",
  settings: "设置",
};

interface BoundaryState {
  error: Error | null;
}

/** 页面级错误边界：单个页面崩溃不影响外壳与导航。 */
class PageBoundary extends Component<{ children: ReactNode; page: PageId }, BoundaryState> {
  state: BoundaryState = { error: null };

  static getDerivedStateFromError(error: Error): BoundaryState {
    return { error };
  }

  componentDidUpdate(prev: { page: PageId }): void {
    if (prev.page !== this.props.page && this.state.error) this.setState({ error: null });
  }

  render(): ReactNode {
    if (this.state.error) {
      return (
        <EmptyState
          title="页面渲染出错"
          description={this.state.error.message}
          action={
            <button type="button" className="btn btn-sm" onClick={() => this.setState({ error: null })}>
              重试
            </button>
          }
        />
      );
    }
    return this.props.children;
  }
}

function useSystemTheme(): "dark" | "light" {
  const [system, setSystem] = useState<"dark" | "light">(() =>
    window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light",
  );

  useEffect(() => {
    const query = window.matchMedia("(prefers-color-scheme: dark)");
    const onChange = (event: MediaQueryListEvent) => setSystem(event.matches ? "dark" : "light");
    query.addEventListener("change", onChange);
    return () => query.removeEventListener("change", onChange);
  }, []);

  return system;
}

export default function App() {
  // Tauri 下窗口 label 只能异步读取：先给 pending，判定完再渲染，避免面板窗口闪一下主壳。
  const [kind, setKind] = useState<"panel" | "main" | "pending">(initialWindowKind());
  const [aiOpen, setAiOpen] = useState(false);
  const page = useUiStore((state) => state.page);
  const themeMode = useUiStore((state) => state.themeMode);
  const reduceMotion = useUiStore((state) => state.reduceMotion);
  const syncFromHash = useUiStore((state) => state.syncFromHash);
  const setResolvedTheme = useUiStore((state) => state.setResolvedTheme);

  const init = useDataStore((state) => state.init);
  const loadSnapshot = useDataStore((state) => state.loadSnapshot);
  const applySnapshot = useDataStore((state) => state.applySnapshot);
  const applyRates = useDataStore((state) => state.applyRates);
  const applyHelper = useDataStore((state) => state.applyHelper);
  // 读屏播报用：只在状态真的变了才更新 live region 文本（review3 #9）。
  const hasSnapshot = useDataStore((state) => state.snapshot != null);
  const running = useDataStore((state) => state.snapshot?.running ?? false);

  const systemTheme = useSystemTheme();
  const resolvedTheme = themeMode === "system" ? systemTheme : themeMode;

  // 全局事件：状态、速率、助手。页面级的 connections / logs 各自按需订阅。
  useBackendEvent("snapshot", applySnapshot);
  useBackendEvent("traffic", applyRates);
  useBackendEvent("helper", applyHelper);

  // 睡眠唤醒自愈（Rust power.rs）：默认只压日志、刷一帧，不重启内核。
  // 没动内核（skipped）或没有实际动作时就当无事发生——半夜 DarkWake 每几分钟一次，
  // 每次都弹提示会闹翻天。只有真的重启过（CLI --restart-if-unhealthy）或压过日志才说。
  useBackendEvent("power", (payload) => {
    const wake = payload as WakeOutcome | null;
    if (!wake) return;
    void loadSnapshot();
    if (wake.error) {
      toastInfo("从睡眠恢复时出了点小问题", wake.error);
      return;
    }
    if (wake.reloaded) {
      toastOk(
        "已从睡眠恢复",
        wake.trimmed > 0
          ? `内核已按健康检查自动重启，顺手压缩了 ${formatBytes(wake.trimmed)} 日志`
          : "内核已按健康检查自动重启",
      );
      return;
    }
    if (wake.trimmed > 0) {
      toastInfo("已从睡眠恢复", `压缩了 ${formatBytes(wake.trimmed)} 日志（内核没重启）`);
    }
  });

  useEffect(() => {
    if (kind !== "pending") return;
    let alive = true;
    void detectWindowKind().then((next) => {
      if (alive) setKind(next);
    });
    return () => {
      alive = false;
    };
  }, [kind]);

  useEffect(() => {
    void init();
  }, [init]);

  useEffect(() => {
    const onHashChange = () => syncFromHash();
    window.addEventListener("hashchange", onHashChange);
    if (!window.location.hash) window.history.replaceState(null, "", "#/overview");
    syncFromHash();
    return () => window.removeEventListener("hashchange", onHashChange);
  }, [syncFromHash]);

  useEffect(() => {
    document.documentElement.dataset.theme = resolvedTheme;
    setResolvedTheme(resolvedTheme);
  }, [resolvedTheme, setResolvedTheme]);

  useEffect(() => {
    document.documentElement.dataset.reduceMotion = reduceMotion ? "true" : "false";
  }, [reduceMotion]);

  useEffect(() => {
    document.documentElement.dataset.mock = USE_MOCK ? "true" : "false";
  }, []);

  useEffect(() => {
    if (kind === "panel") document.documentElement.dataset.panel = "true";
    else delete document.documentElement.dataset.panel;
  }, [kind]);

  useEffect(() => {
    if (kind !== "main") return;
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setAiOpen((v) => !v);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [kind]);

  const content = useMemo(() => {
    const Page = PAGES[page] ?? OverviewPage;
    return <Page />;
  }, [page]);

  if (kind === "pending") return <div className="app-splash" aria-hidden="true" />;

  if (kind === "panel") {
    return (
      <>
        <Panel />
        <Toaster theme={resolvedTheme} position="bottom-center" offset={12} gap={8} />
      </>
    );
  }

  return (
    <MotionConfig reducedMotion={reduceMotion ? "always" : "never"}>
      <div className="app-shell">
        {/* 全局状态播报：启动/停止是用户动作的直接结果，用 polite 播报一次即可。
            别给每秒刷新的延迟/速率也加 aria-live，否则读屏会被刷屏。 */}
        <div className="sr-only" role="status" aria-live="polite">
          {hasSnapshot ? (running ? "代理运行中" : "代理已停止") : ""}
        </div>
        <TopBar onOpenAi={() => setAiOpen(true)} />
        <div className="app-body">
          <Sidebar />
          <main
            className="page scroll"
            role="main"
            aria-label={PAGE_LABEL[page]}
            /* 可滚动区域必须可聚焦，键盘用户才能用方向键/PageDown 滚动内容 */
            tabIndex={0}
          >
            <PageBoundary page={page}>{content}</PageBoundary>
          </main>
        </div>
      </div>
      <AiCopilotModal open={aiOpen} onClose={() => setAiOpen(false)} />
      <Toaster theme={resolvedTheme} position="bottom-right" offset={16} gap={8} />
    </MotionConfig>
  );
}
