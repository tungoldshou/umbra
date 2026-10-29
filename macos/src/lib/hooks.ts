// 通用 hooks：后端事件订阅、轮询、尺寸测量、动效偏好。
// 约定：所有订阅/定时器都在 useEffect 的 cleanup 里释放，切页不残留。
import { useEffect, useRef, useState } from "react";
import { useReducedMotion as useFramerReducedMotion } from "framer-motion";
import { backend } from "./backend";
import type { BackendEvent } from "./types";
import { useUiStore } from "@/stores/ui";

/**
 * 订阅一个后端事件。handler 变化不会重新订阅（用 ref 转发），
 * 因此调用方可以放心传内联函数，避免反复 listen/unlisten。
 */
export function useBackendEvent(event: BackendEvent, handler: (payload: unknown) => void): void {
  const ref = useRef(handler);
  useEffect(() => {
    ref.current = handler;
  }, [handler]);

  useEffect(() => {
    let off: (() => void) | null = null;
    let cancelled = false;
    backend
      .on(event, (payload) => ref.current(payload))
      .then((fn) => {
        if (cancelled) fn();
        else off = fn;
      })
      .catch(() => {
        // 事件通道不可用时静默降级（页面仍有轮询兜底）
      });
    return () => {
      cancelled = true;
      off?.();
      off = null;
    };
  }, [event]);
}

/** 同时订阅多个事件，返回聚合的退订函数（含异步竞态处理）。 */
export function subscribeAll(entries: Array<[BackendEvent, (payload: unknown) => void]>): () => void {
  let cancelled = false;
  const offs: Array<() => void> = [];
  for (const [event, handler] of entries) {
    backend
      .on(event, handler)
      .then((off) => {
        if (cancelled) off();
        else offs.push(off);
      })
      .catch(() => {});
  }
  return () => {
    cancelled = true;
    offs.splice(0).forEach((off) => off());
  };
}

/** 固定间隔轮询；enabled=false 或页面卸载时立即停止。 */
export function usePolling(fn: () => void | Promise<void>, intervalMs: number, enabled = true): void {
  const ref = useRef(fn);
  useEffect(() => {
    ref.current = fn;
  }, [fn]);

  useEffect(() => {
    if (!enabled || intervalMs <= 0) return;
    let stopped = false;
    const tick = () => {
      if (stopped) return;
      void ref.current();
    };
    const id = window.setInterval(tick, intervalMs);
    return () => {
      stopped = true;
      window.clearInterval(id);
    };
  }, [enabled, intervalMs]);
}

/** 监听元素尺寸（图表需要真实像素宽度才能画出清晰坐标）。 */
export function useMeasure<T extends HTMLElement>(): [React.RefObject<T | null>, { width: number; height: number }] {
  const ref = useRef<T | null>(null);
  const [size, setSize] = useState({ width: 0, height: 0 });

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const apply = (width: number, height: number) => {
      setSize((prev) =>
        Math.abs(prev.width - width) < 0.5 && Math.abs(prev.height - height) < 0.5 ? prev : { width, height },
      );
    };
    apply(el.clientWidth, el.clientHeight);
    if (typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver((entries) => {
      const box = entries[0]?.contentRect;
      if (box) apply(box.width, box.height);
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  return [ref, size];
}

/** 是否减少动效：设置项 reduce_motion 或系统 prefers-reduced-motion。 */
export function useMotionReduced(): boolean {
  const setting = useUiStore((s) => s.reduceMotion);
  const media = useFramerReducedMotion();
  return Boolean(setting || media);
}

/** 每 ms 触发一次重渲染（只用于「N 秒前」这类相对时间文案）。 */
export function useNow(intervalMs = 1000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const id = window.setInterval(() => setNow(Date.now()), intervalMs);
    return () => window.clearInterval(id);
  }, [intervalMs]);
  return now;
}

/** 复制文本到剪贴板，返回是否成功（Tauri 与浏览器都走 navigator.clipboard）。 */
export async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    return false;
  }
}
