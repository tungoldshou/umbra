// 顶栏：品牌 + 运行状态 + 当前出口 + 主题切换 + 更多菜单。
// 整条是窗口拖拽区，交互元素加 .no-drag。
import { useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react";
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
  const menuBtnRef = useRef<HTMLButtonElement | null>(null);
  const menuPopRef = useRef<HTMLDivElement | null>(null);

  // 菜单打开后焦点进第一项；关掉时焦点回到触发按钮，键盘用户不会丢位置。
  const closeMenu = () => {
    setMenuOpen(false);
    menuBtnRef.current?.focus();
  };

  useEffect(() => {
    if (!menuOpen) return;
    menuPopRef.current?.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
    const onDown = (event: MouseEvent) => {
      if (!menuRef.current?.contains(event.target as Node)) setMenuOpen(false);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      // 焦点在菜单里时由菜单自己的 onKeyDown 处理（要把焦点还给按钮）
      if (menuPopRef.current?.contains(event.target as Node)) return;
      setMenuOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [menuOpen]);

  const onMenuKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    const items = Array.from(menuPopRef.current?.querySelectorAll<HTMLElement>('[role="menuitem"]') ?? []);
    if (items.length === 0) return;
    const index = items.indexOf(document.activeElement as HTMLElement);
    const focusAt = (next: number) => {
      event.preventDefault();
      items[(next + items.length) % items.length]?.focus();
    };
    switch (event.key) {
      case "ArrowDown":
        focusAt(index + 1);
        break;
      case "ArrowUp":
        focusAt(index - 1);
        break;
      case "Home":
        focusAt(0);
        break;
      case "End":
        focusAt(items.length - 1);
        break;
      case "Escape":
        event.preventDefault();
        closeMenu();
        break;
      case "Tab":
        // 菜单项不是文档流里的完整 Tab 序列，移出菜单就收起
        setMenuOpen(false);
        break;
      default:
        break;
    }
  };

  const running = snapshot?.running ?? false;
  const activeNode = nodes?.nodes.find((node) => node.name === nodes.active) ?? null;
  const activeDelay = nodes?.active ? (delays[nodes.active] ?? null) : null;

  const toggleTheme = () => {
    const next = resolvedTheme === "dark" ? "light" : "dark";
    setThemeMode(next);
    void saveSettings({ theme: next });
  };

  const handleCheckUpdate = async () => {
    closeMenu();
    try {
      const info = await backend.checkUpdate();
      if (info.up_to_date) toastOk("已是最新版本", `当前 v${info.current}`);
      else toastInfo("发现新版本", `${info.current} → ${info.latest ?? "未知"}`);
    } catch (error) {
      toastError(error, "检查更新失败");
    }
  };

  const handleOpenLogs = async () => {
    closeMenu();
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
            ref={menuBtnRef}
            type="button"
            className="btn btn-icon btn-ghost"
            aria-label="更多"
            aria-haspopup="menu"
            aria-expanded={menuOpen}
            data-active={menuOpen ? "true" : undefined}
            onClick={() => setMenuOpen((open) => !open)}
            onKeyDown={(event) => {
              // 只接 ArrowDown：Enter/Space 走原生 click，重复处理会开关两次
              if (event.key === "ArrowDown" && !menuOpen) {
                event.preventDefault();
                setMenuOpen(true);
              }
            }}
          >
            <MoreHorizontal aria-hidden="true" />
          </button>
          {menuOpen && (
            <div ref={menuPopRef} className="menu topbar-menu-pop" role="menu" onKeyDown={onMenuKeyDown}>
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
                  closeMenu();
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
                  closeMenu();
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
