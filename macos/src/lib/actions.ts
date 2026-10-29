// 特权操作映射表：前端只认这些 key，具体 argv 与 helperd 白名单保持一致。
// helperd 允许：up --tun / down / restart [--tun] / dns on|off / repair / doctor --fix / ping。
// 节点启停（enable/disable）走 Rust 的 set_node_enabled，不经过助手。

export interface PrivAction {
  action: string;
  args: string[];
}

export type PrivKey =
  | "start"
  | "stop"
  | "restart"
  | "restartTun"
  | "dnsOn"
  | "dnsOff"
  | "repair"
  | "doctorFix";

export const PRIV: Record<PrivKey, PrivAction> = {
  // 启动内核并 TUN 接管（会写 nodes.json 的 tun.enabled=true）
  start: { action: "up", args: ["--tun"] },
  stop: { action: "down", args: [] },
  // 不带 --tun 的 restart 会退出 TUN，回到系统代理模式
  restart: { action: "restart", args: [] },
  restartTun: { action: "restart", args: ["--tun"] },
  dnsOn: { action: "dns", args: ["on"] },
  dnsOff: { action: "dns", args: ["off"] },
  repair: { action: "repair", args: [] },
  doctorFix: { action: "doctor", args: ["--fix"] },
};

export const PRIV_LABEL: Record<PrivKey, string> = {
  start: "内核已启动，TUN 已接管",
  stop: "内核已停止",
  restart: "内核已重启（系统代理模式）",
  restartTun: "内核已重启，TUN 已接管",
  dnsOn: "系统 DNS 已指向 TUN",
  dnsOff: "系统 DNS 已还原",
  repair: "已执行 TUN 自救",
  doctorFix: "体检修复已完成",
};

/** 内核启停按钮：未运行时启动，运行中则停止。 */
export function powerAction(running: boolean): PrivKey {
  return running ? "stop" : "start";
}
