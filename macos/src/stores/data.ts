// 数据仓库：所有后端数据都在这里落地，页面只读 + 调动作。
// 事件推送（traffic/snapshot/helper）与页面轮询共用同一份状态，避免双份真相。
import { create } from "zustand";
import { toast } from "sonner";
import { backend, USE_MOCK } from "@/lib/backend";
import { PRIV, PRIV_LABEL, type PrivKey } from "@/lib/actions";
import { toAppError, toastError, toastOk } from "@/lib/errors";
import { useUiStore } from "./ui";
import type {
  Bootstrap,
  ConnectionsPayload,
  DelayMap,
  DoctorReport,
  HelperState,
  LogEntry,
  NodeList,
  Rates,
  Settings,
  Snapshot,
  TrafficSample,
} from "@/lib/types";

export type LoadStatus = "idle" | "loading" | "ready" | "error";

export interface RatePoint {
  up: number;
  down: number;
  at: number;
}

/** 速率历史保留 60 个采样点（约 60 秒），供面板/概览 sparkline 使用。 */
export const RATE_HISTORY_MAX = 60;
/** 日志尾部保留上限。 */
export const LOG_LIMIT = 1000;

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function toRate(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? value : 0;
}

interface DataState {
  boot: Bootstrap | null;
  bootStatus: LoadStatus;
  bootError: string | null;

  snapshot: Snapshot | null;
  snapshotStatus: LoadStatus;

  nodes: NodeList | null;
  nodesStatus: LoadStatus;
  delays: DelayMap;
  testing: boolean;

  rates: Rates;
  rateHistory: RatePoint[];

  traffic: TrafficSample[];
  trafficStatus: LoadStatus;
  trafficHours: number;

  connections: ConnectionsPayload | null;
  connStatus: LoadStatus;
  connUpdatedAt: number | null;

  doctor: DoctorReport | null;
  doctorStatus: LoadStatus;

  logs: LogEntry[];
  logsStatus: LoadStatus;

  busy: string | null;
  setBusy: (label: string | null) => void;

  init: () => Promise<void>;
  loadBootstrap: () => Promise<Bootstrap | null>;
  loadSnapshot: () => Promise<void>;
  applySnapshot: (payload: unknown) => void;
  applyRates: (payload: unknown) => void;
  applyHelper: (payload: unknown) => void;

  loadNodes: (refresh?: boolean) => Promise<void>;
  testNodes: () => Promise<void>;
  testOne: (name: string) => Promise<void>;
  switchNode: (name: string, group?: "proxy" | "ai") => Promise<boolean>;
  setMode: (mode: "Rule" | "Global" | "Direct") => Promise<boolean>;
  toggleNode: (name: string, enabled: boolean) => Promise<boolean>;

  loadTraffic: (hours: number) => Promise<void>;
  loadConnections: () => Promise<void>;
  applyConnections: (payload: unknown) => void;
  loadDoctor: () => Promise<void>;

  loadLogs: (count?: number) => Promise<void>;
  appendLog: (entry: LogEntry) => void;

  runPriv: (key: PrivKey) => Promise<boolean>;
  installHelper: () => Promise<boolean>;
  uninstallHelper: () => Promise<boolean>;
  saveSettings: (patch: Partial<Settings>) => Promise<Settings | null>;
}

function syncUiFromSettings(settings: Settings): void {
  const ui = useUiStore.getState();
  ui.setThemeMode(settings.theme);
  ui.setReduceMotion(settings.reduce_motion);
}

export const useDataStore = create<DataState>()((set, get) => ({
  boot: null,
  bootStatus: "idle",
  bootError: null,

  snapshot: null,
  snapshotStatus: "idle",

  nodes: null,
  nodesStatus: "idle",
  delays: {},
  testing: false,

  rates: { up: 0, down: 0 },
  rateHistory: [],

  traffic: [],
  trafficStatus: "idle",
  trafficHours: 24,

  connections: null,
  connStatus: "idle",
  connUpdatedAt: null,

  doctor: null,
  doctorStatus: "idle",

  logs: [],
  logsStatus: "idle",

  busy: null,

  // 让「应用配置」这类不在 store 里的动作也能接入全局互斥，
  // 避免和「重启内核」「修复」同时下发，在 CLI/助手侧撞锁。
  setBusy: (label) => set({ busy: label }),

  init: async () => {
    set({ bootStatus: "loading", bootError: null });
    try {
      const boot = await backend.bootstrap();
      syncUiFromSettings(boot.settings);
      set({ boot, bootStatus: "ready" });
    } catch (error) {
      const err = toastError(error, "无法读取应用信息");
      set({ bootStatus: "error", bootError: err.message });
      return;
    }
    await Promise.all([
      get().loadSnapshot(),
      get().loadNodes(false),
      get().loadTraffic(useUiStore.getState().trafficRange),
      get().loadDoctor(),
    ]);
    // 演示模式：mock 的延迟只在测速时返回，这里静默补一次，避免首屏延迟色阶全是「—」。
    if (USE_MOCK) {
      void backend
        .testNodes()
        .then((delays) => set({ delays }))
        .catch(() => undefined);
    }
  },

  loadBootstrap: async () => {
    try {
      const boot = await backend.bootstrap();
      syncUiFromSettings(boot.settings);
      set({ boot, bootStatus: "ready", bootError: null });
      return boot;
    } catch (error) {
      const err = toastError(error, "无法读取应用信息");
      set({ bootStatus: "error", bootError: err.message });
      return null;
    }
  },

  loadSnapshot: async () => {
    if (!get().snapshot) set({ snapshotStatus: "loading" });
    try {
      const snapshot = await backend.snapshot();
      set({ snapshot, snapshotStatus: "ready" });
    } catch (error) {
      set({ snapshotStatus: "error" });
      toastError(error, "无法读取运行状态");
    }
  },

  applySnapshot: (payload) => {
    if (!isObject(payload) || typeof payload.running !== "boolean") return;
    set({ snapshot: payload as unknown as Snapshot, snapshotStatus: "ready" });
  },

  applyRates: (payload) => {
    if (!isObject(payload)) return;
    const rates: Rates = { up: toRate(payload.up), down: toRate(payload.down) };
    set((state) => ({
      rates,
      rateHistory: [...state.rateHistory, { ...rates, at: Date.now() }].slice(-RATE_HISTORY_MAX),
    }));
  },

  applyHelper: (payload) => {
    if (!isObject(payload) || typeof payload.installed !== "boolean") return;
    const helper = payload as unknown as HelperState;
    set((state) => ({
      boot: state.boot ? { ...state.boot, helper } : state.boot,
      snapshot: state.snapshot ? { ...state.snapshot, helper } : state.snapshot,
    }));
  },

  loadNodes: async (refresh = false) => {
    if (!get().nodes) set({ nodesStatus: "loading" });
    try {
      const nodes = await backend.listNodes(refresh);
      set({ nodes, nodesStatus: "ready" });
    } catch (error) {
      set({ nodesStatus: "error" });
      toastError(error, "无法读取节点列表");
    }
  },

  testNodes: async () => {
    if (get().testing) return;
    set({ testing: true });
    try {
      const delays = await backend.testNodes();
      set({ delays });
      toastOk("测速完成", `${Object.keys(delays).length} 个节点已更新延迟`);
      await get().loadNodes(false);
    } catch (error) {
      toastError(error, "测速失败");
    } finally {
      set({ testing: false });
    }
  },

  testOne: async (name) => {
    if (get().testing) return;
    set({ testing: true });
    try {
      const delays = await backend.testNodes([name]);
      set((state) => ({ delays: { ...state.delays, ...delays } }));
      const value = delays[name];
      if (value != null) toastOk(`${name} 延迟 ${value} ms`);
      else toastError({ code: "delay_failed", message: `${name} 测速无响应`, hint: "节点可能已停用或不可达" });
    } catch (error) {
      toastError(error, `${name} 测速失败`);
    } finally {
      set({ testing: false });
    }
  },

  switchNode: async (name, group = "proxy") => {
    if (get().busy) return false;
    set({ busy: `switch:${group}:${name}` });
    try {
      const result = await backend.switchNode(name, group);
      if (!result.ok) {
        toastError({ code: "switch_failed", message: `切换到 ${name} 失败`, hint: "请确认内核已启动" });
        return false;
      }
      toastOk(
        group === "ai" ? `AI 分组已切到 ${name}` : `已切换到 ${name}`,
        result.delay != null ? `延迟 ${result.delay} ms` : undefined,
      );
      if (group === "proxy") {
        set((state) => ({
          nodes: state.nodes ? { ...state.nodes, active: name } : state.nodes,
          delays: result.delay != null ? { ...state.delays, [name]: result.delay } : state.delays,
        }));
      }
      await Promise.all([get().loadNodes(false), get().loadSnapshot()]);
      return true;
    } catch (error) {
      toastError(error, `切换到 ${name} 失败`);
      return false;
    } finally {
      set({ busy: null });
    }
  },

  setMode: async (mode) => {
    if (get().busy) return false;
    set({ busy: `mode:${mode}` });
    try {
      const next = await backend.setMode(mode);
      const label = next === "Global" ? "全局代理" : next === "Direct" ? "全部直连" : "智能分流";
      toastOk(`分流模式：${label}`);
      set((state) => ({
        snapshot: state.snapshot ? { ...state.snapshot, clash_mode: next } : state.snapshot,
      }));
      await get().loadSnapshot();
      return true;
    } catch (error) {
      toastError(error, "切换分流模式失败");
      return false;
    } finally {
      set({ busy: null });
    }
  },

  toggleNode: async (name, enabled) => {
    if (get().busy) return false;
    set({ busy: `toggle:${name}` });
    try {
      const next = await backend.setNodeEnabled(name, enabled);
      set({ nodes: next, nodesStatus: "ready" });
      toastOk(enabled ? `已启用 ${name}` : `已停用 ${name}`);
      // 停用当前节点时 proxyctl 会把 active 换到下一个可用节点，快照要跟着刷。
      await get().loadSnapshot();
      return true;
    } catch (error) {
      toastError(error, enabled ? "启用节点失败" : "停用节点失败");
      return false;
    } finally {
      set({ busy: null });
    }
  },

  loadTraffic: async (hours) => {
    set((state) => ({
      trafficHours: hours,
      trafficStatus: state.traffic.length === 0 ? "loading" : state.trafficStatus,
    }));
    try {
      const traffic = await backend.trafficHistory(hours);
      // 连点「1 小时 / 24 小时」时两次请求可能乱序返回：旧的那次不能覆盖新的选择，
      // 否则图上写着 1 小时、画的却是 24 小时的数据。
      if (get().trafficHours !== hours) return;
      set({ traffic, trafficStatus: "ready" });
      // 历史采样里带了当时节点的延迟：按时间顺序覆盖，得到「最近一次已知延迟」。
      // 手动测速的结果更新鲜，因此不覆盖已存在的非空值。
      const seeded: DelayMap = {};
      for (const sample of traffic) {
        if (sample.delay != null) seeded[sample.node] = sample.delay;
      }
      if (Object.keys(seeded).length > 0) {
        set((state) => {
          const merged: DelayMap = { ...seeded };
          for (const [name, value] of Object.entries(state.delays)) {
            if (value != null) merged[name] = value;
          }
          return { delays: merged };
        });
      }
    } catch (error) {
      set({ trafficStatus: "error" });
      toastError(error, "无法读取流量历史");
    }
  },

  loadConnections: async () => {
    if (!get().connections) set({ connStatus: "loading" });
    try {
      const connections = await backend.connections();
      set({ connections, connStatus: "ready", connUpdatedAt: Date.now() });
    } catch (error) {
      set({ connStatus: "error" });
      toastError(error, "无法读取连接列表");
    }
  },

  applyConnections: (payload) => {
    if (!isObject(payload) || !Array.isArray((payload as { connections?: unknown }).connections)) return;
    set({
      connections: payload as unknown as ConnectionsPayload,
      connStatus: "ready",
      connUpdatedAt: Date.now(),
    });
  },

  loadDoctor: async () => {
    set({ doctorStatus: "loading" });
    try {
      const doctor = await backend.doctor();
      set({ doctor, doctorStatus: "ready" });
    } catch (error) {
      set({ doctorStatus: "error" });
      toastError(error, "体检失败");
    }
  },

  loadLogs: async (count = 300) => {
    if (get().logs.length === 0) set({ logsStatus: "loading" });
    try {
      const logs = await backend.logs(count);
      set({ logs: logs.slice(0, LOG_LIMIT), logsStatus: "ready" });
    } catch (error) {
      set({ logsStatus: "error" });
      toastError(error, "无法读取日志");
    }
  },

  appendLog: (entry) => {
    set((state) => {
      const next = [...state.logs, entry];
      return { logs: next.length > LOG_LIMIT ? next.slice(next.length - LOG_LIMIT) : next };
    });
  },

  runPriv: async (key) => {
    if (get().busy) return false;
    set({ busy: key });
    try {
      const { action, args } = PRIV[key];
      const res = await backend.privileged(action, args);
      // 纵深防御：旧版 helperd 可能把「重启后回滚/失败」错报成 ok=true + code=4/5，
      // 所以除 doctorFix（doctor --fix 的 1 表示已修复）外，code 非 0 一律当失败。
      if (!res.ok || (key !== "doctorFix" && res.code !== 0)) {
        if (key === "restart" && res.code === 4) {
          toastError({
            code: "restart_rolled_back",
            message: "新配置启动失败，已自动回滚到旧配置",
            hint: "内核仍在跑旧配置；检查配置后再重启",
          });
        } else if (key === "restart" && res.code === 5) {
          toastError({
            code: "restart_failed",
            message: "新配置启动失败且回滚失败",
            hint: "内核当前已停止，请检查配置并重新启动",
          });
        } else {
          toastError({
            code: res.ok ? `helper_exit_${res.code}` : "helper_failed",
            message: res.err.trim() || "特权操作没有成功",
            hint: res.ok ? `助手返回退出码 ${res.code}` : null,
          });
        }
        return false;
      }
      toastOk(PRIV_LABEL[key]);
      await Promise.all([get().loadSnapshot(), get().loadNodes(false)]);
      if (key === "doctorFix" || key === "repair") await get().loadDoctor();
      return true;
    } catch (error) {
      const err = toAppError(error);
      // 助手白名单是进程内存里的常量：程序升级了但助手没重装/重启时，新加的
      // `restart --no-tun`（关 TUN 开关）会被旧版助手拒成"不接受这些参数"。
      // 这条不该让用户去猜，直接给"重新安装助手"的出口。
      if (key === "restartSys" && /不接受这些参数|不在白名单/.test(err.message)) {
        toast.error(err.message, {
          description: "特权助手还是旧版，重新安装一次即可支持关闭 TUN",
          action: {
            label: "重新安装助手",
            onClick: () => {
              void get().installHelper();
            },
          },
        });
        return false;
      }
      toastError(error, "特权操作失败");
      return false;
    } finally {
      set({ busy: null });
    }
  },

  installHelper: async () => {
    // busy 是每个 webview 一份的：主窗口和面板同时点"安装助手"会并发下发
    // helper_install，两次 osascript 提权窗口叠在一起。这里至少挡住同一窗口内的重入。
    if (get().busy) return false;
    set({ busy: "helper:install" });
    try {
      const result = await backend.helperInstall();
      if (!result.ok) {
        toastError({ code: "helper_install_failed", message: result.err.trim() || "助手安装失败", hint: null });
        return false;
      }
      toastOk("特权助手已安装");
      await get().loadBootstrap();
      await get().loadSnapshot();
      return true;
    } catch (error) {
      toastError(error, "助手安装失败");
      return false;
    } finally {
      set({ busy: null });
    }
  },

  uninstallHelper: async () => {
    if (get().busy) return false;
    set({ busy: "helper:uninstall" });
    try {
      const result = await backend.helperUninstall();
      if (!result.ok) {
        toastError({ code: "helper_uninstall_failed", message: result.err.trim() || "助手卸载失败", hint: null });
        return false;
      }
      toastOk("特权助手已卸载");
      await get().loadBootstrap();
      await get().loadSnapshot();
      return true;
    } catch (error) {
      toastError(error, "助手卸载失败");
      return false;
    } finally {
      set({ busy: null });
    }
  },

  saveSettings: async (patch) => {
    try {
      const settings = await backend.saveSettings(patch);
      syncUiFromSettings(settings);
      set((state) => ({ boot: state.boot ? { ...state.boot, settings } : state.boot }));
      return settings;
    } catch (error) {
      toastError(error, "设置保存失败");
      return null;
    }
  },
}));

/** 便捷选择器：当前活动节点对象。 */
export function selectActiveNode(state: DataState): NodeList["nodes"][number] | null {
  if (!state.nodes) return null;
  const { active, nodes } = state.nodes;
  return nodes.find((node) => node.name === active) ?? null;
}
