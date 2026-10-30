// 窗口级动作。浏览器 mock 下全部是安全空操作。
import type { PageId } from "./types";
import { backend, IS_TAURI } from "./backend";

export async function hideCurrentWindow(): Promise<void> {
  if (!IS_TAURI) return;
  try {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    await getCurrentWindow().hide();
  } catch {
    // 窗口已销毁或权限不足时忽略
  }
}

/** 打开主窗口；带 `page` 时顺带把主窗口切到那一页（跨窗口改 hash 只在后端做）。 */
export async function openMainWindow(page?: PageId): Promise<void> {
  try {
    await backend.openMainWindow(page);
  } catch {
    // 忽略：主窗口可能已在前台
  }
}

export async function quitApp(): Promise<void> {
  try {
    await backend.quit();
  } catch {
    // 忽略
  }
}

/** 解析当前窗口类型：panel（菜单栏面板）或 main。 */
export async function detectWindowKind(): Promise<"panel" | "main"> {
  const { hash, search } = window.location;
  if (hash.includes("panel") || search.includes("panel")) return "panel";
  if (!IS_TAURI) return "main";
  try {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    return getCurrentWindow().label === "panel" ? "panel" : "main";
  } catch {
    return "main";
  }
}

export function initialWindowKind(): "panel" | "main" | "pending" {
  const { hash, search } = window.location;
  if (hash.includes("panel") || search.includes("panel")) return "panel";
  return IS_TAURI ? "pending" : "main";
}
