# ProxyCtl for Mac

proxyctl 的原生 macOS 客户端：菜单栏常驻、深色优先的控制台。一眼看清当前出口、实时上下行、节点延迟、连接、规则与日志；需要 TUN 权限的操作通过一次性安装的特权助手免密完成。

- 设计规范：[DESIGN.md](DESIGN.md)（v0.4 · 近单色 + 单蓝）
- 界面改版对照：[design/preview.html](design/preview.html)（浏览器直接打开，v0.3 → v0.4 截图）
- 截图：改版后 [design/screens-v04/](design/screens-v04/)（含真机深浅色 `real-overview-*.png`）；改版前（v0.3）留在 [design/screens/](design/screens/)

## 架构

```
┌────────────────────────── ProxyCtl.app (Tauri 2) ─────────────────────────┐
│  React 19 + TypeScript（WebView）                                          │
│      │ invoke / event（仅本地 IPC，CSP 收紧）                               │
│  Rust core                                                                │
│      ├── nodes.json / runtime/config.json / runtime/api_secret（只读）      │
│      ├── Clash API 127.0.0.1:10813（Bearer；/traffic SSE、/connections）    │
│      ├── power.rs：睡眠唤醒检测 → proxyctl wake（默认只压日志，不重启内核） │
│      ├── proxyctl CLI（用户级：list / test / stats / explain / route …）    │
│      └── Unix socket /var/run/proxyctl-helper.sock                        │
│              │ NDJSON 单请求                                                │
│  proxyctl helper serve --root（Rust root LaunchDaemon，安装一次后免密）     │
│      └── proxyctl up --tun / down / dns / repair …（注入 SUDO_UID/GID）     │
└───────────────────────────────────────────────────────────────────────────┘
```

为什么需要助手：TUN 模式必须 root 启动 sing-box，而普通用户进程无法提权。助手是 root LaunchDaemon，只暴露一个 socket，按 uid 白名单与命令白名单执行固定 argv，不拼接 shell。

## 目录

```
macos/
├── src/                 React 前端（页面 / 组件 / store / backend 契约）
├── src-tauri/           Rust 后端（命令、Clash API、SSE、托盘、日志）
├── design/              DESIGN 预览、图标源文件、截图
├── scripts/             dev.sh / dev-mock.sh / build.sh / icons.sh
├── DESIGN.md            设计规范
└── README.md
```

## 依赖

- macOS 13+（本机 macOS 26.5 arm64）
- Node 20+、pnpm 10
- Rust 1.77+、Xcode Command Line Tools
- 本仓库的原生 Rust `proxyctl` 二进制与 `bin/sing-box`（客户端直接调用 `./proxyctl`，零 Python 依赖）

## 开发

```bash
cd macos
pnpm install

./scripts/dev-mock.sh   # 纯浏览器 + mock 数据：http://localhost:1420
./scripts/dev.sh        # Tauri 原生窗口 + 真实数据（需要内核在跑）
```

`VITE_MOCK=1` 或浏览器环境会自动切到 `src/lib/mock.ts`，不需要内核也能调 UI。

## 构建与安装

```bash
cd macos
./scripts/build.sh
```

流程：`pnpm build` → `pnpm tauri build` → 复制到 `~/Applications/ProxyCtl.app` → ad-hoc 重签 → 去 quarantine → 启动。不做公证、不对外分发。

改了图标源文件 `design/icon.svg` / `design/tray-template*.svg` 之后：

```bash
./scripts/icons.sh   # 渲染 → 非黑校验（黑图直接失败）→ 生成全套图标到 src-tauri/icons/
```

只想给**已安装**的 App 换图标、不重新编译：把 `src-tauri/icons/icon.icns` 覆盖到 `~/Applications/ProxyCtl.app/Contents/Resources/icon.icns`，然后

```bash
codesign --force --deep --sign - ~/Applications/ProxyCtl.app
touch ~/Applications/ProxyCtl.app && killall Dock
open ~/Applications/ProxyCtl.app   # Dock / Finder 的图标在 App 重启后才刷新
```

## 首次运行与特权助手

1. 启动后菜单栏出现图标，主窗口显示概览。
2. 只读与用户级操作（查看状态、测速、切节点、规则、日志）无需授权。
3. 启停 TUN、修复 DNS/系统代理需要 root：**设置 → 特权助手 → 安装**，输入一次管理员密码。
4. 之后这些操作走 socket 免密执行；可在同一处卸载。

CLI 等价操作：

```bash
sudo ./proxyctl helper install
./proxyctl helper status
sudo ./proxyctl helper uninstall
```

助手安装到 `/Library/LaunchDaemons/com.zc.proxyctl.helper.plist`，socket 为 `/var/run/proxyctl-helper.sock`（0660 root:staff），只接受安装者 uid 与 root；审计日志 `/var/log/proxyctl-helper.log`（JSONL，2MB 轮转）。

## 权限三档

| 档位 | 例子 | 实现 |
| --- | --- | --- |
| 只读 | 状态、连接、流量、日志 | 读 nodes.json / runtime、Clash API、日志文件 |
| 用户级 | 切节点、启停节点、测速、规则增删、explain、更新检查 | 以当前用户跑 proxyctl 子进程 |
| 特权 | 启停 TUN、DNS/系统代理、repair、doctor --fix | 助手 socket → root 跑 proxyctl |

## 数据来源

- `nodes.json`：节点、当前节点、客户端配置（0600）
- `runtime/config.json`：sing-box 实际配置、Clash API 端口与 secret
- `runtime/api_secret`：Clash API Bearer secret（只在 Rust 内使用，绝不进 WebView）
- `runtime/stats.json`：5 分钟采样、保留 24 小时（累计字节，图表用相邻差分算速率）
- `runtime/sing-box.log`：内核日志（带 ANSI 色码，Rust 侧解析）
- `runtime/wake.json`：上次唤醒自愈的记录（睡眠时长、跳过原因、压缩字节数），节流与提示用
- `proxyctl --json` 子命令：status / list / test / stats / explain / doctor / route / update

## 设置

`~/Library/Application Support/ProxyCtl/settings.json`

```json
{
  "root": null,
  "theme": "system",
  "tray_title": false,
  "launch_at_login": false,
  "reduce_motion": false,
  "poll": { "snapshot": 3, "connections": 2, "logs": 500 }
}
```
（旧配置中若残留 `"python"` 字段会自动忽略，不影响加载。）

## 测试

```bash
cargo test --workspace
cd macos && pnpm typecheck && pnpm lint && pnpm test && pnpm build
cd macos/src-tauri && cargo test
```

## 排障

- **概览显示未连接**：内核没跑。用户级启动 `./proxyctl up`；TUN 模式用 App 里的「启动 TUN」或 `sudo ./proxyctl up --tun`。
- **助手未安装 / forbidden**：设置里安装助手；`./proxyctl helper status` 查看状态。
- **Clash API 401**：`runtime/api_secret` 属主不是当前用户（历史上被 root 写过）。用助手重启一次内核会自动 chown；或 `sudo ./proxyctl down && ./proxyctl up`。
- **找不到 proxyctl 二进制**：先在仓库根执行 `cargo build --release --bin proxyctl` 并将 `target/release/proxyctl` 放到仓库根 `./proxyctl`，或在设置里手动指定仓库目录。
- **端口冲突**：mixed 10808、Clash API 10813 被占用时先看 `./proxyctl status`。
- **刚睡醒弹「已从睡眠恢复」**：正常现象 —— 睡眠会掐断所有连接。`power.rs` 发现墙钟跳变后会以普通用户身份跑一次 `proxyctl wake --gap 5 --json`，**默认只压缩日志、刷新快照，不重启内核**（TUN 下普通用户也没有权限重启）。所以它不会替你修复睡死的内核；需要异常自动重启请用 CLI `proxyctl wake --restart-if-unhealthy`，或在 App 里手动点「重启内核」。失败只在控制台打日志、绝不弹错误框。
- **日志**：内核 `runtime/sing-box.log`（默认上限 8MB，原地截断）；助手 `/var/log/proxyctl-helper.log`。

## 安全

- API secret 只在 Rust 内存中使用，不返回前端；节点密码同样不下发。
- CSP 禁止任意外部源；capabilities 最小化。
- 所有子进程用 argv 数组，不经 shell。
- 助手 socket 0660 root:staff，按 peer uid 白名单鉴权；请求上限 8KB、执行超时 180s、串行执行、审计留痕。

## v1 限制

单机单用户；中文 UI；不含订阅管理 / 导入 / 测速页（v1.1）；不公证、不分发、不做自动更新；不内嵌 sing-box。

系统代理开关只读：TUN 模式下它本来就不该开（会绕开 TUN 的 DNS 劫持），v1 只展示 `sysproxy.en0` 状态。
