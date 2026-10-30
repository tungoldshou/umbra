# ProxyCtl for macOS · 设计规范 v1

> 版本：0.3.3 · 2026-10-30 · 设计负责人维护
> **唯一事实来源**：`macos/src/styles/tokens.css`（颜色/尺寸/动效）、`macos/src/styles/ui.css`（组件原语）。
> 本文只解释「为什么」与「怎么用」，数值一律以 token 文件为准，不要在这份文档里抄一份数值然后各改各的。
> 可视稿：`macos/design/preview.html`（`file://` 直接打开，无网络请求、无外部字体），深浅两套主题在同一页切换。
> 图标源文件：`macos/design/icon.svg`（App 图标）、`macos/design/tray-template.svg`（菜单栏模板）。

---

## 0. 一句话

**极光控制台**：石墨底、发丝线、克制的光。深色是第一设计面，浅色是它的白天版本，不是另一套设计。

三条硬边界，越界就不像这个产品了：

1. **不要彩色大块**。彩色只允许出现在 ≤ 10% 面积的元素上：主按钮、当前节点、状态点、图表曲线、图标里的信号弧。
2. **不要纯黑**。卡片底是 `--card-grad`（3.5% 白到 1.2% 白的渐变），纯黑会把层次全部吃掉。
3. **不要装饰性动效**。动效只解释因果：谁出现、从哪来、状态变没变。

---

## 1. 设计原则

| # | 原则 | 落到实现上 |
|---|---|---|
| 1 | **深色优先** | 所有颜色先在深色下定稿；浅色是覆盖层，不允许出现只在浅色下成立的对比度 |
| 2 | **光只用来指路** | 极光渐变只出现在 hero 卡角落、状态光球、主按钮、图表曲线；一屏最多两处 |
| 3 | **数字要能被扫读** | 速率/延迟/字节一律 `--font-mono` + `tabular-nums`，右对齐，单位小一号、弱一档 |
| 4 | **一屏一个主按钮** | 主窗口右上角只有一个 `.btn-primary`；面板底部只有一个 `.btn-primary` |
| 5 | **状态用「点 + 文字」** | 颜色只是辅助，色弱用户也要能读懂；`.pill` 永远带文案，不能只有色块 |
| 6 | **发丝线优先于阴影** | 分组靠 `--line`（7% 白），浮起才用阴影，且只允许一层 |

---

## 2. 品牌与图标

### 2.1 App 图标 `design/icon.svg`

| 项 | 规格 |
|---|---|
| 画布 | 1024 × 1024，透明 |
| 主体 | 824 × 824 圆角方形，圆角 185，四周留 100px（Apple macOS 图标网格） |
| 底 | 石墨线性渐变 `#1a1f2b → #111520 → #07080d`，左上极光晕（accent 26%）、右上紫晕（accent-3 18%）、顶部 14% 白高光、1px 白色 10% 内描边 |
| 图形 | 圆心 `C=(392,660)` 的三段同心信号弧：r = 136 / 214 / 292，`stroke-width 46`，圆头，从 -100° 扫到 0°（向右上展开） |
| 弧色 | 内弧 `#b7c6ff → #7c9bff`，中弧 `#7c9bff → #2ed9c3`，外弧 `#2ed9c3 → #57b8e8 → #b274ff`（90% 不透明） |
| 中心点 | r = 58 径向渐变（白 → `#dce5ff` → `#9fb6ff`）+ r = 104 外发光（blur 26） |

**含义**：中心点是「本机」，三段弧是「往外走的信号」。不要给它加文字、加箭头、加地球。

导出（**只走 `scripts/icons.sh`，别手敲 magick**）：

```bash
cd macos && ./scripts/icons.sh
# icon.svg → design/icon-1024.png → pnpm tauri icon → src-tauri/icons/*（含 icon.icns）
# 渲染器优先 resvg / rsvg-convert / Chrome headless，并对结果做「非黑校验」
```

> ⚠️ 不要用 ImageMagick 直接渲染 `icon.svg`。本机 `magick` 的 svg delegate 指向未安装的
> `rsvg-convert` 时会**静默回退**到内置 MSVG 渲染器：渐变、外发光、投影全画成纯黑，
> 出来的 `icon-1024.png` 是个黑圆角方块，打进 `.app` 就是「这个 App 好像没有图标」。
> 2026-10-29 的图标事故就是这么来的；现在 `scripts/icons.sh` 渲染完会校验亮度/方差，
> 黑图直接失败退出，不会再静默打包。

### 2.2 菜单栏模板图标 `design/tray-template.svg`

菜单栏图标是 **template 图标**：纯黑 alpha，系统按菜单栏深浅自动反相，绝不能在菜单栏里出现彩色。

| 项 | 规格 |
|---|---|
| 画布 | 18 × 18 pt（导出 `tray-template.png` 18×18 / `tray-template@2x.png` 36×36） |
| 图形 | **只有两条弧** + 中心点。18px 下三条弧会糊在一起，所以省掉最内圈 |
| 弧 | 圆心 `(5,15)`，r = 6.2 / 11.0，`stroke-width 2.2`（18px 下会被抹平，所以从 2px 提到 2.2px），圆头 |
| 中心点 | r = 2.3 |
| 加载 | Tauri 里以 template 模式加载，系统自动反相 |

菜单栏同时显示速率文本时：图标与文本间距 6px，文本用 `tabular-nums`（否则每秒刷新会左右抖）。

### 2.3 应用内品牌标

侧栏顶部的 `.brand-mark` 是 **22 × 22 的石墨圆角方块 + accent 色信号弧**，深浅两套主题都保持石墨底 —— 它代表品牌资产，不跟随主题反相。旁边 `.brand-name` 13px/600，`.brand-ver` 用 mono 9.5px 弱化到 `--text-3`。

### 2.4 文案与语气

**像工具，不像客服。** 短句、动词开头、说清楚发生了什么和下一步做什么。

| 场景 | 这样写 | 不要这样写 |
|---|---|---|
| 状态 | `已连接` / `内核未运行` / `TUN 已接管` | `一切正常哦~` / `出问题了！` |
| 按钮 | `启动代理` / `测速全部` / `打开日志文件夹` | `确定` / `提交` / `点击这里` |
| 错误 | `DNS 解析失败，已回退到直连` + 提示「检查节点连通性」 | `Error: ECONNREFUSED`（把原始错误直接丢给用户） |
| 空态 | `还没有规则。添加一个域名，或先用 explain 查一下它走哪条路。` | `暂无数据` |
| 危险操作 | `卸载特权助手后，TUN 与系统代理需要每次输入密码。` | `确定要卸载吗？` |

- 不用感叹号、不用「请」「哦」「啦」，不卖萌；技术名词保持原样（TUN、DNS、hysteria2、sing-box）。
- 中英文之间不加空格，数字与单位之间不加空格（`8.4MB/s`、`454ms`、`2 小时 10 分`）。
- 时间一律 24 小时制 `HH:mm`；相对时间用「3 分钟前」「刚刚」，超过 1 天用日期。

---

## 3. 色彩

### 3.1 三层语义

```
表面层  --bg / --surface / --surface-2 / --surface-3 / --surface-raised
分隔层  --line / --line-strong / --line-soft / --hover / --hover-strong / --track
内容层  --text / --text-2 / --text-3 / --accent / --ok / --warn / --danger
```

**组件里不允许写死 hex**。唯一的例外是图表里的渐变停靠点（用 `--chart-*`）。

### 3.2 深色（默认）

| Token | 值 | 用途 |
|---|---|---|
| `--bg` | `#08090d` | 窗口底色（与 `tauri.conf.json` 的 `backgroundColor` 一致，避免启动白闪） |
| `--bg-deep` | `#050609` | 侧栏、井底 |
| `--surface` | `#0e1016` | 输入框、标本底 |
| `--surface-2` | `#141822` | 按钮、次级底 |
| `--surface-3` | `#1a1f2b` | hover / 选中底 |
| `--surface-raised` | `#171b25` | 弹层 / tooltip |
| `--surface-inset` | `rgba(0,0,0,.28)` | 图表底、进度槽、代码块 |
| `--line` | `rgba(255,255,255,.07)` | 发丝线：分隔、卡片描边 |
| `--line-strong` | `rgba(255,255,255,.12)` | 需要更明确的分界（输入框、浮层外框） |
| `--text` | `#f3f4f8` | 主文本（对 `--surface` 15.9:1） |
| `--text-2` | `#a3a9b8` | 次级文本（7.4:1） |
| `--text-3` | `#8b91a2` / `#606674` | 辅助文本（深色 4.6:1、浅色 4.8:1，仅 ≥ 11px 使用） |
| `--accent` | `#6c8cff` | 唯一强调色 |
| `--accent-2` | `#2ed9c3` | 上行 / 成功侧的青 |
| `--accent-3` | `#b274ff` | 只用于光晕，不做文字与描边 |
| `--ok` | `#33d6a6` | 运行中 / 低延迟 |
| `--warn` | `#f5c451` | 告警 / 中延迟 |
| `--danger` | `#ff6b6b` | 失败 / 高延迟 |

每个语义色都配了 `-soft`（12% 底）与 `-line`（20% 描边），`.pill-ok` 之类就是 `-soft` 底 + `-line` 描边 + 本色文字。

### 3.3 浅色覆盖（`[data-theme="light"]`）

不是简单反色，而是「把表面抬到纯白、把线换成冷灰墨」：

| Token | 深色 | 浅色 |
|---|---|---|
| `--bg` | `#08090d` | `#f6f7fb` |
| `--surface` | `#0e1016` | `#ffffff` |
| `--line` | `7% 白` | `8% 墨（#0f1428）` |
| `--text` | `#f3f4f8` | `#14161f` |
| `--accent` | `#6c8cff` | `#3b51c4` |
| `--ok` / `--warn` / `#danger` | `#33d6a6` / `#f5c451` / `#ff6b6b` | `#0a6a50` / `#7d560f` / `#a83232` |

浅色下的 `--ok/--warn/--danger` 全部压暗到白底 **≥ 4.5:1**（实测 ok 4.62 / warn 4.66 / danger 4.86），否则白底上的亮青/亮黄读不出来；深色沿用亮色系。主按钮白字走 `--grad-accent`，深色三段压到 ≥ 5:1、浅色 ≥ 4.5:1。

### 3.4 图表色

| Token | 用途 |
|---|---|
| `--chart-down` | 下行曲线（accent） |
| `--chart-up` | 上行曲线（accent-2） |
| `--chart-fill-down` / `--chart-fill-up` | 面积填充（26% / 20%） |
| `--chart-grid` | 网格线（5.5% 白） |
| `--chart-axis` | 轴线（16% 白） |
| `--chart-cursor` | hover 十字线（32% 白） |

### 3.5 延迟五档

`src/lib/format.ts` 的 `delayTone()` 返回 `ok | good | warn | danger | muted`，CSS 侧对应 `.delay[data-tone=...]`：

| tone | 阈值 | 颜色 | 语义 |
|---|---|---|---|
| `ok` | < 100ms | `--tone-ok` | 很快 |
| `good` | < 200ms | `--tone-good` | 正常 |
| `warn` | < 400ms | `--tone-warn` | 偏慢 |
| `danger` | ≥ 400ms | `--tone-danger` | 很慢 |
| `muted` | 无数据 | `--tone-muted` | 未测 / 已停用 |

---

## 4. 排版

### 4.1 字族

```css
--font-sans: -apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", "Helvetica Neue", sans-serif;
--font-mono: "SF Mono", ui-monospace, "JetBrains Mono", Menlo, monospace;
```

UI 一律 SF Pro / PingFang SC；**所有会跳动的数字**（速率、延迟、字节、端口、时间戳）走 SF Mono 并开启 `tabular-nums`，保证每秒刷新时数字不左右抖。

### 4.2 字号阶梯（7 档，够用且不许加第 8 档）

| 字号 / 行高 | 字重 | 族 | class | 用途 |
|---|---|---|---|---|
| 34 / 40 | 600 | mono | `.rate` | hero 速率 |
| 22 / 28 | 650 | sans | `.page-title` | 页面标题 |
| 20 / 24 | 600 | mono | `.metric-value` | 指标值 |
| 15 / 20 | 600 | sans | `.card-title` | 卡片标题 |
| 12.5 / 19 | 400 | sans | 正文 | 正文、控件文字（body 基准） |
| 11.5 / 16 | 400 | sans | `.card-sub` | 辅助说明 |
| 10.5 / 14 | 600 | sans | `.metric-label` | 大写标签（可 `letter-spacing .06em`） |
| 11 / 16 | 500 | mono | `.mono` | 地址、技术标识 |

`.rate-sm` 24px（面板内）、`.rate-lg` 40px（大屏/大数值）是 `.rate` 的两个尺寸变体，不是新档位。

### 4.3 行高基线（重要）

`body` 是 **13px / 19px（绝对行高）**。小字号元素如果继承这个 19px，行盒会比字号高出一大截（实测卡片内的节点行从 38 变成 48，因为行盒按 19px 算而不是 13px）。`ui.css` 第 0 节用零优先级的 `:where()` 给所有小字号组件补了按字号收缩的行高：

```css
:where(.pill, .chip, .kbd, .delay, ...) { line-height: 1.35; }
:where(.row-title) { line-height: 1.2; }
:where(.row-sub)   { line-height: 1.24; }
```

**新写组件时请自己声明 `line-height`**，不要指望继承。

### 4.4 数字排版规则

```html
<!-- 正确：数值 34px 主色，单位 12px --text-3，基线对齐 -->
<span class="rate">8.4</span><span class="rate-unit">MB/s</span>
```

- 数值与单位之间不留空格，单位永远比数值小 2–3 档且用 `--text-3`。
- 同一屏内相同语义的数字必须等宽对齐（`.metric-grid` 4 列 + `tabular-nums` 天然对齐）。
- 大数值用 `formatBytes()` 走 `MB` / `GB`，不要出现 `8192 KB`。

---

## 5. 空间、圆角、层级

### 5.1 间距：4 的倍数

| Token | 值 | 典型用途 |
|---|---|---|
| `--space-1` | 4 | 图标与文字、pill 内边距 |
| `--space-2` | 8 | 行内间距、按钮组 |
| `--space-3` | 12 | 卡片内横向网格间距、表单行 |
| `--space-4` | 16 | 卡片纵向间距 `--card-gap`、卡片内边距 |
| `--space-5` | 20 | 卡片内边距（大卡） |
| `--space-6` | 24 | 内容区内边距 `--gutter` |
| `--space-7` | 32 | 区块之间 |
| `--space-8` | 48 | 页面级留白 |

### 5.2 圆角六档（+1 特例）

| Token | 值 | 用途 |
|---|---|---|
| `--radius-xs` | 6 | `.kbd`、`.chip`、图标底 |
| `--radius-sm` | 8 | `.row`（节点/连接/日志行）、`.btn-icon` |
| `--radius-md` | 10 | `.btn`、`.input`、`.metric-card`、`.segmented`、`.nav-item`、`.menu` |
| `--radius-lg` | 14 | `.card`（所有卡片） |
| `--radius-xl` | 20 | `.panel`、弹层、模态 |
| `--radius-2xl` | 26 | 只有 hero / 大弹层用 |
| `--radius-pill` | 999 | `.pill` 胶囊 |

组件里**不允许写裸 px 圆角**，一律引用 token（`.kbd` 与 `.segmented` 曾写成 5/9，已归并到 6/10）。

### 5.3 阴影三层（elevation）

| Token | 用在哪 |
|---|---|
| `--elev-1` | 卡内浮起（下拉、日期格） |
| `--elev-2` | 菜单、tooltip、popover |
| `--elev-3` | 模态、菜单栏面板 |
| `--shadow-card` | 普通卡片（含 1px 内高光） |
| `--shadow-panel` | 菜单栏面板专用（含外描边 + 内高光，阴影只向下扩散） |

**不要叠加两层阴影，不要给静止的卡片加 hover 位移**。

---

## 6. 两种窗口

### 6.1 主窗口 1160 × 760

`tauri.conf.json`：`width 1160 / height 760 / minWidth 960 / minHeight 640`，`titleBarStyle: "Overlay"`，`trafficLightPosition: {x: 18, y: 20}`，`backgroundColor: "#08090D"`。

```
┌───────────────────────────────────────────────────────────────┐
│ ●●●  │                    顶栏 52px（可拖拽）                  │  ← 交通灯浮在侧栏左上 (18,20)
│ 品牌 │  概览  ●已连接  每3秒刷新 · 02:14:08      ⌕ ↻ 测速 ▸停止 │
├──────┼────────────────────────────────────────────────────────┤
│ 概览 │  ┌─ hero 出口卡 200 ────────────────────────────────┐  │
│ 节点5│  │ ◉  vps-hy2  当前出口        454ms  切换节点  详情 │  │
│ 连接81│  │    hysteria2 · 203.0.113.10:20000               │  │
│      │  │ ↓下行 8.4 MB/s   ↑上行 1.2 MB/s      ~~~~~~~~~~~ │  │
│ 分析 │  │ TUN utun9 · DNS 172.19.0.2 · 系统代理关闭 · 广告  │  │
│ 流量 │  └──────────────────────────────────────────────────┘  │
│ 规则 │  ┌─指标─┐ ┌─指标─┐ ┌─指标─┐ ┌─指标─┐                 │
│ 日志 │  │ 81   │ │19.8GB│ │3.6 GB│ │454 ms│   4 列 · 间距 12 │
│      │  └──────┘ └──────┘ └──────┘ └──────┘                 │
│ 系统 │  ┌─ 24 小时流量 589 ─────────────┐ ┌─ 体检 289 ─────┐ │
│ 设置 │  │  曲线 + hover 十字线          │ ├─ 节点 289 ─────┤ │
│      │  └───────────────────────────────┘ └────────────────┘ │
│ 助手 │   ← 侧栏底部固定：helper 状态 + 主题/电源 + 内核版本    │
└──────┴────────────────────────────────────────────────────────┘
   220                          938（1160 − 220 − 2）
```

| 尺寸 | 值 |
|---|---|
| 窗口 | 1160 × 760（min 960 × 640） |
| 侧栏 | `--sidebar-w` 220，无卡片、只有发丝线分隔 |
| 顶栏 | `--topbar-h` **52**（与交通灯 y=20 的光学中心对齐；不要改回 64） |
| 内容区 | `padding: 24`（`--gutter`），纵向 `gap: 16`（`--card-gap`） |
| 网格 | 横向列间距 12，卡片行间距 16 |
| hero 高度 | 约 200（内容撑开，不写死） |
| 流量卡 : 右列 | 约 1.92 : 1（`minmax(0,1.92fr) minmax(0,1fr)`） |

**拖拽区**：整个顶栏和侧栏顶部 52px 都是 `-webkit-app-region: drag`（`.drag`），里面的按钮/输入必须加 `.no-drag`。交通灯占据侧栏左上 `(18, 20)`，所以侧栏前 52px 只放拖拽区，不放内容。

### 6.2 菜单栏面板 380 × 560

`tauri.conf.json` 的 `panel` 窗口：`decorations: false`、`transparent: true`、`alwaysOnTop: true`、`shadow: false`（阴影由 CSS `--shadow-panel` 提供，因为要控制方向）。

| 项 | 规格 |
|---|---|
| 尺寸 | 380 × 560（`--panel-w` / `--panel-h`） |
| 圆角 | `--radius-xl` 20 |
| 玻璃 | `--glass-strong` 86%（深）/ 88%（浅）不透明 + `backdrop-filter: blur(28px) saturate(180%)` |
| 描边 | `--glass-border` 1px 内描边 + 顶部 `--glass-highlight` 高光（模拟玻璃面反射） |
| 阴影 | `--shadow-panel`：**只向下与左右扩散，顶部不加**（顶部贴着菜单栏，加了会脏） |
| 挂载 | 菜单栏图标正下方 8px，右边缘距屏幕 12px |
| 内部分区 | 头部 64 / 主体 435 / 底部 59；左右内边距 16 |

```
┌──────────────────────────────┐  ← 圆角 20，玻璃 86–88% + 28px 模糊
│ ◉  已连接 454ms          ↻ ⋯ │  头部 64
│    vps-hy2 · hysteria2        │
├──────────────────────────────┤
│ ↓ 下行 8.4 MB/s  ↑ 1.2  19.8GB│
│ ╭──── 迷你曲线 68px ────────╮ │
│ ╰───────────────────────────╯ │
│ 快速切换                      │  主体 435
│  ● vps-hy2  454ms      当前  │
│  ● vps-reality          182ms │
│  ● ssnz90                96ms │
│ 快捷开关                      │
│  ◇ TUN 接管  utun9       [●] │
│  ◇ 广告拦截  ads          [●] │
│ 81 连接 · TUN utun9 · DNS 已加密 │  ← 状态条（mono 9.5px）
├──────────────────────────────┤
│ [    打开主窗口    ]    ⏻     │  底部 59
└──────────────────────────────┘
```

面板只有三件事：**看现在（速率+曲线）**、**换出口（节点列表）**、**开关（TUN/系统代理/广告拦截）**。任何新的功能都先进主窗口，面板保持 560 高不滚动。

面板动效：展开 `--dur-4` 320ms `--ease-out`（透明度 + 4px 上移 + 轻微 scale 0.985 → 1）；收起 160ms。点击面板外部关闭。`alwaysOnTop` 但不抢焦点（`focus: false`），只有点「打开主窗口」才激活主窗口。

---

## 7. 七个页面

所有页面共享同一套骨架：`.page-header`（标题 + 描述 + 右侧动作）→ `.toolbar`（可选）→ 内容。页面之间只换内容，不换骨架。

```
内容区 padding：左右 24（--gutter）；上下 20 / 28（.page 实现，避免贴住 52 顶栏、给滚动留呼吸）
页头高约 56：.page-title 22/28 + .page-desc 11.5/16；动作在右侧，主按钮永远在最右
卡片纵向 gap 16（--card-gap），横向网格 gap 12
```

### 7.1 概览 `overview`

见 §6.1 的主窗口图。信息优先级从上到下：**现在通不通 → 多快 → 多少 → 历史 → 健康**。

| 区块 | 组件 | 说明 |
|---|---|---|
| hero 出口卡 | `.state-orb` + `.rate-pair` + `.delay` + `.hero-spark` | 当前节点名 / 类型 / 地址；下行 34px、上行 34px（上行弱一档 `--text-2`）；右上延迟 pill + 切换节点；底部一行状态胶囊 TUN / DNS / 系统代理 / 广告拦截；右下角「已运行 2 小时 10 分 · PID 65721」 |
| 指标行 | `.metric-grid` 4 列 | 连接数 / 本次下行 / 本次上行 / 出口延迟，每格带 `.metric-delta` 或 `.metric-foot` |
| 图表 | 面积图 + `.chart-card` | 24 小时，共用纵轴，hover 十字线 + tooltip |
| 右列 | 体检摘要 + 节点 | 体检 3–4 行（`.check-row`）+ 「全部 5 个节点」脚注；节点 3 行 + 脚注 |

主按钮：`停止代理`（运行中）/ `启动代理`（已停止）。

### 7.2 节点 `nodes`

```
页头：节点 · 5 个节点，当前 vps-hy2                    [测速全部] [刷新]
工具条：⌕ 搜索节点 / 地址        分段：全部 · 已启用 · 已停用        排序：延迟 ▾
┌─ 列表卡 ────────────────────────────────────────────────────────────┐
│ ● vps-hy2      hysteria2  203.0.113.10:20000   454ms  [开关] 当前   │  ← data-active
│ ● vps-reality  vless      45.77.12.8:443       182ms  [开关]        │
│ ● ssnz63       shadowsocks —                    —      [开关] 已停用 │
└─────────────────────────────────────────────────────────────────────┘
```

- 行用 `.row`，`.node-dot[data-tone]` 表示延迟档，延迟用 `.delay`，右侧是 `.switch`。
- **点行 = 展开详情**（累计流量、上次测速、单独测速按钮），**点开关 = 启用/停用**，**双击/回车 = 切到这个节点**。不要用一个点击做两件事。
- 测速中：延迟位显示「测试中…」并保留原值占位，不要整行闪。
- v1 不支持新增节点，列表底部用 `.empty-desc` 一句话说明「节点由 nodes.json 管理」。

### 7.3 连接 `connections`

```
页头：连接 · 81 个活动连接                                [暂停] [刷新]
汇总条：4 个紧凑指标（活动连接 81 / 下行 8.4 MB/s / 上行 1.2 MB/s / 累计 23.4 GB）
工具条：⌕ 搜索域名或 IP     分段：全部 · 代理 · 直连
┌─ .table（表头 sticky）─────────────────────────────────────────────┐
│ 主机          目标               网络  规则    链路        上传  下载 │
│ github.com    140.82.112.4:443   tcp   geosite  proxy→hy2  12K   84K │
└───────────────────────────────────────────────────────────────────┘
```

- 只有这一页订阅 `connections` 事件（2s），离开页面必须退订。
- 表格 `.scroll` 内部滚动，表头 `position: sticky; top: 0` + `--surface` 底。
- 主机名过长用 `.truncate`，`title` 给全量；目标列 mono。
- 暂停后表头右侧显示「已暂停 · 12 条新连接」并保留计数，**不要**清空表格。

### 7.4 流量 `traffic`

```
页头：流量                                            分段：1 小时 · 6 小时 · 24 小时
┌─ 大图卡（高约 320）──────────────────────────────────────────────┐
│ 峰值 7.1 MB/s · 均值 4.6 MB/s · 合计 19.8 GB                      │
│ [面积图：下行 accent + 上行 accent-2，共用纵轴]                    │
└─────────────────────────────────────────────────────────────────┘
┌─ 按节点分布 ─────────────┐  ┌─ 按规则分布 ──────────────┐
│ vps-hy2  ████████ 82%    │  │ proxy  ██████ 71%         │
└──────────────────────────┘  └───────────────────────────┘
```

- 分段切换只重取数据，**不要**重建图表组件（会闪）。
- 分布条用 `.progress`，颜色 `--chart-down` / `--chart-up`，不要引入第三种颜色。
- 时间轴刻度随档位变（1 小时 → 每 10 分钟；24 小时 → 每 3 小时）。

### 7.5 规则 `rules`

```
页头：规则 · 代理 12 条 · 直连 4 条                          [+ 添加规则]
┌─ explain 卡 ─────────────────────────────────────────────────────┐
│ 输入域名 → [解释]                                                 │
│ api.openai.com → 命中 proxy_domains[3] → rule_set geosite-gfw → 代理 │
└─────────────────────────────────────────────────────────────────┘
┌─ 代理域名（12）────────────────┐  ┌─ 直连域名（4）─────────────────┐
│ ● googleapis.cn          [×]  │  │ ● dns.alidns.com        [×]  │
└───────────────────────────────┘  └──────────────────────────────┘
```

- explain 结果是一条**时间线**：域名 → 命中哪条规则 → 落到哪个 rule_set → 最终 route。每一段用 `.chip` + 箭头，不要写成一段长句子。
- 增删后立刻刷新两侧列表与计数，并 toast 一句「已加入代理列表」。
- 清空列表要二次确认（`.btn-danger` + 确认弹层），单条删除不用。

### 7.6 日志 `logs`

```
页头：日志                                    [打开日志文件夹] [暂停] [清空视图]
摘要条：ERROR 12 · WARN 3 · DNS 失败 2（点击 = 过滤）
工具条：⌕ 搜索        分段：全部 · INFO · WARN · ERROR
┌─ .log-row × N（mono 11.5，自动跟随底部）───────────────────────────┐
│ 02:14:08  INFO   router: match[1] rule_set=geosite-gfw => proxy    │
│ 02:14:13  ERROR  dns: exchange failed for api.openai.com: ...      │
└───────────────────────────────────────────────────────────────────┘
```

- `.log-row` 是 `grid 62px 46px 1fr`（时间 / 级别 / 正文），级别用 `data-level` 上色，**正文不着色**。
- 自动跟随底部；用户手动上滚后停止跟随，右下角浮出「回到最新」。
- 暂停时继续收日志但不渲染，顶部显示「已暂停 · N 条新日志」。
- 只有这一页开 tail（500ms），离开必须关。

### 7.7 设置 `settings`

```
页头：设置
┌─ 通用 ───────────────────────────────────────────────────────────┐
│ 主题            [深色 ▾]                                          │
│ 启动时打开       [开关]                                           │
│ 减少动效         [开关]                                           │
└─────────────────────────────────────────────────────────────────┘
┌─ 连接 ─┐ ┌─ 内核 ─┐ ┌─ 助手 ─┐ ┌─ 数据 ─┐ ┌─ 关于 ─┐
```

- 每张卡 = 一个分组，卡内是 `.field` 行：label 左、控件右，行高 44，行间 `--line` 发丝线。
- 值可能很长时（DNS 列表、网络服务列表、路径）：行会整体换行，值独占一行；列表型值（DNS、网络服务）用 `.field-trail-long` + 每项一个 `.field-item`，逐项一行、左对齐；label 块始终保留 `flex: 1 1 auto; min-width: 0`，允许折行，**不要**让它被长值压成逐字竖排，也**不要**让值横向溢出到相邻卡片。
- 单列宽度上限 720，不要拉满 890（长输入框很难读）。单列（`@media (max-width: 1080px)`）由 `.settings-grid` 的 `max-width: 720px` 落实。
- 助手分组要能表达四态：未安装 / 已安装运行中 / 已安装未运行 / 版本不匹配，各自给一句下一步。
- 危险操作（卸载助手、清空数据）放最底部，`.btn-danger`，二次确认。

## 8. 组件原语（`ui.css`）

### 7.1 命名约定

- **块 / 元素**：`.card` / `.card-hd` / `.card-title`，两层，不加第三层。
- **状态一律用 `data-*`**：`data-active`、`data-on`、`data-live`、`data-tone`、`data-state`、`data-level`、`data-dir`、`data-size`。**不要为状态新造 class**（不要 `.pill--green`、`.node-dot.is-live`）。
- **小号辅助文字不要用 `opacity` 压暗**（会连同对比度一起压掉），用 `--text-3` 这类已经算过对比度的 token；本轮 `delay-unit` / `sidebar-ver` / 日志 DEBUG 就是这么掉到 3:1 的。
- **颜色只引用 token**，组件里出现 hex 视为 bug。全文件只有两处例外，且都带注释：`.card-lit` 的遮罩填充色（不参与视觉）、`.brand-mark` 的石墨渐变（品牌资产不随主题反相）。

### 7.2 清单

| 分类 | class | 说明 |
|---|---|---|
| 表面 | `.card` `.card-hd` `.card-title` `.card-sub` `.card-body` `.card-tight` `.card-interactive` `.card-lit` `.divider` `.divider-v` | `.card-lit` 自带 `position: relative`，给 `::after` 极光描边兜底（不加会被 `inset: 0` 逃逸到外层） |
| 页头 | `.page-header` `.page-eyebrow` `.page-title` `.page-desc` `.page-actions` `.section-hd` `.section-title` `.section-hint` `.toolbar` `.toolbar-spacer` | |
| 按钮 | `.btn` + `.btn-primary` `.btn-ghost` `.btn-danger` `.btn-ok` `.btn-sm` `.btn-lg` `.btn-block` `.btn-icon` | 只有 `.btn-primary` 有 accent 渐变与投影 |
| 标签 | `.pill` + `-ok/-warn/-danger/-accent/-muted/-sm`、`.pill-truncate`、`.chip` `.chip-accent` `.kbd` `.dot` `.dot-live` `.delay` `.delay-unit` `.status-chips` `.status-chip` | `.dot-live` 2.4s 呼吸，只用在「活着」的状态点；`.pill-truncate` 用于内容可能很长的胶囊（如顶栏出口节点名），配内部 `.truncate` 省略，超宽也**不能**把右侧动作挤出窗口；`.status-chip` 的值（`<b>`）同理在 chip 内省略 |
| 表单 | `.field` `.field-label` `.field-hint` `.field-trail` `.field-trail-long` `.field-item` `.input` `.input-group` `.switch` `.checkbox` | `.switch` 是 `<input type="checkbox" class="switch">`，`::after` 做 14px 拇指（Chrome/Tauri 均正常）；`.field` 最小行高 44（§7.7），第一个子元素必须是 label 块；`.field-trail-long` 用于长值行，换行后独占一行，`.field-item` 是其中的列表项（逐项一行、左对齐） |
| 导航 | `.nav-item` `.nav-count` `.nav-group` `.nav-label` `.brand` `.brand-mark` `.brand-name` `.brand-ver` `.topbar` `.topbar-title` `.topbar-sub` `.topbar-actions` | `.nav-item[data-active="true"]` 左侧 2px 光条 + `--surface-3` 底；`.topbar-actions` 固定不收缩，顶栏放不下时只截断长内容（`.pill-truncate`），按钮永远留在窗口内 |
| 数据 | `.metric-grid` `.metric-card` `.metric-top` `.metric-label` `.metric-value` `.metric-foot` `.metric-delta` `.rate` `.rate-sm` `.rate-lg` `.rate-pair` `.rate-item` `.rate-head` `.rate-value` `.rate-unit` `.kv` `.kv-k` `.kv-v` `.progress` `.mono` `.num` | `.rate-head[data-dir="down|up"]` 自动带 ↓/↑ 箭头色；`.kv` 用 `dl`+`dt.kv-k`+`dd.kv-v`（键值对语义），`dd` 的默认缩进已在 CSS 抹平 |
| 状态球 | `.state-orb` + `data-size="sm|lg"` + `data-state="offline|error|connecting"` | 3.2s 呼吸；`connecting` 时呼吸变快 |
| 列表行 | `.row` `.row-list` `.row-main` `.row-title` `.row-sub` `.row-trail` `.node-dot` `.node-active` `.log-row` `.log-ts` `.log-level` `.log-msg` `.check-row` `.check-icon` `.rule-card` `.rule-domain` | `.row[data-active="true"]` 内描边高亮；`.log-row` 是 `grid 62px 46px 1fr` |
| 表格 | `.table` `.segmented` `.segmented-sm` | 表头 10.5px 大写、行高 34、hover 高亮；分段控件 `flex: none` + 按钮 `nowrap`，被压窄时宁可换行也不折字裁切；连接表七列固定宽合计 788px，窄窗口在 `.table-wrap` 内横向滚动，不把域名列压成两个字 |
| 空态 | `.empty` `.empty-title` `.empty-desc` | 空态必须给「下一步动作」，不要只写「暂无数据」 |
| 浮层 | `.panel` `.panel-hd` `.panel-body` `.panel-foot` `.panel-toggle` `.menu` `.menu-item` `.menu-sep` `.tooltip` `.modal` `.modal-backdrop` | `.modal` 的行内 `width` 只表示期望宽度，CSS `max-width: 100%` 兜底窄窗口 |
| 工具 | `.scroll` `.drag` `.no-drag` `.sr-only` `.truncate` `.tone-ok/-warn/-danger/-muted/-accent` | |

### 7.3 用法示例

```html
<!-- 指标卡 -->
<div class="metric-card">
  <div class="metric-top">
    <span class="metric-label">连接数</span>
  </div>
  <div class="metric-value num">81</div>
  <div class="metric-foot"><span class="metric-delta" data-dir="up">+12</span> 较 5 分钟前</div>
</div>

<!-- 延迟胶囊（tone 由 format.ts 的 delayTone() 决定） -->
<span class="delay" data-tone="warn">454<span class="delay-unit">ms</span></span>

<!-- 节点行：当前出口 -->
<div class="row" data-active="true">
  <span class="node-dot" data-tone="warn"></span>
  <span class="row-main">
    <span class="row-title">vps-hy2</span>
    <span class="row-sub">hysteria2 · 454 ms</span>
  </span>
  <span class="row-trail"><span class="node-active"><svg class="ico"><use href="#i-check" /></svg></span></span>
</div>

<!-- 日志行 -->
<div class="log-row" data-level="ERROR">
  <span class="log-ts">02:14:13</span>
  <span class="log-level" data-level="ERROR">ERROR</span>
  <span class="log-msg">dns: exchange failed for api.openai.com: context deadline exceeded</span>
</div>
```

---

## 9. 动效

**只有三种动效被允许**：状态呼吸、数值变化、浮层进出。不要弹跳、不要长距离位移、不要「数字滚动动画」以外的花活。

| 时长 | 用途 | 实现 |
|---|---|---|
| `--dur-0` 80ms | 按下反馈（只改颜色/透明度） | CSS |
| `--dur-1` 120ms | hover 背景、行高亮、按钮按下 | `var(--ease-out)` |
| `--dur-2` 160ms | 开关滑动、分段切换、按钮颜色、输入框聚焦描边 | `var(--ease-out)` |
| `--dur-3` 220ms | 数值跳变、卡片进出 | framer-motion spring `stiffness 420 / damping 34` |
| `--dur-4` 320ms | 面板展开收起、页面切换（fade + 4px 上移）、图表首次绘制 | `var(--ease-out)` |
| `--orb-cycle` 3.2s | 状态光球呼吸、pill 呼吸点 | CSS keyframes |
| 0ms | `reduce_motion` 或 `prefers-reduced-motion` | 全部降级为即时 |

曲线：

```css
--ease-out:    cubic-bezier(0.22, 0.8, 0.24, 1);   /* 默认：快出慢停 */
--ease-in-out: cubic-bezier(0.45, 0.05, 0.55, 0.95);
--ease-spring: cubic-bezier(0.34, 1.56, 0.64, 1);  /* 只给数值与小元素 */
```

规则：

1. **数字每秒都在刷新，所以数字本身绝不做位移/缩放动画**，只做颜色与透明度过渡；只有「用户主动触发」的数值（切节点后的延迟、测速结果）才允许 spring。
2. 呼吸动画只出现在「活着」的元素上（状态球、`.dot-live`）；静态元素不许呼吸。
3. `prefers-reduced-motion: reduce` 时所有 `animation-duration` 压到 0.01ms（`tokens.css` 末尾有全局兜底）；设置里的「减少动效」开关会写 `data-reduce-motion="true"`，`tokens.css` 里有同款全局兜底，两条路径效果一致（只改 React 侧 MotionConfig 不够，CSS 动画也要压）。

---

## 10. 数据表达

### 9.1 状态

| 状态 | 表达 |
|---|---|
| 运行中 | `.pill-ok` + `.dot-live`，状态球 `data-state` 默认（呼吸） |
| 已停止 | `.pill-muted`，状态球 `data-state="offline"`（灰、不呼吸） |
| 出错 | `.pill-danger`，状态球 `data-state="error"`（红、呼吸更快） |
| 连接中 | `.pill-warn` + 状态球 `data-state="connecting"` |

### 9.2 流量图表规范

- **上下行共用一条纵轴**（0 → max），不要双轴。上行天然比下行小一个量级，双轴会制造「两条曲线一样高」的错觉 —— 宁可让上行贴近基线。
- 下行：`--chart-down` 线 2px + `--chart-fill-down` 面积；上行：`--chart-up` 线 1.6px + `--chart-fill-up` 面积。
- 网格线只画 4 条（0/1/3、1/2、3/4、满量程），颜色 `--chart-grid`，**不要画竖网格**。
- hover：一条 `--chart-cursor` 竖线 + 两个 3px 圆点 + 浮层（时间、下行、上行）。浮层用 `.tooltip`（`--elev-2`）。
- 采样 48 点 / 24 小时（每 30 分钟一格），横轴 9 个刻度（每 3 小时：00:00 … 24:00）。
- 首帧不做 draw-in 动画，只做 320ms 透明度淡入（数据每秒变，画线动画会一直重播）。

### 9.3 空 / 加载 / 错误

| 场景 | 表达 |
|---|---|
| 首次加载 | 骨架屏：卡片保持形状，数字位置放 `--track` 色圆角块，不要 spinner |
| 无数据 | `.empty` + `.empty-title` + 一句「下一步做什么」+ 一个 `.btn` |
| 核心未运行 | 全局一条 `.pill-muted`「内核未运行」+ 主按钮变成「启动代理」 |
| 请求失败 | 局部 `.pill-danger`，**不要用 toast 顶掉整页** |

---

## 11. 可访问性

- 文本对比度：`--text` 15.9:1、`--text-2` 7.4:1、`--text-3` 4.6:1（`--text-3` 仅用于 ≥ 11px）。
- **颜色不是唯一信息**：延迟有数字 + 颜色；状态有点 + 文字；图表有图例 + 数字。
- 键盘：所有可交互元素 `:focus-visible` 用 `outline: 2px solid var(--accent)`（外扩 2px），**不要用 `box-shadow`** —— 它会被 `.segmented > button[data-active]` 这类更高特异性的规则盖掉；需要特殊焦点样式的组件（开关、节点行）自己覆盖并保留可见轮廓。
- 键盘可达：可滚动容器（主内容区、日志、表格、模态内容）都要 `tabIndex={0}`，否则键盘用户滚不动；模态要有 `aria-labelledby` + Tab 循环 + 关闭后焦点归还；全局用 `role="status" aria-live="polite"` 播报启动/停止，但**不要**给每秒刷新的延迟/速率加 `aria-live`。
- 命中区：`.btn` 32 高、`.btn-sm` 26 高（最小）、`.btn-icon` 30 × 30；面板里的开关行整行可点。
- 尊重 `prefers-contrast: more`：`tokens.css` 会把发丝线与辅助文本整体提亮一档。
- 中英混排：中英文之间不强制加空格（由 SF/PingFang 的字距处理），但数字与单位之间不加空格。

---

## 12. 实现约定

1. **tokens.css / ui.css 是唯一事实来源**，页面与组件只读；需要新 token 找设计负责人追加，不要在自己文件里写死颜色。
2. **页面级样式写 `src/styles/pages.css`**，按 `.page-<名字>` 命名空间写，不要往 ui.css 里塞页面样式。
3. 组件用 React + `cva`/`clsx` 拼 class，状态用 `data-*` 属性，不要用条件拼接不同 class 名。
4. Tailwind 4 已接入，但**布局与组件样式优先用 ui.css 的语义 class**；Tailwind 只用于一次性微调（间距、flex 方向）。不要用 Tailwind 的颜色工具类（`bg-blue-500`）—— 那会绕过 token。
5. 窗口相关常量从 token 取：`--sidebar-w`、`--topbar-h`、`--gutter`、`--card-gap`、`--panel-w`、`--panel-h`。
6. 图标统一 lucide-react，尺寸 15px（正文内）、18px（顶栏按钮）、13px（小按钮）。品牌信号弧是手写 SVG（`#i-signal`），不用 lucide 的 wifi。
7. 动效优先 CSS transition；只有数值 spring 与浮层进出用 framer-motion。

---

## 13. 验收清单

- [ ] 主窗口在 1160 × 760 下**没有任何横向溢出与滚动**（纵向滚动允许：内容自然超出一屏）；缩到 960 × 640 时侧栏保持 220、内容区不横向滚动。
- [ ] 长内容不破局：顶栏的节点名、概览「出口」chip、节点备注、指标值都经得起超长文本 —— 只在该元素内部省略或换行，不把右侧按钮挤出窗口、不跨卡片涂画（`.pill-truncate` / `.status-chip b` / `.node-detail-remark` / `.metric-value` 的省略兜底）。
- [ ] 所有数字等宽（`tabular-nums`），每秒刷新时布局不抖。
- [ ] 深浅两套主题都检查过：卡片、输入框、按钮、图表、面板玻璃。
- [ ] 面板在浅色壁纸与深色壁纸上都能读出边界（玻璃 86–88% + 28px 模糊 + 1px 描边）。
- [ ] 没有 emoji，没有纯黑 `#000` 卡片底，没有彩色大块。
- [ ] `prefers-reduced-motion` 与设置里的「减少动效」开关下都没有任何持续动画。
- [ ] 键盘可达：Tab 能到所有可交互元素、滚动区可聚焦、模态焦点闭环且关闭后归还；启动/停止有 live region 播报。
- [ ] 深浅两套下正文与语义色对比度 ≥ 4.5:1（图形/边框 ≥ 3:1）。
- [ ] 延迟五档、状态四态、日志四级别在深浅两套下都验证过。
- [ ] 空态、加载态、错误态各有实现，不是一句「暂无数据」。

---

## 14. 已知取舍

1. **上下行共用纵轴**：上行贴着基线看起来「很小」，但这是真实的。如果后续觉得读不出来，正确做法是加一个「上行 ×10」的显式标注，而不是偷偷双轴。
2. **`--topbar-h` 从 64 改成 52**：与 `trafficLightPosition {y: 20}` 的光学中心对齐。`pages.css` 用的是 `var(--topbar-h)`，会自动跟随。
3. **面板玻璃在纯色壁纸上会「消失」**：86–88% 不透明在纯白/纯黑壁纸上几乎看不出玻璃感。这是 macOS 上的常见现象，可接受；不要为了「让玻璃可见」继续提高不透明度，那会毁掉毛玻璃。
4. **菜单栏图标 18pt 只用两条弧**：三条弧在 18px 下会糊成一团。App 图标三条、菜单栏两条，是有意的。
5. **`--accent-3`（紫）不做文字与描边**：它只出现在图标与外发光里。紫字在深色底上对比度不够，且会让「极光」变成「霓虹」。

## 15. Do / Don't

| Do | Don't |
|---|---|
| 用 `--line` 发丝线分组，卡片靠 1px 描边 + 极轻内高光浮起 | 用 `box-shadow` 堆出多层立体感 |
| 极光渐变只出现在 hero 角落、状态球、主按钮、图表曲线 | 给整屏或整卡铺渐变 |
| 数字走 mono + `tabular-nums`，单位小两号 | 用 proportional 数字让每秒刷新的数值左右跳 |
| 状态 = 点 + 文案（色弱可读） | 只用一个色块表达「成功/失败」 |
| 一个界面只有一个 `.btn-primary` | 三个主按钮并列，用户不知道点哪个 |
| 动效 120–320ms，解释因果关系 | 数字位移/缩放动画、呼吸装饰、循环扫光 |
| 空态写「下一步做什么」 | 空态只写「暂无数据」 |
| 面板保持 380×560 不滚动 | 往面板里塞新功能把它撑成第二个主窗口 |
| 浅色主题压暗语义色（ok #0a6a50，白底与 `-soft` 底上都 ≥ 4.5:1） | 浅色下继续用 #33d6a6 这类亮色文字 |
| 图标统一 lucide 15/18px | 混用 emoji、第三方图标包、彩色图标 |

---

## 16. 真实 App 截图

`design/screens/` 下同时保留设计阶段的 1:1 mock（`preview-*`、`window-*`、`panel-*`）与真机运行截图（2026-10-29，1160×760 @2x）：

| 文件 | 内容 |
|---|---|
| `app-overview-dark.png` | 概览（深色） |
| `app-overview-light.png` | 概览（浅色） |
| `app-nodes-dark.png` | 节点 |
| `app-connections-dark.png` | 连接 |
| `app-traffic-dark.png` | 流量 |
| `app-rules-dark.png` | 分流规则（含 explain 结果） |
| `app-logs-dark.png` | 日志（含诊断摘要） |
| `app-settings-dark.png` | 设置 |
| `app-panel-dark.png` | 菜单栏面板（380×560） |

真机截图用来核对「设计稿 ↔ 实现」。两者出现偏差时优先信真机，但要回到 tokens/ui 层修，不要在页面里写死颜色。
