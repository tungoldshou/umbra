// 前端唯一的后端入口：Tauri invoke/event 的薄封装。
// 浏览器里（或 VITE_MOCK=1）自动切到 mock，方便设计稿/截图/独立调试。
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import * as mock from "./mock";
import type {
  AdviseReport,
  AiCheckReport,
  AiConfigSafe,
  ApplyResult,
  AskResult,
  BackendEvent,
  Bootstrap,
  ConnectionsPayload,
  DelayMap,
  DoctorReport,
  ExplainResult,
  HelperState,
  LogEntry,
  LogErrors,
  NodeList,
  PageId,
  PrivResult,
  RouteChange,
  RouteLists,
  RulesUpdateResult,
  Settings,
  Snapshot,
  SwitchResult,
  TrafficSample,
  UpdateInfo,
} from "./types";

export const IS_TAURI =
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
export const USE_MOCK = import.meta.env.VITE_MOCK === "1" || !IS_TAURI;

export const backend = {
  bootstrap: (): Promise<Bootstrap> =>
    USE_MOCK ? mock.bootstrap() : invoke<Bootstrap>("bootstrap"),

  snapshot: (): Promise<Snapshot> =>
    USE_MOCK ? mock.getSnapshot() : invoke<Snapshot>("snapshot"),

  listNodes: (refresh = false): Promise<NodeList> =>
    USE_MOCK ? mock.listNodes() : invoke<NodeList>("list_nodes", { refresh }),

  // 节点启停是用户级命令（只改 nodes.json），不需要特权助手。
  setNodeEnabled: (name: string, enabled: boolean): Promise<NodeList> =>
    USE_MOCK
      ? mock
          .privileged(enabled ? "enable" : "disable", [name])
          .then(() => mock.listNodes())
      : invoke<NodeList>("set_node_enabled", { name, enabled }),

  switchNode: (name: string, group?: "proxy" | "ai"): Promise<SwitchResult> =>
    USE_MOCK
      ? mock.switchNode(name, group)
      : invoke<SwitchResult>("switch_node", { name, group: group ?? null }),

  setMode: (mode: "Rule" | "Global" | "Direct"): Promise<string> =>
    USE_MOCK ? mock.setMode(mode) : invoke<string>("set_mode", { mode }),

  closeConnection: (id: string): Promise<void> =>
    USE_MOCK ? mock.closeConnection(id) : invoke<void>("close_connection", { id }),

  testNodes: (names?: string[]): Promise<DelayMap> =>
    USE_MOCK ? mock.testNodes(names) : invoke<DelayMap>("test_nodes", { names: names ?? null }),

  connections: (): Promise<ConnectionsPayload> =>
    USE_MOCK ? mock.getConnections() : invoke<ConnectionsPayload>("connections"),

  trafficHistory: (hours: number): Promise<TrafficSample[]> =>
    USE_MOCK ? mock.trafficHistory(hours) : invoke<TrafficSample[]>("traffic_history", { hours }),

  route: (): Promise<RouteLists> =>
    USE_MOCK ? mock.getRoute() : invoke<RouteLists>("route"),

  setRoute: (
    kind: "proxy" | "direct" | "ai",
    action: "add" | "remove" | "clear",
    domains: string[],
  ): Promise<RouteChange> =>
    USE_MOCK
      ? mock.setRoute(kind, action, domains)
      : invoke<RouteChange>("set_route", { kind, action, domains }),

  setProcessRoute: (
    kind: "proxy" | "direct",
    action: "add" | "remove" | "clear",
    names: string[],
  ): Promise<RouteChange> =>
    USE_MOCK
      ? mock.setProcessRoute(kind, action, names)
      : invoke<RouteChange>("set_process_route", { kind, action, names }),

  rulesUpdate: (): Promise<RulesUpdateResult> =>
    USE_MOCK ? mock.rulesUpdate() : invoke<RulesUpdateResult>("rules_update"),

  checkAi: (opts?: { nodes?: string[]; cached?: boolean; autoBind?: boolean }): Promise<AiCheckReport> =>
    USE_MOCK
      ? mock.checkAi(opts)
      : invoke<AiCheckReport>("check_ai", {
          nodes: opts?.nodes ?? null,
          cached: opts?.cached ?? false,
          autoBind: opts?.autoBind ?? false,
        }),

  advise: (useLlm = false): Promise<AdviseReport> =>
    USE_MOCK ? mock.advise(useLlm) : invoke<AdviseReport>("advise", { useLlm }),

  askAi: (question: string, noLlm = false): Promise<AskResult> =>
    USE_MOCK ? mock.askAi(question) : invoke<AskResult>("ask_ai", { question, noLlm }),

  aiConfigGet: (): Promise<AiConfigSafe> =>
    USE_MOCK ? mock.aiConfigGet() : invoke<AiConfigSafe>("ai_config_get"),

  aiConfigSave: (patch: {
    provider?: string;
    endpoint?: string;
    model?: string;
    apiKey?: string;
  }): Promise<AiConfigSafe> =>
    USE_MOCK
      ? mock.aiConfigSave(patch)
      : invoke<AiConfigSafe>("ai_config_save", {
          provider: patch.provider ?? null,
          endpoint: patch.endpoint ?? null,
          model: patch.model ?? null,
          apiKey: patch.apiKey ?? null,
        }),

  // 应用配置：只跑用户级 `apply --json`，能热的当场热，要重启的如实回 needs_restart。
  // 需要真重启请用「重启内核」按钮（privileged restart，走特权助手）。
  applyConfig: (): Promise<ApplyResult> =>
    USE_MOCK ? mock.applyConfig() : invoke<ApplyResult>("apply_config"),

  explain: (domain: string): Promise<ExplainResult[]> =>
    USE_MOCK ? mock.explain(domain) : invoke<ExplainResult[]>("explain", { domain }),

  doctor: (): Promise<DoctorReport> =>
    USE_MOCK ? mock.runDoctor() : invoke<DoctorReport>("doctor"),

  doctorFix: (): Promise<PrivResult> =>
    USE_MOCK ? mock.doctorFix() : invoke<PrivResult>("doctor_fix"),

  logs: (count = 300): Promise<LogEntry[]> =>
    USE_MOCK ? mock.getLogs(count) : invoke<LogEntry[]>("logs", { count }),

  logErrors: (): Promise<LogErrors> =>
    USE_MOCK ? mock.getLogErrors() : invoke<LogErrors>("log_errors"),

  openLogFolder: (): Promise<void> =>
    USE_MOCK ? mock.openLogFolder() : invoke<void>("open_log_folder"),

  checkUpdate: (): Promise<UpdateInfo> =>
    USE_MOCK ? mock.checkUpdate() : invoke<UpdateInfo>("check_update"),

  helper: (): Promise<HelperState> =>
    USE_MOCK ? mock.helperStatus() : invoke<HelperState>("helper"),

  helperInstall: (): Promise<PrivResult> =>
    USE_MOCK ? mock.helperInstall() : invoke<PrivResult>("helper_install"),

  helperUninstall: (): Promise<PrivResult> =>
    USE_MOCK ? mock.helperUninstall() : invoke<PrivResult>("helper_uninstall"),

  privileged: (action: string, args: string[] = []): Promise<PrivResult> =>
    USE_MOCK ? mock.privileged(action, args) : invoke<PrivResult>("privileged", { action, args }),

  settings: (): Promise<Settings> =>
    USE_MOCK ? mock.getSettings() : invoke<Settings>("settings"),

  saveSettings: (patch: Partial<Settings>): Promise<Settings> =>
    USE_MOCK ? mock.saveSettings(patch) : invoke<Settings>("save_settings", { patch }),

  openMainWindow: (page?: PageId): Promise<void> =>
    USE_MOCK
      ? mock.openMainWindow(page)
      : invoke<void>("open_main_window", { page: page ?? null }),

  quit: (): Promise<void> => (USE_MOCK ? mock.quit() : invoke<void>("quit_app")),

  on: (event: BackendEvent, handler: (payload: unknown) => void): Promise<() => void> => {
    if (USE_MOCK) return mock.on(event, handler);
    return listen(event, (e) => handler(e.payload));
  },
};

export type Backend = typeof backend;
