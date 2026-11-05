// 侧栏 v0.4：两组导航（28px 行）+ 底部运行状态。去掉装饰，只保留分组与计数。
import { Activity, Cable, LayoutDashboard, ScrollText, Server, Settings, ShieldCheck } from "lucide-react";
import type { LucideIcon } from "lucide-react";
import type { PageId } from "@/lib/types";
import { useDataStore } from "@/stores/data";
import { useUiStore } from "@/stores/ui";
import { StatusDot } from "@/components/primitives";

interface NavItem {
  id: PageId;
  label: string;
  icon: LucideIcon;
  count?: number;
}

const MONITOR: Array<Omit<NavItem, "count">> = [
  { id: "overview", label: "概览", icon: LayoutDashboard },
  { id: "nodes", label: "节点", icon: Server },
  { id: "connections", label: "连接", icon: Cable },
  { id: "traffic", label: "流量", icon: Activity },
];

const CONFIG: Array<Omit<NavItem, "count">> = [
  { id: "rules", label: "分流规则", icon: ShieldCheck },
  { id: "logs", label: "日志", icon: ScrollText },
];

export function Sidebar() {
  const page = useUiStore((state) => state.page);
  const navigate = useUiStore((state) => state.navigate);
  const connections = useDataStore((state) => state.connections?.connections.length ?? 0);
  const errorCount = useDataStore((state) => state.logs.filter((entry) => entry.level === "ERROR").length);
  const boot = useDataStore((state) => state.boot);
  const snapshot = useDataStore((state) => state.snapshot);

  const running = snapshot?.running ?? false;
  const helperOk = snapshot?.helper.installed ?? boot?.helper.installed ?? false;
  const version = boot?.version ?? snapshot?.version ?? "";
  const coreVersion = boot?.core_version ?? snapshot?.core_version ?? "";
  const counts: Partial<Record<PageId, number>> = {
    connections: connections || undefined,
    logs: errorCount || undefined,
  };

  const renderItem = (item: Omit<NavItem, "count">) => {
    const active = page === item.id;
    const count = counts[item.id];
    return (
      <button
        key={item.id}
        type="button"
        className="nav-item"
        data-active={active ? "true" : undefined}
        aria-current={active ? "page" : undefined}
        onClick={() => navigate(item.id)}
      >
        <item.icon aria-hidden="true" />
        <span className="truncate">{item.label}</span>
        {count != null && <span className="nav-count">{count}</span>}
      </button>
    );
  };

  return (
    <aside className="sidebar">
      <nav className="nav-group" aria-label="监控">
        <div className="nav-label">监控</div>
        {MONITOR.map(renderItem)}
      </nav>

      <nav className="nav-group" aria-label="配置">
        <div className="nav-label">配置</div>
        {CONFIG.map(renderItem)}
      </nav>

      <div className="sidebar-spacer" />

      <div className="sidebar-foot">
        <div className="sidebar-status">
          <StatusDot tone={running ? "ok" : "muted"} size="sm" />
          <span className="sidebar-status-text">{running ? "内核运行中" : "内核未运行"}</span>
        </div>
        <div className="sidebar-status">
          <StatusDot tone={helperOk ? "ok" : "muted"} size="sm" />
          <span className="sidebar-status-text">{helperOk ? "特权助手就绪" : "特权助手未安装"}</span>
        </div>
        <div className="sidebar-ver" title={`内核 ${coreVersion || "未知"}`}>
          {version ? `v${version}` : ""}
          {coreVersion ? ` · 内核 ${coreVersion}` : ""}
        </div>
      </div>

      <div className="sidebar-settings">
        <nav aria-label="系统">{renderItem({ id: "settings", label: "设置", icon: Settings })}</nav>
      </div>
    </aside>
  );
}
