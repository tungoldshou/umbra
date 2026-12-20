// 顶栏 v0.4：品牌 + 一行状态摘要 + 主题 / 菜单。
// 设计：没有胶囊、没有渐变；状态只用圆点 + 文本，点击回概览。
import { useEffect, useRef, useState } from "react";
import { FolderOpen, Info, MoreHorizontal, Moon, Network, Power, RefreshCw, Sparkles, Sun } from "lucide-react";
import { backend } from "@/lib/backend";
import { toastError, toastInfo, toastOk } from "@/lib/errors";
import { quitApp } from "@/lib/window";
import { useDataStore } from "@/stores/data";
import { useUiStore } from "@/stores/ui";
import { DelayPill, IconButton, StatusDot } from "@/components/primitives";

export function TopBar({ onOpenAi }: { onOpenAi?: () => void }) {
  const snapshot = useDataStore((state) => state.snapshot);
  const boot = useDataStore((state) => state.boot);
  const nodes = useDataStore((state) => state.nodes);
  const delays = useDataStore((state) => state.delays);
  const saveSettings = useDataStore((state) => state.saveSettings);
  const themeMode = useUiStore((state) => state.themeMode);
  const resolvedTheme = useUiStore((state) => state.resolvedTheme);
  const setThemeMode = useUiStore((state) => state.setThemeMode);
  const navigate = useUiStore((state) => state.navigate);

  const [menuOpen, setMenuOpen] = useState(false);
  const menuRef = useRef<HTMLDivElement>(null);
  const menuBtnRef = useRef<HTMLButtonElement>(null);
  const menuPopRef = useRef<HTMLDivElement>(null);

  const running = snapshot?.running ?? false;
  const nodeList = nodes?.nodes ?? [];
  const activeName = nodes?.active ?? "";
  const activeNode = nodeList.find((node) => node.name === activeName) ?? null;
  const activeDelay = activeName ? (delays?.[activeName] ?? null) : null;
  const version = snapshot?.version ?? boot?.version ?? "";
  const tunLabel = snapshot?.tun_iface ?? "TUN";

  const closeMenu = (restoreFocus: boolean) => {
    setMenuOpen(false);
    if (restoreFocus) menuBtnRef.current?.focus();
  };

  useEffect(() => {
    if (!menuOpen) return;
    menuPopRef.current?.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
    const onPointerDown = (event: MouseEvent) => {
      if (!menuRef.current?.contains(event.target as Node)) setMenuOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        closeMenu(true);
      }
    };
    document.addEventListener("mousedown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("mousedown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [menuOpen]);

  const onMenuKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    const items = Array.from(menuPopRef.current?.querySelectorAll<HTMLElement>('[role="menuitem"]') ?? []);
    if (items.length === 0) return;
    const index = items.findIndex((item) => item === document.activeElement);
    if (event.key === "ArrowDown") {
      event.preventDefault();
      items[(index + 1) % items.length]?.focus();
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      items[(index - 1 + items.length) % items.length]?.focus();
    } else if (event.key === "Home") {
      event.preventDefault();
      items[0]?.focus();
    } else if (event.key === "End") {
      event.preventDefault();
      items[items.length - 1]?.focus();
    } else if (event.key === "Tab") {
      setMenuOpen(false);
    }
  };

  const toggleTheme = () => {
    const next = resolvedTheme === "dark" ? "light" : "dark";
    setThemeMode(next);
    void saveSettings({ theme: next });
  };

  const handleOpenLogs = () => {
    closeMenu(false);
    void backend.openLogFolder().catch((error) => toastError(error, "打不开日志目录"));
  };

  const handleCheckUpdate = async () => {
    closeMenu(false);
    try {
      const info = await backend.checkUpdate();
      if (info.up_to_date) toastOk("已是最新版本", `当前 v${info.current}`);
      else toastInfo("发现新版本", `v${info.current} → v${info.latest}`);
    } catch (error) {
      toastError(error, "检查更新失败");
    }
  };

  const handleOpenSettings = () => {
    closeMenu(false);
    navigate("settings");
  };

  const handleQuit = () => {
    closeMenu(false);
    void quitApp();
  };

  const themeLabel = themeMode === "system" ? "主题：跟随系统" : resolvedTheme === "dark" ? "切换到浅色主题" : "切换到深色主题";

  return (
    <header className="topbar app-topbar drag">
      <div className="brand no-drag">
        <span className="brand-mark" aria-hidden="true">
          <svg viewBox="0 0 16 16" fill="none">
            <path d="M8 1.4 13.7 4.7v6.6L8 14.6 2.3 11.3V4.7L8 1.4Z" stroke="currentColor" strokeWidth="1.2" />
            <circle cx="8" cy="8" r="1.6" fill="currentColor" />
          </svg>
        </span>
        <span className="brand-name">ProxyCtl</span>
        {version && <span className="brand-ver">v{version}</span>}
      </div>

      <span className="topbar-sep" aria-hidden="true" />

      <button
        type="button"
        className="topbar-status no-drag"
        onClick={() => navigate("overview")}
        title="回到概览"
      >
        <StatusDot tone={running ? "ok" : "muted"} size="sm" />
        <span>{running ? "运行中" : "已停止"}</span>
        {activeNode && (
          <>
            <span className="hint" aria-hidden="true">
              ·
            </span>
            <span className="topbar-status-node">{activeNode.name}</span>
          </>
        )}
        {activeDelay != null && (
          <>
            <span className="hint" aria-hidden="true">
              ·
            </span>
            <DelayPill delay={activeDelay} title={`${activeNode?.name ?? ""} 延迟`} />
          </>
        )}
      </button>

      {snapshot?.tun_enabled && (
        <span className="topbar-meta no-drag" title={snapshot.tun_ready ? `TUN ${tunLabel} 已就绪` : `TUN ${tunLabel} 未就绪`}>
          <Network aria-hidden="true" />
          <span>{tunLabel}</span>
          {!snapshot.tun_ready && <span>未就绪</span>}
        </span>
      )}

      <span className="topbar-spacer" />

      <div className="topbar-actions no-drag">
        {onOpenAi && (
          <button
            type="button"
            className="btn btn-sm btn-ghost"
            onClick={onOpenAi}
            title="AI 分流与排障助手（⌘K）"
          >
            <Sparkles aria-hidden="true" />
            <span>AI 助手</span>
          </button>
        )}
        <IconButton icon={resolvedTheme === "dark" ? Sun : Moon} label={themeLabel} onClick={toggleTheme} />
        <div className="topbar-menu" ref={menuRef}>
          <button
            type="button"
            ref={menuBtnRef}
            className="btn btn-icon btn-ghost"
            aria-label="更多操作"
            aria-haspopup="menu"
            aria-expanded={menuOpen}
            data-active={menuOpen ? "true" : undefined}
            onClick={() => setMenuOpen((open) => !open)}
          >
            <MoreHorizontal aria-hidden="true" />
          </button>
          {menuOpen && (
            <div
              className="menu topbar-menu-pop"
              ref={menuPopRef}
              role="menu"
              aria-label="更多操作"
              onKeyDown={onMenuKeyDown}
            >
              <button type="button" className="menu-item" role="menuitem" tabIndex={-1} onClick={handleOpenLogs}>
                <FolderOpen aria-hidden="true" />
                打开日志目录
              </button>
              <button type="button" className="menu-item" role="menuitem" tabIndex={-1} onClick={() => void handleCheckUpdate()}>
                <RefreshCw aria-hidden="true" />
                检查更新
              </button>
              <button type="button" className="menu-item" role="menuitem" tabIndex={-1} onClick={handleOpenSettings}>
                <Info aria-hidden="true" />
                关于与设置
              </button>
              <div className="menu-sep" role="separator" />
              <button type="button" className="menu-item" role="menuitem" tabIndex={-1} data-danger="true" onClick={handleQuit}>
                <Power aria-hidden="true" />
                退出 ProxyCtl
              </button>
            </div>
          )}
        </div>
      </div>
    </header>
  );
}
