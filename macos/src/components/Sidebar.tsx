// 侧栏：品牌 + 分组导航 + 底部运行状态。导航只改 hash，不直接改页面状态。
import {
  Activity,
  Cable,
  LayoutDashboard,
  ScrollText,
  Server,
  Settings as SettingsIcon,
  ShieldCheck,
  type LucideIcon,
} from "lucide-react";
import type { PageId } from "@/lib/types";
import { useDataStore } from "@/stores/data";
import { useUiStore } from "@/stores/ui";

interface NavEntry {
  page: PageId;
  label: string;
  icon: LucideIcon;
}

const NAV_MONITOR: NavEntry[] = [
  { page: "overview", label: "概览", icon: LayoutDashboard },
  { page: "nodes", label: "节点", icon: Server },
  { page: "connections", label: "连接", icon: Cable },
  { page: "traffic", label: "流量", icon: Activity },
];

const NAV_CONFIG: NavEntry[] = [
  { page: "rules", label: "分流规则", icon: ShieldCheck },
  { page: "logs", label: "日志", icon: ScrollText },
];

export function Sidebar() {
  const page = useUiStore((state) => state.page);
  const navigate = useUiStore((state) => state.navigate);

  const connections = useDataStore((state) => state.connections?.connections.length ?? 0);
  const errorCount = useDataStore((state) => state.logs.filter((entry) => entry.level === "ERROR").length);
  const boot = useDataStore((state) => state.boot);
  const snapshot = useDataStore((state) => state.snapshot);

  const counts: Partial<Record<PageId, number>> = {
    connections,
    logs: errorCount,
  };

  const helperOk = snapshot?.helper.installed ?? boot?.helper.installed ?? false;
  const running = snapshot?.running ?? false;

  const renderItem = (entry: NavEntry) => {
    const Icon = entry.icon;
    const count = counts[entry.page];
    return (
      <button
        key={entry.page}
        type="button"
        className="nav-item"
        data-active={page === entry.page ? "true" : undefined}
        aria-current={page === entry.page ? "page" : undefined}
        onClick={() => navigate(entry.page)}
      >
        <Icon aria-hidden="true" />
        <span>{entry.label}</span>
        {count != null && count > 0 && <span className="nav-count">{count}</span>}
      </button>
    );
  };

  return (
    <aside className="sidebar">
      <nav className="nav-group" aria-label="监控">
        <div className="nav-label">监控</div>
        {NAV_MONITOR.map(renderItem)}
      </nav>

      <nav className="nav-group" aria-label="配置">
        <div className="nav-label">配置</div>
        {NAV_CONFIG.map(renderItem)}
      </nav>

      <div className="sidebar-spacer" />

      <div className="sidebar-foot">
        <div className="sidebar-status">
          <span className="node-dot" data-live={running ? "true" : undefined} data-tone={running ? "ok" : "muted"} />
          <span className="sidebar-status-text">{running ? "内核运行中" : "内核已停止"}</span>
        </div>
        <div className="sidebar-status">
          <span className="node-dot" data-tone={helperOk ? "ok" : "muted"} />
          <span className="sidebar-status-text">{helperOk ? "特权助手就绪" : "特权助手未安装"}</span>
        </div>
        <div className="sidebar-ver mono">
          {boot ? `v${boot.version} · 内核 ${boot.core_version}` : "读取版本…"}
        </div>
      </div>

      <nav aria-label="系统">
        <button
          type="button"
          className="nav-item"
          data-active={page === "settings" ? "true" : undefined}
          aria-current={page === "settings" ? "page" : undefined}
          onClick={() => navigate("settings")}
        >
          <SettingsIcon aria-hidden="true" />
          <span>设置</span>
        </button>
      </nav>
    </aside>
  );
}
