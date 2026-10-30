// 顶栏：品牌 + 运行状态 + 当前出口 + 主题切换 + 更多菜单。
// 整条是窗口拖拽区，交互元素加 .no-drag。
import { useEffect, useRef, useState } from "react";
import {
  CheckCircle2,
  FolderOpen,
  Info,
  Moon,
  MoreHorizontal,
  Power,
  RefreshCw,
  Server,
  Sun,
} from "lucide-react";
import { backend } from "@/lib/backend";
import { toastError, toastInfo, toastOk } from "@/lib/errors";
import { quitApp } from "@/lib/window";
import { useDataStore } from "@/stores/data";
import { useUiStore } from "@/stores/ui";
import { DelayPill } from "./primitives";

export function TopBar() {
  const snapshot = useDataStore((state) => state.snapshot);
  const nodes = useDataStore((state) => state.nodes);
  const delays = useDataStore((state) => state.delays);
  const saveSettings = useDataStore((state) => state.saveSettings);

  const themeMode = useUiStore((state) => state.themeMode);
  const resolvedTheme = useUiStore((state) => state.resolvedTheme);
  const setThemeMode = useUiStore((state) => state.setThemeMode);
  const navigate = useUiStore((state) => state.navigate);

  const [menuOpen, setMenuOpen] = useState(false);
  const menuRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!menuOpen) return;
    const onDown = (event: MouseEvent) => {
      if (!menuRef.current?.contains(event.target as Node)) setMenuOpen(false);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setMenuOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [menuOpen]);

  const running = snapshot?.running ?? false;
  const activeNode = nodes?.nodes.find((node) => node.name === nodes.active) ?? null;
  const activeDelay = nodes?.active ? (delays[nodes.active] ?? null) : null;

  const toggleTheme = () => {
    const next = resolvedTheme === "dark" ? "light" : "dark";
    setThemeMode(next);
    void saveSettings({ theme: next });
  };

  const handleCheckUpdate = async () => {
    setMenuOpen(false);
    try {
      const info = await backend.checkUpdate();
      if (info.up_to_date) toastOk("已是最新版本", `当前 v${info.current}`);
      else toastInfo("发现新版本", `${info.current} → ${info.latest ?? "未知"}`);
    } catch (error) {
      toastError(error, "检查更新失败");
    }
  };

  const handleOpenLogs = async () => {
    setMenuOpen(false);
    try {
      await backend.openLogFolder();
    } catch (error) {
      toastError(error, "无法打开日志目录");
    }
  };

  return (
    <header className="topbar app-topbar drag">
      <div className="brand no-drag">
        <span className="brand-mark">
          <svg viewBox="0 0 16 16" aria-hidden="true">
            <path
              d="M8 1.6 13.4 4.4v7.2L8 14.4 2.6 11.6V4.4L8 1.6Z"
              fill="none"
              stroke="var(--accent)"
              strokeWidth="1.2"
              strokeLinejoin="round"
            />
            <circle cx="8" cy="8" r="2.1" fill="var(--accent-2)" />
          </svg>
        </span>
        <span className="brand-name">ProxyCtl</span>
        {snapshot && <span className="brand-ver">v{snapshot.version}</span>}
      </div>

      <div className="topbar-sep" />

      <span className={running ? "pill pill-ok no-drag" : "pill pill-muted no-drag"}>
        <span className={running ? "dot dot-live" : "dot"} />
        {running ? "运行中" : "已停止"}
      </span>

      {activeNode && (
        <span
          className="pill pill-accent pill-truncate no-drag"
          title={`${activeNode.name} · ${activeNode.type} · ${activeNode.server}:${activeNode.port}`}
        >
          <Server aria-hidden="true" />
          {/* 节点名可长可短：超宽时在胶囊内省略，避免把右侧动作挤出顶栏 */}
          <span className="truncate">{activeNode.name}</span>
        </span>
      )}

      {activeDelay != null && <DelayPill delay={activeDelay} title="当前节点延迟" />}

      {snapshot?.tun_enabled && (
        <span className="pill pill-muted no-drag" title={snapshot.tun_iface ?? undefined}>
          TUN {snapshot.tun_iface ?? ""}
        </span>
      )}

      <div className="topbar-actions no-drag">
        <button
          type="button"
          className="btn btn-icon btn-ghost"
          aria-label={resolvedTheme === "dark" ? "切换到浅色" : "切换到深色"}
          title={resolvedTheme === "dark" ? "切换到浅色" : "切换到深色"}
          onClick={toggleTheme}
        >
          {resolvedTheme === "dark" ? <Moon aria-hidden="true" /> : <Sun aria-hidden="true" />}
        </button>

        <div className="topbar-menu" ref={menuRef}>
          <button
            type="button"
            className="btn btn-icon btn-ghost"
            aria-label="更多"
            aria-haspopup="menu"
            aria-expanded={menuOpen}
            data-active={menuOpen ? "true" : undefined}
            onClick={() => setMenuOpen((open) => !open)}
          >
            <MoreHorizontal aria-hidden="true" />
          </button>
          {menuOpen && (
            <div className="menu topbar-menu-pop" role="menu">
              <button type="button" className="menu-item" role="menuitem" onClick={handleOpenLogs}>
                <FolderOpen aria-hidden="true" />
                打开日志目录
              </button>
              <button type="button" className="menu-item" role="menuitem" onClick={handleCheckUpdate}>
                <RefreshCw aria-hidden="true" />
                检查更新
              </button>
              <button
                type="button"
                className="menu-item"
                role="menuitem"
                onClick={() => {
                  setMenuOpen(false);
                  navigate("settings");
                }}
              >
                <Info aria-hidden="true" />
                关于与设置
              </button>
              <div className="menu-sep" />
              <button
                type="button"
                className="menu-item"
                role="menuitem"
                onClick={() => {
                  setMenuOpen(false);
                  void quitApp();
                }}
              >
                <Power aria-hidden="true" />
                退出 ProxyCtl
              </button>
            </div>
          )}
        </div>
      </div>

      {themeMode === "system" && (
        <span className="topbar-theme-hint" title="跟随系统外观">
          <CheckCircle2 aria-hidden="true" />
        </span>
      )}
    </header>
  );
}
