# Umbra

> 原名 proxyctl —— 代理本体隐于无形，网络自愈零人为干预。

macOS / Linux 上的自建轻量代理客户端：**全 Rust 原生单二进制** `umbra` + sing-box 内核 + Tauri 2 macOS 桌面端，**零 Python 依赖**。
负责内核/端口/系统代理/TUN/DNS 全生命周期，节点热切换、订阅拉取、延迟测速、带宽自动调参，
以及内置的守护子命令（`umbra watchdog`、`umbra monitor-vps`、`umbra repair` 等）。

原 `helperd.py`、`watchdog.py`、`monitor-vps.py`、`subcmd.py`、`urilib.py`、`ai_tools.py`、`mcp_server.py`
全部合并进单一 Rust 可执行文件 `umbra`，运行时不再需要 Python 解释器或第三方 Python 包。

- 版本：0.4.2（`./umbra -V`）
- 本机路径：`~/Projects/umbra`（2026-10-22 从 `~/Projects/test/proxyctl` 迁移，2026-12-24 由 `~/Projects/proxyctl` 改名）
- 设计文档：[TUN.md](TUN.md)

## 快速开始

### 装到新机器（分发安装）

```bash
# 方式一：curl | bash（从发布源拉最新版）
curl -fsSL https://raw.githubusercontent.com/tungoldshou/umbra/main/get.sh | bash

# 方式二：下载发布包，本地安装
curl -fsSLO https://github.com/tungoldshou/umbra/releases/download/v0.4.2/umbra-0.4.2-darwin-arm64.tar.gz
tar xzf umbra-0.4.2-darwin-arm64.tar.gz && cd umbra-0.4.2-darwin-arm64
bash install.sh                    # 默认装到 ~/.umbra
bash install.sh --system           # 系统级：/opt/umbra + /usr/local/bin（需 root）
bash install.sh --dry-run          # 只看会做什么，不写文件
bash install.sh --rollback         # 回滚到上一份快照
bash install.sh --uninstall        # 卸载：先备份 nodes.json/subs.json/MANIFEST.json/VERSION 到 ~/.umbra-uninstalled-<时间戳>，再删安装目录（含 .snapshots/，快照不备份）
```

`install.sh` 会自动检测 OS/架构/init 系统（launchd / systemd）/依赖，
缺什么提示装什么；`--no-deps` 只警告不退出，`--no-services` 跳过定时任务。
安装包内是已编译好的原生 `umbra` 二进制，目标机器不需要 Python。

### 在已有仓库里用

```bash
cd ~/Projects/umbra

./umbra status            # 当前状态（内核、出口节点、TUN、系统代理）
./umbra list              # 节点列表
./umbra doctor            # 体检：DNS 加密、TUN/DNS 接管、权限、API 鉴权、规则集、日志报错
./umbra log -f            # 跟踪内核日志
./umbra log --errors      # 把本次运行的报错按类别聚合（真实报错 / 网络切换噪音 / 会话级 sniff 噪音）

sudo ./umbra up --tun     # TUN 全局接管（需要 root；会自动关系统代理、DNS 指向 TUN）
sudo ./umbra down         # 停止（会自动还原 DNS 与系统代理）
```

> 本机当前是 TUN 接管模式（utun9，DNS 172.19.0.2）。TUN 模式下**不要**再开系统代理，
> 否则流量会绕开 TUN 的 DNS 劫持；`umbra sysproxy on` 会直接拒绝。

## 从源码构建（Rust workspace）

仓库根 `Cargo.toml` 是 Cargo workspace，版本号统一在 `[workspace.package] version` 维护：

```bash
cargo build --release --bin umbra   # 产出 target/release/umbra（单文件原生二进制）
cargo test --workspace                 # 运行 Rust workspace 测试
```

产物可以直接替代仓库根或安装目录里的 `umbra`：

```bash
./target/release/umbra --version
./target/release/umbra doctor
```

发布包由 `build-release.sh` 调用 `cargo build --release --bin umbra` 构建（或用 `--skip-build`
复用已有 `target/release/umbra`），再把原生二进制、`bin/sing-box`、规则集与守护模板打进归档；
归档里不含任何 `.py` 文件。

## DNS 分流与广告拦截

DNS 按规则集分流：被墙域名走远程 DoH（Cloudflare，经代理），国内域名走国内 DoH（阿里），
`proxy_domains` / `direct_domains` / AI 专用域名（`ai_domains`）显式名单最优先，
私有/局域网域名（`geosite-private`）与 Apple/iCloud 国内 CDN 直连。默认同时拦截广告/追踪域名
（`geosite-category-ads-all`：DNS 回 NXDOMAIN + 路由 reject）。

- 开关：`nodes.json` → `client.ad_block`（默认 `true`）
- 局域网共享：默认只监听 `127.0.0.1`（`client.listen` 仅保留回环地址）；需要让同局域网设备使用代理时，
  在 `nodes.json` 的 `client` 里设 `"allow_lan": true`（改为监听 `0.0.0.0`，无鉴权，只在可信网络开启）
- 误杀放行 / 强制分流：`./umbra allow <域名>`（走代理）、`./umbra allow --ai <域名>`（走 AI 专用分组）、
  `./umbra deny <域名>`（直连）
- 生效：**自动热生效，不用重启内核、不需要 root**（名单落在运行时规则集文件 `pc-proxy-domains` /
  `pc-direct-domains` / `pc-ai-domains` / `pc-proxy-processes` / `pc-direct-processes`，内核 fswatch 换载）；
  直接改 `nodes.json` 的 `client.direct_domains` / `client.proxy_domains` / `client.ai_domains` /
  `client.proxy_processes` / `client.direct_processes` 后跑一次 `./umbra apply` 等价
- 规则集刷新：`./umbra rules update`（上游 2026-10 起 `.srs` 直链下架，自动回退到 `geosite.db` 导出；导出的 ads 列表比 `setup` 自带的 v2rayN 版窄，体积骤降时会提示）
- 细节与坑：[TUN.md](TUN.md) 的「广告拦截」「DNS 分流」两节

### AI 专用分流、按进程分流与 Clash 模式

- **AI 专用分流组**：`client.ai_group`（默认 `true`）开启独立 `ai` 策略组，`client.ai_domains`
  默认内置 OpenAI / Anthropic / Gemini / Grok / Cursor 等常见 AI 域名；命中域名路由走 `ai` 出站、
  DNS 走远程 DoH，与强制代理 / 直连名单互斥。`umbra allow --ai <域名>` 加入、`umbra route --kind ai`
  查看 / 清理；`umbra switch --group ai <proxy|auto|节点名>` 设置 `client.ai_node`（可绑独立纯净节点
  防风控，`proxy` 跟随主出口，`auto` 自动择优）
- **按进程分流**：`client.proxy_processes` / `client.direct_processes` 按可执行文件名（如 `WeChat`、
  `DingTalk`、`Cursor`）设直连 / 强制代理，用 `umbra process [list|allow|deny|rm|clear] [--kind proxy|direct|all]`
  管理，热生效；**需要 TUN 模式**由内核识别进程，规则排在域名规则之前
- **Clash 分流模式**：`umbra mode [rule|global|direct]` 查看 / 切换当前分流模式（不带参数读取当前值；
  `global` 全局代理、`direct` 全部直连，走 Clash API 实时生效）
- **DNS 顺序**：Clash Direct/Global 模式 → `proxy_domains` → `direct_domains` → AI 域名
  （`pc-ai-domains` → 远程 DoH）→ 广告 NXDOMAIN → `geosite-private` 直连 → `geosite-gfw` 远程 →
  Apple CN 例外 / 国内直连 → `geosite-cn` 直连 → 默认 remote
- **路由顺序**：局域网与节点自身直连 → Clash Direct → STUN/IPv6 reject → Clash Global →
  进程名单（代理 / 直连）→ 显式域名名单（`proxy_domains` / `direct_domains`）→ AI 专用（`ai_domains` → `ai` 出站）→
  广告 reject → `block_quic` reject → `geosite-gfw` → Apple CN → `geosite-cn` / `geoip-cn` → 默认出口

## 常用命令

| 命令 | 作用 |
| --- | --- |
| `umbra setup` | 初始化：复制内核、规则集，生成并校验配置 |
| `umbra import` | 从 v2rayN 的 guiNDB.db 导入节点（只读） |
| `umbra list / show <node>` | 节点列表 / 详情（脱敏） |
| `umbra up [--node us] [--tun]` | 启动；默认开系统代理，`--tun` 为全局接管 |
| `umbra down / restart` | 停止 / 重启（重启 TUN 需要 root；`restart --no-tun` 退出 TUN 回到系统代理模式） |
| `umbra apply [-r]` | **应用配置**：能热的真热（运行时规则集 / 切节点 / 切模式，内核不重启），必须重启的先校验新配置再最短空窗重启，起不来自动回滚；`-r/--restart` 允许重启，`--dry-run` 只看不改。退出码 `0` 全生效 / `3` 热已生效或 dry-run 检出待重启 / `1` 未发生重启且未完成全部应用（热路径可能已部分生效，以 `--json` 的 `applied`/`state` 为准） / `4` 重启失败已回滚 / `5` 重启失败且内核已停（`reload` 是它的别名） |
| `umbra switch [--group proxy\|ai] <node>` | 热切换节点（不重启内核）；`--group ai` 写 `client.ai_node` 并切 `ai` 策略组 |
| `umbra mode [rule\|global\|direct]` | 查看 / 切换 Clash 分流模式（不带参数读当前模式） |
| `umbra test [node...]` | 延迟测试（走 clash API） |
| `umbra speed [--parallel 4]` | 单连接 / 多并发下载测速 |
| `umbra tune [node]` | 实测 hysteria2 的 up/down_mbps 最优值并写回 nodes.json |
| `umbra doctor` | 体检：内核/DNS 加密/配置/规则集/端口/系统代理 + TUN 接管、系统 DNS、config.json 权限、clash api 鉴权、日志真实报错（有真实问题才算失败） |
| `umbra log [--errors]` | 看日志；`--errors` 把本次运行的报错按类别聚合，并区分「网络切换噪音」 |
| `umbra log-trim [--max-mb N]` | 把内核日志原地压回体积上限（`nodes.json → client.log_max_mb`，默认 8MB） |
| `umbra wake [--gap N]` | 睡眠唤醒：压日志（默认不动内核）；`--restart-if-unhealthy` 时先测延迟，确实不通才走预检重启（失败自动回滚） |
| `umbra stats [--sample]` | 实时流量/活动连接 + 采样历史（launchd 每 5 分钟采一次） |
| `umbra explain <域名>` | 解释域名会命中哪条规则、走代理还是直连（与真实配置同一份规则） |
| `umbra allow [--ai] / deny <域名>` | 一键让域名走代理 / AI 专用分组 / 直连（名单互斥；**立刻热生效，不用重启内核也不需要 root**；`--restart` 才重启） |
| `umbra route [--kind proxy\|direct\|ai\|all] [list\|rm\|clear]` | 查看 / 清理显式分流名单（默认 `all`；`rm` / `clear` 的 `all` 都包含 `proxy_domains` + `direct_domains` + `ai_domains`，只清 AI 名单用 `--kind ai`） |
| `umbra process [list\|allow\|deny\|rm\|clear] [--kind proxy\|direct\|all]` | 按进程名（可执行文件名）设直连 / 强制代理（互斥；热生效；需 TUN 识别进程） |
| `umbra agent install` | 开机自启（与 `launchd/` 模板同一套机制；TUN 模式需 root，不会静默降级） |
| `umbra rules update` | 更新 geosite/geoip/广告规则集（.srs 失效时回退 geo db 导出）；内核在跑时文件换掉即被 fswatch 换载，会报「已换载（没重启）」 |
| `umbra dns state / on / off` | 系统 DNS 指向 TUN / 还原（TUN 排障用） |
| `umbra repair` | TUN 没跑但 DNS 仍指向 TUN 时自救（登录时自动跑） |
| `umbra backup [--keep N]` | 归档 nodes.json / subs.json / runtime 配置到 `backups/`（默认留 10 份） |
| `umbra restore [--list\|<文件>]` | 列出备份 / 从备份还原（还原前会自动再备份一次） |
| `umbra snapshot [list\|create\|verify\|restore]` | 程序本体快照（升级/回滚用）；`restore` 不带参数回滚到最新一份 |
| `umbra update [--check\|--auto]` | 检查/安装新版本：校验 sha256 + MANIFEST，升级前自动快照，健康检查失败自动回滚 |
| `umbra sub add/update/list` | 订阅管理（拉取→去重→实测→排序） |
| `umbra watchdog` | 内置看门狗：内核/系统代理/DNS 自愈、节点故障切换、到期订阅自动更新；全挂则告警（launchd/systemd 定时调用） |
| `umbra monitor-vps [--speed] [--quiet]` | 内置 VPS 流量/服务健康/线路延迟巡检（`--speed` 额外测速） |
| `umbra helper [install\|uninstall\|status\|serve --root]` | 特权助手管理（macOS root LaunchDaemon / 本机免密操作） |
| `umbra mcp` | 以 MCP stdio server 方式启动 AI 工具接口 |
| `umbra check-ai / advise / ask / ai-config` | AI 解锁检测、分流建议、自然语言排障与配置 |

## 热应用：能热的真热，必须重启的如实说

sing-box **没有整体热重载**。`experimental/clashapi/configs.go` 里 `PUT /configs` 的整个
实现就是 `render.NoContent(w, r)` —— 不读 `path`、不校验、永远回 204，连不存在的文件都照收
（1.12.12 / 1.14.4 / 1.15.0-alpha.13 完全一致，升级内核也不会变）。所以 umbra 不去假装
热重载，而是把配置拆成「内核真能热换的」和「结构上必须重启的」两类：

**真热（内核 fswatch 监听本地规则集文件，改文件即换载）**

- `proxy_domains` / `direct_domains` / `ai_domains` / `proxy_processes` / `direct_processes` —— 落到
  `runtime/rulesets/pc-proxy-domains.json`、`pc-direct-domains.json`、`pc-ai-domains.json`、
  `pc-proxy-processes.json`、`pc-direct-processes.json`，route 与 DNS 规则只**引用**它们；
  名单增删永远不产生冷改动
- `umbra rules update` 换掉的 `.srs`（binary 规则集走同一条 `reloadFile` 路径）
- 切节点（`PUT /proxies/proxy`；AI 专用分组走 `umbra switch --group ai` → `PUT /proxies/ai`）
  与分流模式切换（`umbra mode`，实时 PATCH Clash `/configs`）

**必须重启（预检 → 最短空窗 → 健康检查 → 失败回滚）**

端口 / listen、TUN 开关与参数、DNS 服务器与 hosts、节点增删与凭据、日志级别、实验特性、
`cn_direct` / `ad_block` / `block_quic` 这类**改变规则骨架**的开关（规则顺序变了，规则集换不掉）。

`umbra apply` 就是按这个矩阵工作的：

```
umbra apply --dry-run   # 只算差异：不改 config.json / applied.json（预检临时文件会删掉）
umbra apply             # 能热的当场热；剩下必须重启的列出来，退出码 3
umbra apply --restart   # 允许重启：先 sing-box check 新配置 → 停 → 起 → 健康检查
```

重启失败会自动用 `runtime/rollback-config.json` 把旧配置起回来，并明说「已回滚」；
新配置连 `sing-box check` 都过不了时，内核**一次都不会停**。热路径也有预检：写盘前先跑
`sing-box rule-set compile`，写盘后扫日志里的 `reload rule-set <tag>:` 报错（成功是静默的），
一旦内核拒收就把旧内容写回去 —— 否则坏文件会让下一次重启直接起不来。

代价与事实：代理模式空窗约 0.2–0.7s，TUN 模式 1–3s，`--json` 里的 `downtime_ms` 是实测值。
升级后第一次跑 `apply` 时，`baseline_from_running()` 会先用运行中的进程参数、API 状态和磁盘
证据推断内核实际载入的是哪份配置并**自动建立基线**，能推断出来就不无谓重启；推断不出来才要求
`apply --restart` 重启一次。`--dry-run` 只做推断（`persist=False`）和差异计算，**不写
`applied.json`、不碰 `config.json`**。`status` 与 `doctor` 都显示「有改动还没生效」和规则集漂移。

退出码契约（脚本/App 只看它，不要解析文案）：`0` 全部生效；`3` 热的部分已生效，或 dry-run
检出「有改动必须重启」；`1` 未发生重启且未完成全部应用（没校验过 / 没有 root / 内核拒收等；
热路径可能已部分生效，以 `--json` 的 `applied`/`state` 为准）；
`4` 重启失败但已回滚到旧配置；`5` 重启失败且内核当前已停（需要 `umbra up`）。
`reload --json` 保留向后兼容字段 `reloaded`（是否真的热生效或重启）与 `reason`（即 `state`），
老客户端不用改也能读。

## Mac 客户端（Umbra.app）

Tauri 2 + React 原生菜单栏客户端：概览、节点、连接、流量、规则、日志、设置，外加一个菜单栏面板和 AI 助手（⌘K，自然语言排障与分流建议，支持 LLM 与 MCP 配置）；TUN 等特权操作通过一次性安装的 root 助手免密执行。

```bash
cd macos
pnpm install
./scripts/dev-mock.sh     # 浏览器 + mock，不需要内核
./scripts/dev.sh          # Tauri 窗口 + 真实数据
./scripts/build.sh        # 构建并安装到 ~/Applications/Umbra.app
```

设计规范见 [macos/DESIGN.md](macos/DESIGN.md)，静态预览 [macos/design/preview.html](macos/design/preview.html)，详细说明 [macos/README.md](macos/README.md)。

## 目录结构

```
Cargo.toml              Rust workspace 根：统一版本号（[workspace.package] version）与成员列表
crates/
  umbra-cli/         唯一可执行入口（[[bin]] name = "umbra"），汇总所有子命令
  umbra-core/        配置模型、sing-box 配置渲染、apply、规则集、Clash API、日志分析、路径
  umbra-sys/         原生平台控制（系统代理/DNS/TUN/权限）与特权助手 helper
  umbra-sub/         订阅拉取、分享链接解析、Clash YAML、去重、测速
  umbra-ai/          AI 解锁检测、分流建议、自然语言排障、MCP stdio server
  umbra-ops/         测速/调参/规则更新/统计/备份/快照/更新/体检/看门狗/VPS 监控
macos/                  Tauri 2 macOS 桌面端（React + Rust 后端）
nodes.json              节点与 client 配置（0600，含凭据，不入库）
subs.json               订阅列表（不入库）
bin/sing-box            内核二进制（39M，不入库；umbra setup 从 v2rayN 目录复制）
assets/srss/*.srs       geosite/geoip 规则集（不入库；umbra rules update 生成）
runtime/                config.json、pid、日志、cache.db、DNS/系统代理备份（不入库）
backups/                umbra backup 的归档（tar.gz，含 nodes/subs/runtime 配置；不入库）
.snapshots/             umbra snapshot 的程序本体快照（升级/回滚用；不入库）
launchd/                macOS 守护任务模板（__ROOT__ 占位）+ install.sh
systemd/                Linux 守护任务模板（.service/.timer，__ROOT__ 占位）+ install.sh
install.sh              顶层安装器：检测 OS/架构/init/依赖，安装原生二进制、升级、回滚、卸载
get.sh                  curl | bash 引导安装（UMBRA_BASE_URL 可换下载源）
build-release.sh        打发布包：cargo build --release --bin umbra → tar.gz + .sha256 + latest.txt
migrate-to-umbra.sh     一次性迁移脚本：把旧 proxyctl 安装与守护任务迁到 umbra（以登录用户运行，不要 sudo）
monitor-vps.local.example.json  VPS 连接信息示例（真实值放 monitor-vps.local.json，不入库）
monitor-vps.local.json  真实的 VPS 地址/SSH 端口/trafficStats secret（0600，不入库）
tests/                  共享测试夹具（tests/fixtures/ 供各 crate 的 Rust 测试引用；测试代码在各 crate 内）
TUN.md                  TUN / DNS 接管的设计与踩坑记录
```

> 运行时只有单个原生二进制 `umbra` + `bin/sing-box` + 规则集资源，**不需要 Python 或任何 Python 包**。
> `umbra watchdog` / `umbra monitor-vps` 等原先的独立脚本现在都是 `umbra` 的内置子命令。

所有路径都相对仓库根目录计算，**整个目录可以整体搬家**，搬家后按下面三步收尾即可。

## launchd 守护任务

`launchd/*.plist` 是模板，只含 `__ROOT__` 占位符；`install.sh` 按仓库当前位置渲染到 `~/Library/LaunchAgents` 并加载。
模板直接调用原生二进制 `__ROOT__/umbra`，看门狗与 VPS 监控分别是 `umbra watchdog` 与 `umbra monitor-vps`。
仓库搬家后重跑一次，不要手改 `~/Library` 里的副本。

```bash
bash launchd/install.sh            # 安装 / 重装常驻维护任务（不含 autostart / helper）
bash launchd/install.sh status    # 查看加载状态、路径是否匹配当前仓库
bash launchd/install.sh uninstall # 只卸载本脚本管理的常驻维护任务（不含 autostart / helper）
```

`launchd/install.sh` 只管理 6 个常驻维护任务，不含 `com.zc.umbra.autostart`（开机自启用
`umbra agent install` / `umbra agent uninstall`）与 `com.zc.umbra.helper`（root LaunchDaemon，用
`sudo umbra helper install` / `sudo umbra helper uninstall`）；装了这两项时需另跑对应命令。

| Label | 频率 | 作用 |
| --- | --- | --- |
| `com.zc.umbra.repair` | 登录时 | DNS 自救：TUN 没跑却把 DNS 指向 TUN 时自动还原 |
| `com.zc.umbra.watchdog` | 每 2 小时 + 登录 | 自愈：内核未运行自动拉起、系统代理/TUN DNS 自动纠正、节点故障切换、到期订阅更新；全挂则告警 |
| `com.zc.umbra.monitor` | 每小时 | VPS 流量/服务健康/线路延迟巡检 |
| `com.zc.umbra.monitor-speed` | 每周一 05:10 | 额外做一次 10MB 测速（消耗流量） |
| `com.zc.umbra.stats` | 每 5 分钟 | 采样流量与连接历史（`umbra stats --sample`） |
| `com.zc.umbra.update` | 每日 | 自动检查并安装更新（`umbra update --auto`，失败自动回滚） |

`umbra watchdog` 的自动恢复范围：内核没跑时自动拉起（非 TUN 直接 `up`；TUN 优先走特权助手，失败退
`sudo -n up --tun`），非 TUN 下检测到系统代理被关闭时自动重新打开，TUN 下系统 DNS 未全部指向 TUN 时自动纠回。
节点首次探测失败后会快速复核 3 轮，3 轮全部失败才确认故障并切换（优先偏好节点与主用 hy2）。
自动故障切换离开偏好节点后会保留原偏好并记录待切回，后续任意一次巡检（包括默认 2 小时周期，冷却期外）发现偏好节点恢复健康即切回；
待切回期间偏好仍不可用或不在节点列表时继续使用当前备用节点且不覆盖偏好；无待切回标记时若偏好已失效（节点被删除/禁用/改名）则把偏好更新为当前节点。
手动 `umbra switch` 会更新偏好并清除待切回，不会被旧偏好切回。
节点正常时自动更新到期订阅，成功不弹通知，失败才告警。

日志：`runtime/launchd-*.log`、`runtime/watchdog.log`、`runtime/monitor.log`；
`stats` 采样输出在 `/tmp/umbra-stats.log`，`repair` 的输出在 `/tmp/umbra-repair.log`。

## 维护

```bash
./umbra rules update          # 规则集过期时（含广告规则集，自动走 geo db 导出）
./umbra tune                  # 换了线路/服务端后重测 hysteria2 带宽
./umbra sub update --all      # 订阅节点更新
cargo test --workspace           # Rust workspace 测试
bash -n install.sh get.sh build-release.sh migrate-to-umbra.sh launchd/install.sh systemd/install.sh
plutil -lint launchd/*.plist     # macOS plist 模板语法检查
```

## 贡献须知（踩过的坑）

**写 shell 脚本时，`$VAR` 后面紧跟中文必须写成 `${VAR}`。** macOS 自带的 bash 3.2
按字节扫描变量名，会把 UTF-8 多字节字符（如 `，` `（`）当成合法变量名字符吃进去，
于是 `"$INIT_SYS，不装定时任务"` 变成引用一个叫 `INIT_SYS，` 的变量，在
`set -u` 下直接 `unbound variable` 退出。这个坑在 `install.sh` / `get.sh` /
`build-release.sh` 里各踩过一次，排查时极难看出（报错信息把变量名和中文混在一起）。

**别把 clash API 的 204 当成"配置已生效"。** sing-box 1.12.x 的
`experimental/clashapi/configs.go` 里，`PUT /configs` 的整个实现就是
`render.NoContent(w, r)` —— 不读 `path`、不校验、永远回 204，连一个不存在的配置文件
也照收。所以"HTTP 成功"在这里是假信号：`umbra reload` 老版本看到 204 就打印
「✔ 配置已热重载」，实际上内核一个字节都没换（TUN 里改完 route/dns 规则，流量仍走旧规则）。
现在的做法：**不再依赖 `PUT /configs`**。会变的东西（分流名单、规则集）搬进本地 rule-set
文件，靠内核自己的 fswatch 热换；不会变的（inbounds / DNS 服务器 / outbounds / 规则骨架）
走 `apply` 的「校验 → 最短空窗重启 → 健康检查 → 失败回滚」，并如实打印停机毫秒数。
`PUT /configs` 只保留一个能力探测（`reload_supported()`），用来在 `status` / `doctor` 里说明
「这个内核没有整体热重载」。同理，`wake` 不再声称"已重载传输层"——没有这个接口，
它现在只压日志，加 `--restart-if-unhealthy` 且探测确实不通时才预检重启。

其余约定：

- `umbra` 是单一原生 Rust 二进制，**零 Python 运行时依赖**；所有子命令（`helper` / `watchdog` / `monitor-vps` / `mcp` / `sub` / `check-ai` / `advise` / `ask` / `ai-config`）都编译在这一个二进制里。
- 数据文件（`nodes.json` / `subs.json` / `runtime/`）绝不进 `update` 的替换列表，也不进快照。
- 新增对外命令时要一起加 `--json`（脚本化用）与对应回归测试。
- 改 `launchd/` 或 `systemd/` 模板时只用 `__ROOT__` 占位符，直接调用 `__ROOT__/umbra <子命令>`，不要写死绝对路径，也不要再引入 Python 解释器占位符。
- 提交前跑：`cargo fmt --check`、`cargo test --workspace`、`cargo build --release --bin umbra`、
  `plutil -lint launchd/*.plist`、`bash -n` 全部 sh。

## 搬家 / 迁移清单

1. 整体移动目录（同一磁盘内 `mv`，不会打断正在运行的内核）。
2. `./umbra gen`：重新生成 `runtime/config.json`，把规则集/cache 的绝对路径刷新到新位置。
3. `bash launchd/install.sh`：按新路径重渲染并重载本脚本管理的常驻维护任务（如装了开机自启 / 特权助手，另跑 `umbra agent install` / `sudo umbra helper install`）。
4. 可选：`sudo ./umbra down && sudo ./umbra up --tun`，让内核进程的启动参数也指向新路径。
5. `./umbra status && ./umbra doctor` 验证；`bash launchd/install.sh status` 确认路径匹配。

## 安全约定

- `nodes.json`、`subs.json` 含节点凭据 / 订阅地址，已在 `.gitignore` 中排除，**不要提交**。
- `monitor-vps.local.json` 含 VPS 地址、SSH 端口和 trafficStats secret，同样排除；仓库只放
  `monitor-vps.local.example.json` 占位示例，首次使用复制成 `.local.json` 并 `chmod 600`。
- `runtime/` 内有生成的 config、日志、DNS 备份，同样不入库。
  `runtime/config.json` 含全部节点密码/uuid 明文，由 `write_config` 以 **0600** 原子创建；
  `runtime/api_secret`（0600）是 clash api 的 Bearer token，`doctor` 会检查两者是否泄漏。
- clash api 默认**需要鉴权**（`experimental.clash_api.secret`，取自 `runtime/api_secret`）：
  只绑 `127.0.0.1` 不足以防同机进程和浏览器 DNS rebinding 读写代理状态。
  `umbra` 自己的 `api_get/api_put`、`umbra sub` 的实测实例都会自动带 token。
- `bin/sing-box`、`assets/srss/` 是可再生成的二进制资产，不入库；换机后跑 `./umbra setup`。

## 更新记录

> 说明：以下 0.3.6 及更早条目中的 `.py` 文件名是迁移前 Python 实现的历史名称；现已全部合并进单一 Rust 原生二进制 `umbra`，发布包与运行时不再包含任何 Python 文件。

### 0.4.2（2026-12-24）

- **清理公开历史**：重写 git 历史，把测试夹具与 mock 中的 VPS IP 替换为文档保留地址 `203.0.113.10`。
- **修复 systemd 任务状态**：`systemd/install.sh status` 不再误报不含 `__ROOT__` 占位符的 timer 路径不匹配。

### 0.4.1（2026-12-24）

- **修复默认更新源与安装地址**：仓库更名为 `tungoldshou/umbra`，`umbra update` 默认源、`get.sh`
  与相关测试夹具由不存在的 `github.com/zc/umbra` 改为 `github.com/tungoldshou/umbra`。

### 0.4.0（2026-12-24）

- **项目更名为 Umbra**：`proxyctl` → `umbra`，覆盖 6 个 Rust crate、CLI 命令与二进制名、Tauri 应用
  （`Umbra.app` / `com.zc.umbra.client`）、设置目录（`~/Library/Application Support/Umbra`）、
  特权助手（`/opt/umbra-helper`、`/var/run/umbra-helper.sock`、`com.zc.umbra.helper`）以及
  launchd / systemd 任务名（`com.zc.umbra.*`、`umbra-*.service`）。
- **发布包与安装脚本**：产物改为 `umbra-<ver>-<os>-<arch>.tar.gz`，`get.sh` / `install.sh` /
  `build-release.sh` 同步更新；新增 `migrate-to-umbra.sh` 供旧版一次性迁移。

### 0.3.6（2026-11-24）

- **新增 `umbra apply`（`reload` 变别名）**：把「应用配置」做成诚实的分层 reconciler。
  能量化的都量化了：`runtime/applied.json` 记住内核真正载入的配置与规则集哈希，
  `diff_plan` 逐段比对出「能热」与「必须重启」，`--dry-run` 只看不改，`--json` 给脚本用。
- **动态名单文件化 → 真热**：`proxy_domains` / `direct_domains` 不再内联进 route/DNS 规则，
  改成 `runtime/rulesets/pc-*.json`，规则骨架恒定，增删域名不再需要重启（TUN 模式也免 root）。
  内核靠 fswatch 监听父目录，原子替换与原地重写都能触发；写坏内容时内核保留旧规则并打一行
  `reload rule-set` 错误，umbra 抓到后把旧内容写回。
- **冷改动走预检重启**：先 `sing-box check`（不碰运行中的 config.json）→ 停 → 起 →
  `/version` + `/proxies` 复核 → 失败用 `runtime/rollback-config.json` 回滚并如实说「已回滚」。
  校验不过时内核一次都不停。
- **退出码定死**：`0` 全部生效、`3` 热已生效或 dry-run 检出待重启、`1` 未发生重启且未完成全部应用
  （热路径可能已部分生效，以 `--json` 的 `applied`/`state` 为准）、
  `4` 重启失败已回滚、`5` 重启失败且内核已停。脚本与 App 据此判断，不再靠人读文案。
- **`wake` 诚实化**：删掉「热重载传输层」那条假路径（内核根本没有这个接口），改为默认只压日志，
  `--restart-if-unhealthy` 时先测延迟，失败后隔 2s 复测一次，两次都不通才预检重启；重启把内核
  弄停时在 `wake.json` 记 `needs_recovery`，下次 `wake --restart-if-unhealthy` 会尝试恢复启动。
  JSON 的 `ok` 如实反映重启结果，`reloaded` 只在真重启时为 true。
- **`status` / `doctor` 暴露待生效改动**：显示「有改动还没生效」、规则集漂移、内核热能力
  （规则集 fswatch 可用 / `PUT /configs` 不可用）；`doctor --fix` 能直接跑一次 `apply --restart`。
- **`rules update` 报换载结果**：换掉 .srs 后等 1.2s 扫日志，成功打印「内核已换载（没重启）」，
  被拒则打印内核原文，不再一律「重启内核后生效」。
- **新增 `tests/test_apply.py`**（打桩不碰真机 + 真内核校验）：规则集语义、原子写幂等、
  diff 分类、快照与回滚语义、热应用预检/写回、预检重启与回滚、apply 锁、日志解析；
  重写 `test_tun.py` 的 F33/F34 与唤醒自愈区块，CI 一并跑。
- **特权助手同步受信任内核**：安装助手代码副本时把 `bin/sing-box` 一并复制到
  `/Library/Application Support/umbra/code/bin/sing-box`（root:wheel，0755）；
  子进程通过 `UMBRA_TRUSTED_CORE` 指向它，`core_path()` 会校验属主/权限/非符号链接，
  不再执行用户目录里可被替换的二进制。助手 `run_command` 的 `ok` 改为严格按退出码判定
  （`doctor` 除外——它 rc 非零只表示检出了问题）。

### 0.3.5（2026-11-22）

安全加固与一批「看起来成功、实际没生效」的修复（特权助手需重装一次才全部生效）：
- **特权助手不再执行仓库里的脚本**：`helperd.py`、`umbra`、`subcmd.py`、`urilib.py`
  安装时复制到 `/Library/Application Support/umbra/code`（root:wheel，他人不可写），
  launchd 与子进程都只跑这份副本；执行前校验属主是 root。以前任何能改仓库文件的进程
  都能让 root 执行任意代码。
- **补掉本地提权**：`handback()` 改为 `O_NOFOLLOW` 打开 `runtime/`、后续 stat/chown 走
  `dir_fd`，只处理普通文件且硬链接数为 1。此前把 `runtime` 换成指向 `/etc` 的符号链接，
  一次普通请求就能把 `/etc/sudoers` 的属主改成发起者。
- **连接鉴权前移到并发门控之前**：任意 staff 用户开 8 条空连接不再能让 GUI 一直「助手正忙」。
- 安装/卸载助手失败不再留下半装状态：bootstrap 失败回滚 plist/state/代码副本，卸载时
  `bootout` 失败则不删任何文件。
- `restart` 补 root 守卫：非 root 重启 TUN 内核会先还原 DNS 再拒绝，不再出现
  "utun9 没了但 DNS 还指着 172.19.0.2" 的整机断解析。
- 面板 TUN 开关不再说谎：内核没跑时显示「已配置（内核未运行）」且开关禁用；
  TUN 运行中禁止一键卸载助手。
- `get.sh` 拿不到 `.sha256` 时默认拒绝安装（`--allow-unsigned` 可显式放行），并拒绝明文 http 源。
- 配置/DNS/系统代理备份损坏时改为「留档 + 明确告警」，不再静默清空覆盖。
- 日志被截断后只回读尾部 256KB；`/traffic` 长连接不再被 6 秒总超时掐断（采样不再丢约 14%）。

### 0.3.4（2026-11-05）

- **修掉 `umbra reload` 的假成功**：sing-box 1.12.x 的 clash API `PUT /configs` 是空实现
  （`experimental/clashapi/configs.go` 里只有 `render.NoContent`），不读配置、永远回 204。
  老代码只看状态码就打印「✔ 配置已热重载」，实际内核一个字节都没换。现在先拿一个不存在的
  路径探测内核能力，真实现才 PUT，并用 `GET /proxies` 复核启用/停用节点；不支持时非零退出、
  `--json` 回 `{"ok": false, "reloaded": false, "reason": "noop"}`，并提示重启内核
  （App 菜单栏「重启内核」走特权助手，免 sudo；或 `sudo umbra restart`）。
- **`umbra wake` / `allow` / `deny` 同步不再谎报**：唤醒自愈在空实现内核上如实回
  `reloaded: false` + skipped 原因，不再写「已重载传输层」日志标记；改分流名单后不再打印
  「新规则立刻生效（内核没重启）」，只说配置已写入、要重启内核才生效。
- **延迟口径与色阶对齐**：`umbra test` / `monitor` 报的是「经代理完整握手 ≈ 3×RTT」，
  不是网络 RTT（洛杉矶 ~400 ms 属正常），表头与注释已写明；macOS 客户端 `delayTone`
  阈值从 `<100/<200/<400/≥400` 改为 `<250/<450/<800/≥800`，不再把正常节点判红。
- **`stats --sample` 改真测**：以前读 `/proxies` 的 history，只有手动测速才更新，空闲时画出
  一条恒定的陈旧延迟线（曾长期显示 527 ms）；现在每次都走 `delay_test` 现测。
- 回归测试补 `[F33]`（空实现必须报错、真实现才成功、回了 2xx 但节点没换也算失败）与
  `[F34]`（改名单后的文案），并同步更新唤醒自愈用例。

### 0.3.3（2026-10-30）

- **查清 2026-10-30 凌晨那 3,700 条报错**：全部来自 macOS 电池模式下的睡眠/唤醒抖动 —— 空闲 1 分钟就睡，
  系统每几分钟 DarkWake 一次；网卡一消失，排队中的 DNS / dial 整批报 `network is unreachable`、
  `no route to internet`，醒来后半死的 QUIC 连接再补 `can't assign requested address`、`stateless reset`。
  99.3% 的报错落在睡眠/唤醒前后 90 秒内，内核本身没坏，出口链路也一直是通的。
- **日志体积上限**（`nodes.json → client.log_max_mb`，默认 8MB，0 = 不限制）：原来的轮转只在
  `umbra up` 时做，连着跑一个月都不触发，日志就这样长到 22MB。新增 `umbra log-trim`，
  可以**原地截断**（内核一直握着 inode，rename 只会让它继续写进已删除的旧文件）：候选尾部按整行
  起点裁齐，截断处留一行 `--- log trimmed ... ---` 说明丢了多少；`up` 与看门狗每轮都会顺手压一次。
- **唤醒自愈**（`umbra wake`）：热重载配置重建 hy2 的 QUIC / DoH 的 http2 连接，顺手压日志；
  20 秒内重复唤醒不重复重载（一次睡眠后 DarkWake 会连着来），结果写进 `runtime/wake.json`。
  客户端 App 用**墙钟跳变**检测睡眠（进程睡着时 `Instant` 停走、`SystemTime` 照走，1s 心跳看到
  跳变 ≥5s 即判定），醒来自动调一次并推 `power` 事件给前端弹「已从睡眠恢复」。全部走用户级
  clash api —— 不需要 root，也不碰特权助手。
- **发版当天实测（2026-10-30 14:20）**：
  - 助手从 0.3.2 重拉到 0.3.3 走 `launchctl kickstart -k system/com.zc.umbra.helper`，需要 root
    （非 root 直接 `Operation not permitted`）；launchd 按 `KeepAlive` 重拉后 **< 1 秒** socket 即可连接
    （新进程启动与 socket birth 落在同一秒，pid 49863 → 23206），App 的 15s ping 同一秒恢复，
    重启后审计日志 `"ok": false` 记录数为 0。从授权框到 `helper status` 报 0.3.3 共 6.7 s，
    其中 6.2 s 是等系统授权框输密码，不是启动耗时。
  - 唤醒路径不经过助手，实测：冻结 App 进程 6 秒再解冻，`runtime/wake.json` **270 ms** 后更新
    （`slept: 6, reloaded: true`）；`umbra wake --gap 6` 单独跑 **0.20 s**；等 1s 心跳的最坏情况约 1.2 s。
    日志里对应两行 `--- wake ...：睡了 6s，已重载传输层 ---`，内核 pid 未变（热重载不重启进程）。

### 0.3.2（2026-10-23）

- **查清并结案残留的 `bad rdata`**：限端口之后 53 端口上还剩零星 `bad rdata` / `buffer size too small`，
  查到最后不是某个客户端的问题，而是 **sing-box sniff 按 UDP 会话判协议**：同一个 socket 先发过一条
  合法 DNS 查询，会话就被标记成 `dns`，之后在这个会话上发的任何报文都会继续走 `hijack-dns` →
  `miekg/dns Unpack`，于是报 `bad rdata`。畸形包单独发（新 socket）永远复现不出来，必须先发合法查询。
  包被丢弃，不进代理、不泄漏；配置层面消不掉（去掉 `hijack-dns` 就没 DNS 分流和广告拦截了）。
  详见 [TUN.md](TUN.md)。
- **日志分类**：`umbra log --errors` 把这类单独列成「会话级 sniff 噪音」并附归因；`doctor`
  同样单独统计、**不再计入待处理项**。真正可能指向故障的 DNS 失败（`exchange failed ... timeout`、
  `connection reset by peer`）仍然算真实报错。`_log_is_noise` / `_log_known` 改成大小写不敏感
  （签名里是 `DNS` 大写，原来的匹配串是小写，导致永远匹配不上）。
- **`doctor` 的日志检查只看最近 60 分钟**（`log_errors(recent_min=...)`）：内核启动头几秒常有一批
  「旧连接还没断干净」的超时，十几小时后再体检不该把它们顶成待处理项。`umbra log --errors`
  仍然看整段运行，两个视角互不替代。

### 0.3.1（2026-10-23）

- **`umbra reload`**：走 clash api 的 `PUT /configs?force=true` 热重载配置 —— 内核进程不重启、已建立的连接不断、**不需要 root**。TUN 模式下改完分流规则想立刻生效时，这是唯一不用 sudo 的路子（`restart` 要 root，因为它得重新建 utun）。`--json` 可用。
- **`allow / deny / route` 改完自动热重载**：以前只提示「跑 umbra restart 生效」，现在是就地重载并打印「新规则立刻生效」；`--restart` 仍保留完整重启。
- **`doctor` 增加 Gatekeeper 检查**：内核二进制带 `com.apple.quarantine` 时算待处理项（`--fix` 自动 `xattr -d`）；只是「未公证」（adhoc/linker-signed、`spctl` 拒绝）时只作提示、不计入失败 —— 未公证不影响 umbra 自己启动内核（`Popen` 直接 execve，不走 LaunchServices），只影响 Finder 双击 / `open`，那类启动会被拦并弹「未打开"sing-box"」。

### 0.3.0（2026-10-23）

分发与升级：
- **平台抽象层**：`platform_os()/platform_arch()/init_system()`；TUN 接口名平台化（macOS `utun9` / Linux `umbra-tun`）；系统代理 Linux 走 gsettings，非 GNOME 写 `~/.config/umbra/env.sh` 并**明确提示无法全局生效**；DNS 接管 Linux 走 `resolvectl`，回退 `resolv.conf`。
- **版本快照**：`umbra snapshot create/list/verify/restore`，快照落在 `.snapshots/`，保留 5 份；内核二进制用硬链接省 32MB，脚本本体真实拷贝（否则原地改文件会污染快照）；回滚逐文件 sha256 校验 + `os.replace` 原子替换。
- **升级**：`umbra update`，发布源支持本地目录或 http(s)；校验 `.sha256` + `MANIFEST.json` 的 os/arch/逐文件哈希；**拒绝归档路径穿越**；升级前自动快照，健康检查失败自动回滚并把旧内核拉起来。
- **健康检查尊重用户状态**：配置校验无副作用先跑；只有升级前内核本来在跑**且当前用户停得掉它**才重启验证 —— root 起的 TUN 内核在非 root 会话里停不掉，此时降级为「只校验配置 + 提示 sudo restart」，而不是让升级半途 die。
- **自动更新**：`launchd/com.zc.umbra.update.plist`（每天一次 `umbra update --auto`），失败自动回滚；`doctor --check-update` 顺带查新版本，`doctor` 还会检查快照是否损坏。
- 分发产物：`build-release.sh` 产出 `tar.gz + .sha256 + latest.txt`；`get.sh` 支持 `curl | bash` 安装（`UMBRA_BASE_URL` 可换源）；顶层 `install.sh` 检测 OS/架构/init 系统/依赖并支持 `--rollback/--uninstall`。

- **0.2.1**（2026-10-23）：补齐遗留项。
  - 新增 `umbra backup` / `umbra restore`：把 `nodes.json`、`subs.json` 和
    `runtime/` 下的配置类文件打成 `backups/umbra-<时间戳>.tar.gz`（0600，默认留 10 份）。
    `restore` 会先自动备份当前状态再还原，并拒绝归档里的 `../` 路径穿越。
    README 此前声称有 `backups/` 归档但代码里根本没实现，这次补上。
  - `explain` / `route` / `allow` / `deny` / `switch` 补 `--json`（此前只有
    `status` / `list` / `test` / `doctor` / `stats` 支持，脚本化时这几个命令只能解析文本）。
  - `subcmd.py` 不再硬依赖 PyYAML：内置 `mini_yaml_load()` 兜底解析 Clash 订阅的
    YAML 子集（嵌套映射、`- ` 列表、行内 `[a,b]` / `{k: v}`、引号标量、注释），
    输出与 `yaml.safe_load` 一致。装了就仍用 PyYAML。修掉 README「零第三方依赖」的自相矛盾。
  - 修 `backup` 同一秒内连续调用会互相覆盖归档的问题（`restore` 前的自动备份会踩到）。
  - 修 README 命令表里 `agent install` 重复且描述停留在已废弃的 `com.local.proxyctl`。

- **0.2.0**（2026-10-23）：新命令 + 规则加固。
  - `umbra explain <域名>`：解释域名命中哪条规则、走代理还是直连。与真实配置共用
    同一份 `build_rules()`（从 `render_config` 抽出来的），不会因为两处维护而走样。
  - `umbra allow / deny <域名>`：一键改显式分流名单，两个名单**互斥**——同名同时出现在
    两处时 proxy 规则在前，会让「加直连」看起来生效其实没有。`--restart` 立即生效。
  - `umbra route [list|rm|clear]`：查看 / 清理显式名单。
  - `umbra stats`：实时流量、活动连接、按出口分布 + 采样历史（延迟、累计流量、区间变化）。
    `--sample` 采样落盘（0600）、`--json` 机读、`--reset` 清空。新增 launchd 任务每 5 分钟采一次。
  - `umbra doctor --fix`：自动修可修项（规则集缺失、DNS 没指向 TUN、config/日志权限、
    clash api 裸奔、系统代理备份残留）。每项独立执行，一个失败不影响其余。
  - `status / list / test / doctor / stats` 支持 `--json`（`doctor --json` 只吐一个 JSON，不混过程行）。
  - **hijack-dns 限定 53 端口、mDNS(5353)/LLMNR(5355) 改为直连**：原来没有端口限制，
    凡 sniff 判成 dns 的流量都被交给 DNS 模块解包，非标准报文会刷出
    `bad question name: dns: bad rdata`（实测 267 条）。定位过程见 [TUN.md](TUN.md)。
  - 开机自启统一为一套机制：`umbra agent install` 改用 `launchd/` 模板 + 现代
    `launchctl bootstrap`，TUN 模式下非 root 会明确放弃而不是静默降级成系统代理。
  - `subcmd.py`：测试端口按 pid 派生（原来写死 11908/11913，重复运行会互踢）；
    临时内核改为轮询等端口就绪（原来固定 `sleep 2.5`，慢机器会 401）。
  - 新增 `.github/workflows/test.yml`：语法检查、回归测试、凭据泄漏检查、plist 校验。

- **0.1.3**（2026-10-23）：安全与健壮性补丁。
  - `runtime/config.json` 改为 0600 原子写（原来 0644，同机其他用户可读全部节点凭据）。
  - clash api 增加 `secret` 鉴权（token 存 `runtime/api_secret`，0600），临时实测实例同步带 token。
  - 系统代理改为**真还原**：`sysproxy on` 首次接管前备份 web/secure/socks 三类 + bypass，
    `sysproxy off` 按网卡逐项还原（原来只写备份不读，用户原有代理配置会永久丢失）；还原失败的网卡保留备份并提示重试。
  - `doctor` 补 4 项检查（TUN 是否真接管、系统 DNS 是否指向 TUN、`config.json` 权限、clash api 是否裸奔），
    并且**日志真实报错现在计入待处理项**（原来 80 条报错后仍打印「体检通过」）。
  - 新增 `umbra log --errors`：按类别聚合本次运行的报错，自动区分「网络切换噪音」
    （network unreachable / no route to internet / missing default interface 等内核自愈项）与真实报错。
  - 内核日志改为**按天归档** `runtime/sing-box-YYYY-MM-DD.log`，保留最近 7 份（原来 >5MB 才覆盖成单个 `.log.1`，
    实际等于不轮转，日志涨到 4MB/近 2 万条 ERROR）。
  - `sudo umbra up --tun` 写出的 `runtime/` 文件（`api_secret`、`config.json`、pid、日志、DNS/系统代理备份）
    按 `SUDO_UID` 交还属主：否则这些 0600 文件归 root，普通用户随后跑 `test`/`switch` 读不到 token，clash api 一律 401。
  - 内核日志改为 0600：日志里的 `exchange failed for <域名>` 等于访问记录，0644 时同机其他用户能读。
  - `nodes.json` 改为「写临时文件 + 原子替换」，写一半崩溃不再毁掉含全部节点凭据的配置。
  - `watchdog.py` / `monitor-vps.py` 不再硬编码 10808，改为读 `runtime/overrides.json` → `nodes.json` → 默认值
    （用 `up --port` 改过端口后，看门狗原来会一直探测没人监听的端口、误判全挂并乱切节点）。
  - `load_cfg` 改为深合并：嵌套的 `client.tun` 只写 `{"enabled": true}` 时不再把 `dns_addr` / `block_ipv6` 默认值抹掉。
  - 导入 wireguard 节点时明确提示「暂不支持」并跳过（原来导入成功，等 `gen`/`up` 才崩）。
- **0.1.2**（2026-10-22）：`monitor-vps.py` 的 VPS 地址、SSH 端口与 trafficStats secret 从源码移到
  `monitor-vps.local.json`（不入库，可用 `UMBRA_VPS_*` / `UMBRA_STATS_*` 环境变量覆盖），
  仓库只留 `.example.json` 占位；缺配置时给出明确提示而不是拼出无效 SSH 命令。
- **0.1.1**（2026-10-22）：DNS 分流细化（`direct_domains` 提到 `geosite-gfw` 之前，与路由层对齐）；
  新增广告拦截 `client.ad_block`（默认开：DNS 回 NXDOMAIN + 路由 reject，误杀可用显式名单放行）；
  TUN + `block_ipv6` 时 DNS `strategy=prefer_ipv4`；`rules update` 在 `.srs` 直链下架时回退 geo db 导出；
  补广告拦截 / 规则集回退的回归测试；旧版本与旧节点备份归档到 `backups/{root,runtime}/`。
- **0.1.0**：TUN/DNS 防泄漏、系统代理、节点热切换、订阅管理、测速与带宽调参、launchd 守护任务。

## 迁移记录

- **2026-10-22**：从 `~/Projects/test/proxyctl`（临时目录）迁移到 `~/Projects/proxyctl`，纳入 git 管理；
  5 个 launchd 任务改为仓库内模板 + `launchd/install.sh` 渲染安装；`runtime/config.json` 重新生成。
- **2026-12-24**：仓库目录由 `~/Projects/proxyctl` 改名为 `~/Projects/umbra`，同步重装 launchd 任务与特权助手。
