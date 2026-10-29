// UI 状态：当前页（hash 路由）、主题、各页搜索/过滤条件、动效偏好。
// 只放「跨页共享或需要记住」的状态；一次性的展开态留在页面组件里。
import { create } from "zustand";
import type { PageId, ThemeMode } from "@/lib/types";

export const PAGES: PageId[] = [
  "overview",
  "nodes",
  "connections",
  "traffic",
  "rules",
  "logs",
  "settings",
];

export type NodeSort = "default" | "delay" | "name" | "type";
export type NodeFilter = "all" | "enabled" | "disabled";
export type ConnNetwork = "all" | "tcp" | "udp";
export type ConnRoute = "all" | "proxy" | "direct";
export type LogLevelFilter = "all" | "INFO" | "WARN" | "ERROR" | "DEBUG";
export type TrafficRange = 1 | 6 | 24;

function pageFromHash(): PageId {
  const raw = window.location.hash.replace(/^#\/?/, "").split(/[?&]/)[0];
  return PAGES.includes(raw as PageId) ? (raw as PageId) : "overview";
}

interface UiState {
  page: PageId;
  themeMode: ThemeMode;
  resolvedTheme: "dark" | "light";
  reduceMotion: boolean;

  nodesQuery: string;
  nodesSort: NodeSort;
  nodesFilter: NodeFilter;

  connQuery: string;
  connNetwork: ConnNetwork;
  connRoute: ConnRoute;

  logQuery: string;
  logLevel: LogLevelFilter;
  logPaused: boolean;

  trafficRange: TrafficRange;

  navigate: (page: PageId) => void;
  syncFromHash: () => void;
  setThemeMode: (mode: ThemeMode) => void;
  setResolvedTheme: (theme: "dark" | "light") => void;
  setReduceMotion: (value: boolean) => void;

  setNodesQuery: (value: string) => void;
  setNodesSort: (value: NodeSort) => void;
  setNodesFilter: (value: NodeFilter) => void;

  setConnQuery: (value: string) => void;
  setConnNetwork: (value: ConnNetwork) => void;
  setConnRoute: (value: ConnRoute) => void;

  setLogQuery: (value: string) => void;
  setLogLevel: (value: LogLevelFilter) => void;
  setLogPaused: (value: boolean) => void;

  setTrafficRange: (value: TrafficRange) => void;
}

export const useUiStore = create<UiState>()((set) => ({
  page: pageFromHash(),
  themeMode: "dark",
  resolvedTheme: "dark",
  reduceMotion: false,

  nodesQuery: "",
  nodesSort: "default",
  nodesFilter: "all",

  connQuery: "",
  connNetwork: "all",
  connRoute: "all",

  logQuery: "",
  logLevel: "all",
  logPaused: false,

  trafficRange: 24,

  navigate: (page) => {
    if (pageFromHash() !== page || !window.location.hash) {
      window.location.hash = `#/${page}`;
    }
    set({ page });
  },
  syncFromHash: () => {
    const page = pageFromHash();
    if (page !== useUiStore.getState().page) set({ page });
  },
  setThemeMode: (themeMode) => set({ themeMode }),
  setResolvedTheme: (resolvedTheme) => set({ resolvedTheme }),
  setReduceMotion: (reduceMotion) => set({ reduceMotion }),

  setNodesQuery: (nodesQuery) => set({ nodesQuery }),
  setNodesSort: (nodesSort) => set({ nodesSort }),
  setNodesFilter: (nodesFilter) => set({ nodesFilter }),

  setConnQuery: (connQuery) => set({ connQuery }),
  setConnNetwork: (connNetwork) => set({ connNetwork }),
  setConnRoute: (connRoute) => set({ connRoute }),

  setLogQuery: (logQuery) => set({ logQuery }),
  setLogLevel: (logLevel) => set({ logLevel }),
  setLogPaused: (logPaused) => set({ logPaused }),

  setTrafficRange: (trafficRange) => set({ trafficRange }),
}));
