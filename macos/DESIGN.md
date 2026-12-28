# Umbra for macOS · 设计规范 v0.4

**v0.4「近单色 / 单蓝」，取代 v1「极光控制台」。** 极光渐变、发光状态球、蓝青紫三色强调、20/26px 大圆角、大写宽字距 eyebrow、渐变主按钮、毛玻璃顶栏已被整体判定为装饰过度（用户原话：**「我觉得我们的UI/UX太丑了，另外看起来太花里胡哨了」**）。外壳、七个页面与菜单栏面板已按本规范重写完成；本文描述**代码现状**，不是提案。

| 项 | 值 |
|---|---|
| 版本 / 合同 | v0.4（近单色 / 单蓝）· `macos/design/REDESIGN.md` |
| 事实来源 / 参照 | `src/styles/tokens.css`、`ui.css`、`app.css`、`src/components/*`、`src/pages/*`、`src-tauri/tauri.conf.json`；参照 macOS 活动监视器、控制台、系统设置、Surge、Proxyman（Tauri 2 + React 19 + TS，界面中文） |

## 0 一句话

> 像 macOS 自带的系统工具：**一个蓝、零渐变、发丝线分栏、数字等宽，每屏只回答一个问题。**

## 1 设计原则

| 原则 | 落地判据 | 违反的样子 |
|---|---|---|
| 近单色 | 层级只靠 `--bg`/`--surface`/`--surface-2`/`--surface-3` 与 1px 发丝线区分 | 彩色大块底、渐变、内发光做层级 |
| 单蓝 | 只有 `--accent` 一族承担交互强调；绿/黄/红只表状态 | 蓝色装饰条、青色上行、紫色光晕 |
| 紧凑 | 控件 26、表格行 30、导航行 28、设置行 34；页内 12、页边距 20 | 40px 大按钮、72px 空白、卡片套卡片 |
| 无装饰 | 无渐变、无阴影（浮层除外）、无持续动画、无 eyebrow | 呼吸点、扫光、入场位移、彩色投影 |
| 双主题一致 | 浅色不是反色：表面抬到纯白、线换墨黑、语义色压暗 | 浅色沿用深色的亮青/亮黄文字 |

## 2 品牌与图标

### 2.1 App 图标 `design/icon.svg`

| 项 | 规格 |
|---|---|
| 底 / 形 | 石墨纯色 `#121316` 圆角方形（macOS 图标网格：1024 画布 / 824 主体 / 圆角 185 / 四周 100px 透明边距），1.5px 白 8% 内描边 |
| 图形 | 单蓝六边形描边 `#5c98ff`（`stroke-width 54`，round join，中心 `(512,512)`）+ 中心实心圆 r=62；无渐变、无发光、无彩色投影 |
| 含义 | 六边形 = 「节点 / 出口」，中心点 = 「本机」；它是界面 16px 品牌标的同构放大版，观感与 `TopBar` 完全一致 |

v0.4 起图标也只用一个蓝：Dock、Finder、安装包与界面不再出现两套品牌配色。不加文字、箭头、地球。

```bash
cd macos && ./scripts/icons.sh   # icon.svg → icon-1024.png → pnpm tauri icon → src-tauri/icons/*
```

> ⚠️ 不要用 ImageMagick 直接渲染 `icon.svg`：本机 svg delegate 指向未安装的 `rsvg-convert` 时会静默回退到 MSVG，渐变/发光全画成纯黑（2026-10-29 事故）。`icons.sh` 现在先做 XML 合法性校验（注释里写 `--` 会让 Chrome 渲染出错误页，而非黑校验拦不住），再渲染，再做非黑校验。

### 2.2 菜单栏模板图标 `design/tray-template.svg`

| 项 | 规格 |
|---|---|
| 画布 / 导出 | 18 × 18 pt；导出 18×18 与 @2x 36×36 |
| 图形 | **只有两条弧** + 中心点：18px 下三条弧会糊成一团，省掉最内圈 |
| 弧 / 点 | 圆心 `(5,15)`，r = 6.2 / 11.0，`stroke-width 2.2`，圆头；中心 r = 2.3 |
| 加载 | `tray.rs:104` `icon_as_template(true)`，系统按菜单栏深浅自动反相，绝不出彩色 |

### 2.3 应用内品牌标与文案

顶栏 `.brand-mark` 是 **16 × 16 单色十六边形描边**（viewBox 16，`stroke-width 1.2`）+ 中心实心圆 r=1.6，`color: var(--text-2)`；`.brand-name` 12.5/600，`.brand-ver` mono 10px `--text-3`。设置页「关于」用同一图形的 24×24 单色版（`.about-mark`）。v1 的「22px 石墨圆角方块 + accent 弧」已删除；品牌标不带底色、不随主题反相；面板无品牌标。

## 3 色彩

### 3.1 三层语义

三层语义：表面 `--bg` / `--bg-deep` / `--surface` / `--surface-2` / `--surface-3` / `--surface-raised` / `--surface-inset`；分隔 `--line` / `--line-strong` / `--line-soft` / `--hover` / `--hover-strong` / `--track`；内容 `--text` / `--text-2` / `--text-3` / `--accent` / `--ok` / `--warn` / `--danger`。分工固定：`--bg` 窗口、`--bg-deep` 侧栏与日志井、`--surface` 卡片、`--surface-2` 控件、`--surface-3` 选中、`--surface-raised` 浮层；组件里不写死 hex（唯一例外是不进界面的 App 图标）。下表对比度为实测值，深色对 `#1d1f23`、浅色对 `#ffffff`。

### 3.2 深色（默认，`:root`）

| Token | 值 | 用途 | 对比度 |
|---|---|---|---|
| 表面 | `--bg #17181b` · `--bg-deep #121316` · `--surface #1d1f23` · `--surface-2 #24262b` · `--surface-3 #2c2f35` · `--surface-raised #232529` · `--surface-inset rgba(0,0,0,.18)` | 窗口 / 侧栏 / 卡片 / 控件 / 选中 / 浮层 / 内凹 | — |
| 分隔（白 alpha） | `--line .075` · `--line-strong .14` · `--line-soft .045` · `--hover .045` · `--hover-strong .075` · `--track .1` | 卡片框 / 控件边 / 卡内分行 / hover / 槽 | — |
| `--text` | `#eceef1` | 主文本 | 14.2:1 |
| `--text-2` | `#a8adb6` | 次级文本、表格正文、副标题 | 7.3:1 |
| `--text-3` | `#868b94` | 辅助文本（≥11px 才用） | 4.8:1 |
| `--accent` | `#5c98ff` | 唯一交互蓝：文字、图标、描边、check（对 accent-soft 底 4.8:1） | 5.8:1 |
| `--accent-solid` / hover | `#2f6fe0` / `#3a7ae8` | 实心主按钮底，文字 `--text-on-accent #fff` | 白字 4.7:1 |
| 蓝 alpha | `--accent-soft .14` · `--accent-softer .07` · `--accent-line .38` | 选中底 / 当前行 / 聚焦边 | — |
| 状态 | `--ok #3fb950` · `--warn #d9a441` · `--danger #ff6b63`（各配 soft .13 / line .3；danger 对 danger-soft 底 4.9:1） | 运行、未就绪、失败 | 6.5 / 7.3 / 6.4:1 |

### 3.3 浅色覆盖（`[data-theme="light"]`）

不是反色，而是「表面抬到纯白、线换成墨黑、语义色压暗到白底可读」。

| 组 | 深色 → 浅色 | 浅色对比度 |
|---|---|---|
| 表面 | `--bg → #f4f4f6` · `--bg-deep → #ececef` · `--surface → #ffffff` · `--surface-2 → #f2f2f4` · `--surface-3 → #e7e7ea` | — |
| 文本 | `--text #1c1d20` · `--text-2 #5c6068` · `--text-3 #62666e` | 16.9 / 6.3 / 5.2:1（对 `--bg-deep` 4.9:1） |
| 强调 | `--accent` 与 `--accent-solid` 同色 `#0b63ce`，hover `#0956b4` | 5.7:1 |
| 状态 | `--ok #1a7f37` · `--warn #8a6100` · `--danger #b3261e`（soft .09 / line .26） | 5.1 / 5.5 / 6.5:1 |

`prefers-contrast: more`：只加粗线与提亮文本（深色 `--line .16` / `--line-strong .24` / `--text-2 #c6cad2` / `--text-3 #a9aeb7`；浅色 .18 / .30 / `#41454d` / `#565a63`），不动布局。

### 3.4 语义状态

`--ok` 只表运行中 / 健康 / 低延迟，`--warn` 表未就绪 / 待处理 / 中延迟，`--danger` 表失败 / 高延迟 / 破坏性；三者只出现在 `StatusDot`、`.status-chip` 图标、`.pill-*`、体检图标、`.btn-danger` 与 ERROR 文字，绿/黄/红**永不做大块底**（`.pill-*` = 13% soft 底 + 30% line 边 + 本色文字，高 20px）。`--accent` 是**交互**色不是状态色：主按钮、选中、check、当前节点、链接、图表下行。

### 3.5 延迟五档

阈值来自 `src/lib/format.ts:84-90` 的 `delayTone()`，色值来自 `--tone-*`：

| 档 | 阈值 | Token | 文案 `delayToneLabel()` | 用于 |
|---|---|---|---|---|
| muted | `null` / 未测速 | `--tone-muted`（`--text-3`） | 未知 | 显示 `—` |
| ok | `< 250ms` | `--tone-ok`（`--ok`） | 极佳 | 近场线路 |
| good | `< 450ms` | `--tone-good`（`--accent`） | 良好 | 常规海外线路 |
| warn | `< 800ms` | `--tone-warn`（`--warn`） | 一般 | 绕路 / 晚高峰 |
| danger | `≥ 800ms` | `--tone-danger`（`--danger`） | 较慢 | 不可用边缘 |

延迟色只出现在 `.delay` 文字与 `.node-dot`，不染整行、不染单元格底。蓝在延迟里承担「良好」，所以不要再借给别的状态。

### 3.6 图表色

只有蓝的深浅，没有第二色相：

| Token | 深色 | 用途 |
|---|---|---|
| `--chart-down` / `--chart-up` | `#5c98ff` / `#a9c6f5` | 下行曲线 2px / 上行曲线 1.6px |
| `--chart-fill-*` / `--chart-grid` / `--chart-axis` / `--chart-cursor` | `.12` / `.1` 蓝 · `rgba(255,255,255,.055)` / `.16` / `.28` | 扁平面积填充（无渐变）· 横向网格 4 条 / 轴线 / hover 十字虚线 |

### 3.7 v0.4 起废弃

| 废弃项 | 现状 | 替代 |
|---|---|---|
| `--accent-2` / `--accent-3` | 兼容别名，都指向 `--accent` | 单蓝 |
| `--grad-accent` / `--grad-aurora` / `--card-grad*` / `--grad-accent-line` | 降级为扁平值或 `none` | 纯色 + 发丝线 |
| `--accent-glow` / `--shadow-accent` / `--glass-highlight` | `transparent` / `none` | 无发光、无高光 |
| `--orb-cycle` / `StateOrb` / `Metric` | `0s` / `@deprecated`（等价 `StatusDot`）/ `@deprecated` | 静态点 / `StatStrip` |
| `PageHeader.eyebrow` | 仍收 prop 但不渲染 | 只留 title + desc |
| 圆角 20 / 26、毛玻璃顶栏、面板玻璃、呼吸点、页面切换动画 | 已删除（全仓 `@keyframes` 为 0） | 8–10px 圆角 / 纯色 |

## 4 排版

### 4.1 字族

| 用途 | Token | 栈 |
|---|---|---|
| 界面 | `--font-sans` | `-apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", "Helvetica Neue", sans-serif` |
| 数字 / 地址 / 日志 | `--font-mono` | `"SF Mono", ui-monospace, "JetBrains Mono", Menlo, monospace` |

地址、端口、规则名、日志、时间戳、所有「每秒会变的数字」一律 mono + `tabular-nums`。

### 4.2 字号阶梯（表内即全部字号，不再新增）

| 用途 | 字号 / 字重 | 行高 | 出处 |
|---|---|---|---|
| 页面标题 | 17 / 600，`-.01em` | 24 | `.page-title` |
| 卡片标题 / 正文 / 表格正文 | 12.5 / 600 · 13 · 12 | 18–19 | `.card-title` / `body` / `.table` |
| 区段标题 / 行标题 / 字段名 | 11.5 / 600（`--text-2`）· 12.5 · 12.5 | 15–18 | `.section-title` / `.row-title` / `.field-label` |
| 辅助 / 微型标签 | 11.5 · 11，均 `--text-3` | 16–17 | `.hint` / `.card-sub` / `.stat-label` / `.nav-count` |
| KPI 数字 | 15 / 600，`-.01em`，tabular | 20 | `.stat-value` |
| 速率 | 15 / 500，`-.02em`（sm 12 / lg 22） | 20–26 | `.rate` |

### 4.3 数字排版

1. 所有数字 `font-variant-numeric: tabular-nums`（`.num`、`.mono`、`.rate`、`.stat-value`、`.delay`、表格数字列）。
2. 大数字**不加宽字距**，只允许 `-0.01em ~ -0.03em` 收紧；单位小两号并弱化（`.stat-unit` 11、`.rate-unit` 10.5、`.delay-unit` 10，全用 `--text-3`）。
3. 数字列右对齐，单位跟数值不换行；字节拆「数值 + 单位」（`8.4` + `MB/s`），不要把整串塞进 15px 窄列。
4. 每秒刷新的数值只改文本，**绝不**做位移 / 缩放 / 滚动动画。

## 5 空间、圆角、描边、阴影

### 5.1 间距

`--space-1..8` = 4 / 8 / 12 / 16 / 20 / 24 / 32 / 48，实际用到前 6 档：

| 位置 | 值 |
|---|---|
| 页面外边距 / 页内节奏 | `14px var(--gutter) 24px`（gutter 20）/ `gap: var(--card-gap)` = 12 |
| 卡片内边距 / 卡片头 | 12 · `min-height 36`，`padding 6px 12px`（紧凑 6/8） |

### 5.2 圆角（3–12）

| Token | 值 | 用于 |
|---|---|---|
| `--radius-xs` / `-sm` | 3 / 4 | 复选框、kbd、图例点 / 小按钮、pill、chip、分段项、骨架块 |
| `--radius-md` | 6 | 按钮、输入框、导航项、日志区、tooltip |
| `--radius-lg` / `-xl` | 8 / 10 | 卡片、菜单、统计条、诊断条 / 模态、菜单栏面板 |

v1 的 20 / 26px 不再出现；任何「卡片套卡片」的圆角叠加都是错的。

### 5.3 描边与阴影

| 规则 | 说明 |
|---|---|
| 描边 | 一切分隔用 1px（`--hairline`）：卡片外框 `--line`、卡内分行 `--line-soft`、控件与浮层边 `--line-strong` |
| 阴影 | 卡片**没有**阴影，只有 1px 描边；只允许菜单 `--elev-2`、模态 `--elev-3`、面板 `--shadow-panel`、tooltip、toast |
| 焦点环 | `outline: 2px solid var(--accent)` + `offset 2px`；输入框另有 `box-shadow: var(--focus-ring)` |
| 禁止 | 内高光、外发光、彩色投影、多层阴影堆叠、玻璃高光 |

### 5.4 控件高度

| 控件 | 高 | Class |
|---|---|---|
| 按钮 / 小 / 大 · 图标按钮 | 26 / 22 / 30 · 26²（sm 22²） | `.btn` · `.btn-icon` |
| 输入框 / 分段控件 | 26（sm 24）· 24（sm 22，内项 20 / 18） | `.input` / `.segmented` |
| 开关 / 表头 / 表格行 | 30 × 18（滑块 14）· 26 · 30（节点 32、连接 34） | `.switch` / `.table th / td` |
| 行列表 / 导航 / 设置项 / 面板节点 | 34 / 28 / 34 / 32 | `.row` / `.nav-item` / `.field` / `.panel-node` |

## 6 两种窗口

### 6.1 主窗口 `main`

| 项 | 值 |
|---|---|
| 尺寸 / 最小 | 1160 × 760 / 960 × 640（`tauri.conf.json`） |
| 标题栏 | `titleBarStyle: "Overlay"` + `hiddenTitle: true`；交通灯浮在 `(18,20)`，故顶栏左内边距 84 |
| 顶栏 / 侧栏 | `--topbar-h` 46，`--bg` + 底部 1px `--line`，整条 `.drag`；顶栏右侧含「AI 助手」按钮（Sparkles，`⌘K` / `Ctrl+K` 打开 AI 模态框）；`--sidebar-w` 208，`--bg-deep` + 右侧 1px 线，分组「监控 / 配置」，底部内核/助手状态 + 版本 |
| 内容区 / 填满 | `.page` 纵向滚动、横向隐藏，`padding: 14px 20px 24px`；`.page-body.fill` + `.fill` + `.card.fill > .card-body` 让表格/图表吃掉剩余高度，不把空白留在底部 |

### 6.2 菜单栏面板 `panel`

| 项 | 值 |
|---|---|
| 尺寸 / 窗口 | 380 × 560（`--panel-w/-h`），`resizable: false`；`decorations:false`、`transparent:true`、`alwaysOnTop`、`skipTaskbar`、`shadow:false`、`acceptFirstMouse` |
| 视觉 | 纯色 `--surface` + 1px `--line-strong` + `--radius-xl` 10；**无玻璃模糊、无渐变、无高光**，`transparent` 只让圆角外露出桌面 |
| 阴影 / 位置 | CSS `--shadow-panel`，只向左右与下扩散；托盘水平居中、`GAP 6`，屏幕上半部往下弹、下半部往上弹，再夹进工作区（`MARGIN 4`） |

响应式：`@media (max-width: 1040px)` 时 `.grid-2-1` / `.grid-2` / `.grid-3` 全单列，`.stat-strip` 5 格改 2 列（`.stat` 左边线换顶边线）。960 × 640 无横向滚动：节点表 `min-width 680`、连接表 `min-width 660`，均小于 951 的内容宽度。面板固定 380 × 560，不参与响应式。

## 7 七个页面 + 面板

所有页面共享同一骨架：**页头（标题 + 描述 + 右侧动作）→ `.page-body`（12px 纵距）→ 内容**；只换内容不换骨架，且一页只有一个主按钮。

### 7.1 概览 `#/overview`

| 区 | 内容 |
|---|---|
| 页头 | desc `运行中 · 出口 <节点> · <协议>` 或 `已停止 · 启动后自动接管 TUN 与系统代理`；动作 **测速** + 刷新 IconButton（全页仅此一处） |
| 状态卡行 1 | 三段（`padding 10 12`）：① 状态点 + 运行中/已停止 + 已运行时长，副行 `PID x · 端口 y` + 复制；② 当前出口：名称 + 协议 · DelayPill + `切换`（ghost sm）；③ `.rate-pair` 下行/上行 `RateNumber` + 「近 60 秒下行」Sparkline 128×26 |
| 状态卡行 2 | 上边 1px `--line-soft`，`padding 7 12`：TUN / 系统代理 / DNS / 特权助手 四个 `StatusChip`（图标只染 ok/warn，off 全灰）+ 右侧 `重启`、`停止`/`启动` |
| 指标条 | 5 格：24 小时下行（foot 峰值）· 24 小时上行（foot 峰值）· 平均延迟（foot 当前 DelayPill）· 连接数（foot 峰值）· 运行时长（foot 更新时间） |
| 主栅格 | `.grid-2-1.fill`（1.6 : 1）：左「24 小时流量」AreaChart（`max(实测,200)`）+ legend（含均值）+ subtitle「均值 ↓ ↑ · N 采样点」；右「体检」前 5 条 `.check-row` + foot（可修复数 / 共 N 项）+ **体检并修复** |

### 7.2 节点 `#/nodes`

| 区 | 内容 |
|---|---|
| 页头 | desc `13 个节点 · 13 已启用 · 平均 451 ms`；动作 刷新 IconButton + **全部测速**（primary） |
| 工具条（卡内） | 搜索（名称/协议/地址）+ 筛选 Segmented（全部/已启用/已停用）+ 排序 Segmented（默认/延迟/名称/协议）+ spacer + 计数 `13 / 13` |
| 表格 | 单卡承载，`min-width 680`，行高 32，整行可点展开（`td colSpan=8`），容器 `role="region"` + `tabIndex 0`，带 `caption` |

| 列 | 宽 | 内容 |
|---|---|---|
| 状态 | 30 | `.node-dot` 6px：停用灰 / 当前出口绿 / 已启用未测速蓝 / 其余按延迟五档 |
| 名称 | flex | 当前节点前置 Check（12 蓝）+ 名称 12.5 + 备注 11 `--text-3` |
| 类型 / 服务器 | 104 / 150 | 协议小写原样 · mono `server:port`（截断 + title） |
| 带宽 / 延迟 | 88 / 80 | 右对齐 `450 Mbps` 或 `—` · 右对齐 `DelayPill`（未测速 `—`，测速中「测速中」） |
| 启用 / 详情 | 56 / 32 | 26×18 `Switch`（`stopPropagation`）· IconButton + ChevronDown（`aria-expanded`，键盘入口） |

展开区：6 个 `Kv`（协议/地址/上下行带宽/延迟/备注）+ 动作行（当前出口标记 或 **切换到该节点** + 测速 + 启用/停用）+ 停用时「已停用，不参与自动选择」。

### 7.3 连接 `#/connections`

| 区 | 内容 |
|---|---|
| 页头 | desc `39 条连接 · ↓ 6.4 GB ↑ 1.5 GB · 每 2 秒`（暂停时「已暂停刷新」）；动作 刷新 IconButton |
| 工具条 | 搜索（主机/IP/规则/进程）+ 网络 Segmented（全部/TCP/UDP）+ 去向 Segmented（全部/代理/直连）+ 自动刷新 Switch + spacer + `39 / 39` |

| 列 | 宽 | 内容 |
|---|---|---|
| 主机 | flex | 两行：域名/主机 12.5 + 次行 mono 11 `ip:port · 进程名` |
| 规则 | 13% | `shortRule()` 只留匹配器（去掉 `rule_set\|process\|domain_suffix\|geoip\|ip_cidr=` 前缀），title 留全文 |
| 链路 | 13% | mono `chains[0]`；`direct` 用 `--text-3` 弱化（唯一的「弱化 = 直连」约定） |
| 网络 | 7% | 大写 `TCP` / `UDP`，居中 |
| 上行 / 下行 / 持续 | 10% / 10% / 9% | 右对齐 mono；持续 `12s`/`3m`/`2h`，title 给完整时长 |

### 7.4 流量 `#/traffic`

| 区 | 内容 |
|---|---|
| 页头 | desc `最近 24 小时 · 170 个采样点 · 5 分钟粒度`；动作 Segmented 1 / 6 / 24 小时 |
| 指标条 | 4 格：峰值下行（foot 均值 ↓）· 峰值上行（foot 均值 ↑）· 区间下行（foot 占总量 %）· 区间上行（foot 占总量 %）；无数据时值 `—` |
| 主卡 | 全宽「速率曲线」：subtitle「近 N 小时 · 每 5 分钟采样」，`card-hd-action` 放 `ChartLegend`（含均值），AreaChart 高 = `max(实测, innerHeight-324, 180)` |
| 卡底 | 上边 1px `--line-soft`，一行 `.traffic-fact`：采样点 / 采样间隔 5 分钟 / 峰值连接数 / 均值 ↓ ↑ / 更新于 `HH:mm` |

### 7.5 分流规则 `#/rules`

| 区 | 内容 |
|---|---|
| 页头 | desc `强制代理 N · 强制直连 N · AI 专用 N · 进程 N`；动作两个带文字常规 `btn` 按钮：「更新规则集」（Download 图标，更新中显示「更新中…」并禁用）+「刷新」（RefreshCw 图标，加载中禁用） |
| 探测卡 | 标题「域名分流探测」，subtitle「同时展示 DNS 分流、解析 IP 与路由命中」，`card-hd-action` 三个 chip（代理 / 直连 / AI）；工具条：输入（域名或 URL，如 `https://api.openai.com/v1`，Enter 即探测）+ **探测**（primary）；结果留最近 5 条，重复域名置顶 |
| 探测表 | 26% / 22% / 36% / 16%：域名（mono）· DNS / 解析（`server · 首个 IP`，title 给全部 IP 或原因）· 命中规则（`#index` + reason + `→ outbound`；未命中「未命中 · 走默认 final」）· 结论 pill（`已拦截` danger / `AI 分组` accent / `走代理` accent / `直连` 中性 / `默认代理` muted） |
| AI 顾问卡 | 标题「AI 智能分流顾问」；subtitle 默认「分析当前活动连接与日志报错，发现误绕海外的国内/CDN 域名与 AI 服务」，分析后显示「已分析 N 条活动连接（M 条落入默认 final）」+ `· LLM 增强`（用 LLM 时）；动作「分析当前流量」+「LLM 深度分析」；诊断逐条 + 建议列表（域名 + confidence chip + `N 条连接` + reason + 操作按钮「加直连」/「加 AI 组」/「加代理」，采纳后变「已采纳」并禁用） |
| 强制名单（两列） | `.grid-2.fill`：强制代理 / 强制直连；`card-hd-action` = 计数「N 个」+ `清空`（ghost sm → 确认 Modal）；body 顶部「输入 + 添加」，中间单行规则列表（`RuleCard`，域名 mono + hover 删除 IconButton），卡底 `.rule-note`（代理：命中优先代理 + 远程 DNS，与直连 / AI 互斥；直连：排在规则集之前，可放行广告误杀或国内 AI/业务域名） |
| AI / 进程（两列） | `.grid-2.fill`：①「AI 专用分流」subtitle「可绑定独立纯净节点（防止 OpenAI / Claude 风控）」，action 为出口节点选择（`proxy` 跟随主出口 / `auto` 自动择优 / 节点名，变更即 `switch --group ai`）+ 清空（确认 Modal），输入（placeholder「例如 claude.ai / openai.com」）+ 添加，单行列表，note「走独立 ai 策略组并用远程 DoH 解析；与强制直连/代理互斥，热生效」；②「按进程分流」subtitle「输入可执行文件名（如 WeChat / DingTalk / Cursor），零重启热生效」，action 计数「N 个」，两段「直连进程（不走代理）」与「强制代理进程」（各 input +「加直连」/「加代理」+ 列表 `maxHeight 96`），note「按进程分流排在域名规则之前，需在 TUN 模式下由内核自动识别进程」 |
| 判定顺序 | 底部「判定顺序」卡（subtitle「按从上到下匹配，命中即停」）：四格 1 局域网与节点自身 → 2 分流模式 & 进程 & 显式名单（Direct/Global 模式、进程名单、强制代理/直连/AI 专用名单，均支持热更新）→ 3 规则集与 Apple CN（广告拦截 → geosite-gfw → Apple/iCloud 国内 CDN → geosite-cn → geoip-cn）→ 4 默认出口 |

### 7.6 日志 `#/logs`

| 区 | 内容 |
|---|---|
| 页头 | desc `实时 tail · 警告 2 · 错误 3`；动作 `日志目录` + `暂停`/`继续`（`aria-pressed`） |
| 诊断条 | 默认收起的一行：Chevron + 「诊断摘要」+ 错误/警告计数 chip；展开后每组分「标题 + N 行」（最多 3 行 + 「还有 N 行」）并有刷新按钮，`aria-expanded` / `aria-controls` |
| 日志卡 | 全宽「实时日志」，subtitle「显示 x / y 行」或「已暂停 · 新到 N 行」；工具条：搜索 + 级别 Segmented（全部/INFO/WARN/ERROR/DEBUG）+ 复制 / 重新读取 |
| 日志区 | `.log-view` `flex:1` 吃掉剩余高度；mono 11.5/19；时间戳 58px 弱化、级别 40px、消息可换行；`role="log"` + `tabIndex 0` |

### 7.7 设置 `#/settings`

| 区 | 内容 |
|---|---|
| 页头 | desc「外观、连接、内核与特权助手」；动作 重新读取（ghost） |
| 布局 / 设置项 | `.grid-2`：左 `.stack`（通用 / 连接），右 `.stack`（内核 / 特权助手 / AI 助手与 MCP / 数据与更新 / 关于）；设置项统一 `.field`（label 12.5 + hint 11.5 `--text-3`，右控件，行高 ≥34，`1px --line-soft` 分隔，末行无线） |
| AI 助手与 MCP | 卡标题「AI 助手与 MCP」，subtitle「不配置也可使用本地分流引擎；配置后开启 LLM 深度分析」；协议 Segmented（OpenAI 兼容 / Anthropic / Ollama）· 接口地址 · 模型 · API Key（仅存本地 `nodes.json` `0600`，已保存显示掩码、留空不改；Ollama 可留空）· 保存 AI 配置 + 复制 MCP 配置（`{"mcpServers":{"umbra":{"command":"<root>/umbra","args":["mcp"]}}}`） |
| 长值行 | `.field-trail-long` + `.field-item`：DNS、系统代理服务名、安装目录、Socket、数据目录 —— 右对齐、可换行、`overflow-wrap: anywhere` |
| 关于卡 | 24px 单色品牌图形 + 「Umbra」+ `v0.1.0 · 内核 x.y` + 一句本地优先说明 + 数据目录（mono）+ 退出（ghost） |

TopBar 右侧「AI 助手」按钮与 `⌘K` / `Ctrl+K` 打开 `AiCopilotModal`（标题「AI 分流与排障助手」，`role="dialog"`、`aria-modal`、Esc 关闭）：显示「本地引擎」或「LLM 增强」chip、问题输入与示例、回答，以及可一键热生效的「可执行建议」（`allow` / `deny` / `ai_domain` / `switch` / `switch_ai` / `mode`）。

保留全部原控件：主题 Segmented（深色/浅色/跟随系统）、减少动效、菜单栏速率、开机自启、重启内核、修复安装、体检并修复、助手安装/卸载、检查更新、日志目录、退出。**没有**渐变 logo，没有卡片内嵌卡片。

### 7.8 菜单栏面板 `panel`

| 区 | 内容 |
|---|---|
| 头部 | 两行：① StatusDot + 已连接/已停止（13/600）+ 竖向发丝线 + 节点名（12 `--text-2`，省略）；② mono 11 `--text-3`：`hysteria2 · 已运行 6 天 4 小时 · 451 ms`；右侧 Power（启停）+ Minus（隐藏），均 26px IconButton |
| 速率 / 曲线 | `.panel-rates` 下行/上行 22px mono（gap 28）+「下行 60 秒」标签 + 全宽 Sparkline（`width 320` / `height 28`，CSS 高度 auto 交给 viewBox），数据为 `rateHistory` 60 点（1 点/秒） |
| 开关 | 两行 `.field`：系统代理（**只读** `Switch disabled` + title 说明）、TUN（可点，开走 `restartTun`=`restart --tun`，关走 `restartSys`=`restart --no-tun`） |
| 快速节点 | 3 行 `.panel-node`（30px）：状态点 + 名称 + 类型 mono + 尾部（当前 Check / 否则 DelayPill）；当前出口置顶，其余按「已测速优先、延迟升序」补足；区头 `全部` → `openMainWindow("nodes")` |
| 页脚 | **打开主界面**（primary block）+ 退出 IconButton |

## 8 组件原语

### 8.1 `src/components/primitives.tsx`

| 导出 | 形态 | 关键 props |
|---|---|---|
| `Card` | `.card` + 可选 `.card-hd` | `title` `subtitle` `action` `tight` `interactive` `bodyClassName`（`lit` 已废弃） |
| `StatStrip` / `Stat` | 网格 / 单格 | `label` `value` `unit` `foot` |
| `StatusDot` / `DelayPill` | 6px 圆点（sm 5px）· `.delay[data-tone]` | `tone: ok\|warn\|danger\|accent\|muted` · `delay` `pending` `unit` `title` |
| `RateNumber` / `Sparkline` | `.rate-item` + `.rate-head[data-dir]` · 手写 SVG（stroke 1.25，默认只画线、不填面积） | `value` `direction` `label` `size` · `data` `width` `height` `tone` `fill`（默认 false） |
| `Switch` / `Progress` | `role="switch"` · `progressbar` | `checked` `onChange` `disabled` `label` `tone` · `value` `max` |
| `PageHeader` / `SectionHead` | `.page-header` · `.section-hd` | `title` `desc` `actions` · `title` `hint` `action` |
| `Toolbar` / `ToolbarSpacer` / `Segmented` | `.toolbar` · 弹性占位 · `role="group"` + `aria-pressed` | `className` · `value` `options` `onChange` `size` `ariaLabel` |
| `StatusChip` / `Kv` / `IconButton` | `.status-chip` · `.kv` · `.btn-icon` | `icon` `label` `value` `tone: ok\|warn\|off\|idle` · `k` `v` `title` · `icon` `label` `active` `variant` |
| `EmptyState` / `ErrorState` / `Skeleton` | `.empty` · 「数据加载失败」+ 重试 · 26px 灰条 | `icon` `title` `description` `action` · `message` `onRetry` · `rows` |
| `StateOrb` / `Metric` | **废弃** | 等价 `StatusDot` / 无卡片 Stat |

`src/components/charts.tsx`：`AreaChart`（`points` `series` `height` `formatValue` `formatAxis` `formatTime` `gridLines=4` `label`）与 `ChartLegend`（`series` `values`）。

### 8.2 核心 class（`ui.css`）

| Class | 作用 |
|---|---|
| `.card` / `.card-hd` / `.card-title` / `.card-sub` / `.card-body` / `.card-hd-action` | 卡片（8 圆角 + 1px 线，无阴影） |
| `.btn` + `-primary/-ghost/-danger/-ok/-sm/-lg/-block` / `.btn-icon` | 按钮族 |
| `.input` / `.input-group` / `.field*` / `.switch` / `.checkbox` / `.segmented` | 表单族 |
| `.pill` / `.chip` / `.dot` / `.delay` / `.status-chip` | 徽标与状态 |
| `.table` / `.table-wrap` / `.cell-main` / `.row-list` / `.row` / `.node-dot` | 表格与行列表 |
| `.menu` / `.menu-item` / `.modal*` / `.empty` / `.skeleton` | 浮层与空态 |
| `.toolbar` / `.divider` / `.section-hd` / `.truncate` / `.mono` / `.num` / `.hint` / `.sr-only` | 通用工具 |

### 8.3 用法

```tsx
<PageHeader title="节点" desc={`${total} 个节点 · ${enabled} 已启用 · 平均 ${avg} ms`}
  actions={<><IconButton icon={RefreshCw} label="刷新节点" /><button className="btn btn-primary">全部测速</button></>} />

<Stat label="平均延迟" value={avgDelay ?? "—"} unit="ms"
      foot={<span>当前 <DelayPill delay={activeDelay} pending={testing} /></span>} />
<Card className="fill" title="24 小时流量" subtitle={`均值 ↓${avgDown} ↑${avgUp}`} action={<ChartLegend series={SERIES} />}>
  <AreaChart points={points} series={SERIES} height={200} formatValue={formatRate} formatTime={fmt} />
</Card>
```

页面级样式写在 `src/styles/pages/<page>.css`，由页面顶部 `import "@/styles/pages/<page>.css";` 引入，页面根 class 用 `.overview-page` / `.nodes-page` / `.conn-page` / `.rules-page` / `.logs-page` / `.settings-page` / `.panel`（流量页无根 class，用 `.traffic-*` 前缀）；不要再往 `ui.css` 塞页面样式（`styles/pages.css` 已删除）。

## 9 动效

| 场景 | 时长 / 曲线 | 允许变什么 |
|---|---|---|
| hover、按下、选中 | `--dur-1` 90ms `--ease-out` | 只变 `background` / `color` / `border-color` |
| 开关滑块、chevron 翻转 | `--dur-2` 120ms `--ease-out` | 只变 `transform` |
| 模态进出 | 160ms 遮罩淡入 / 180ms 面板（opacity + 6–10px 位移 + 0.985→1） | framer-motion |

禁止：`@keyframes` 装饰动画（全仓 0 个）、呼吸点、扫光、页面切换位移、图表 draw-in、数字滚动。数值每秒刷新，任何持续动画都是噪音。

`prefers-reduced-motion: reduce` 与设置里的「减少动效」（`data-reduce-motion="true"`）走同一条兜底：`animation-duration` / `transition-duration` 压到 `.01ms`、`animation-iteration-count: 1`、`scroll-behavior: auto`；React 侧同时把模态位移与缩放归零。

## 10 数据表达

| 状态 | 表达 |
|---|---|
| 运行中 / 已停止 | `StatusDot` ok + 「运行中」，侧栏「内核运行中」，顶栏状态块可点回概览；停止时灰点 + 「已停止」/「内核未运行」，状态卡副行给下一步「启动后自动接管 TUN 与系统代理」 |
| 出错 | 页面级 `ErrorState`（「数据加载失败」+ 重试），不整页 toast |

流量图规则（`charts.tsx` 已实现，页面不要绕开）：上下行**共用一条纵轴**（0 → `niceCeil`），不做双轴；横向网格 4 条、无竖网格，刻度 mono 10px `--text-3`；hover 出虚线十字线 + 2px 方点 + `.chart-tip`（时间/下行/上行，`--surface-raised` + `--elev-2`）；相邻采样间隔 > `max(15min, 3×中位间隔)` 时断线（休眠空洞不画假直线）；面积是扁平填充、无渐变，首帧不画线动画。Y 轴刻度统一交给 `byteAxisLabel(value, max)`（见 `lib/format.ts`）：单位由轴顶 `max` 决定，整根轴共用，不允许同轴出现 `1.5 MB / 768 KB` 混排。区间累计用量用 `sumCounterDeltas(samples)` 逐段累加（内核重启会让累计计数器归零，`last - first` 会变成 0）。

| 场景 | 表达 |
|---|---|
| 首次加载 / 无数据 | `Skeleton`（卡片保持形状、26px 条，**不用 spinner**）· `EmptyState`（图标 22 + 标题 12.5 + 一句「下一步做什么」+ 可选按钮） |
| 局部失败 / 页面崩溃 | `ErrorState` 替换该卡片内容，重试 `btn-sm` · `PageBoundary`「页面渲染出错」+ 重试，外壳与侧栏仍可用 |

## 11 可访问性

| 项 | 约定 |
|---|---|
| 焦点环 | 全局 `outline: 2px solid var(--accent)` + `offset 2px`；滚动容器用 `-2px` 内嵌；不用 `box-shadow` 顶替（会被高特异性规则盖掉） |
| 键盘 | Tab 到所有控件；可滚动容器（主内容、表格、日志、模态 body）都 `tabIndex={0}`；模态 Tab 闭环 + Esc 关闭 + 焦点归还；菜单 ↑↓ Home End Esc |
| 语义 / 播报 | 表格 `caption` + `th scope`；日志 `role="log"`；开关 `role="switch"`；分段 `role="group"` + `aria-pressed`；模态 `aria-modal` + `aria-labelledby`；诊断条 `aria-expanded`/`aria-controls`。live region 只播「代理运行中 / 已停止」，每秒刷新的速率、延迟**不播** |
| 非颜色通道 | 状态 = 点 + 文字；延迟 = 数字 + 色；图表 = 图例 + 数值；直连 = 文字 + 弱化色 |
| 命中区 / 偏好 | 按钮 26、小按钮 22（下限）、图标按钮 26²；面板开关行整行可点；`prefers-reduced-motion` 与「减少动效」双路径一致 |

## 12 实现约定

1. **`tokens.css` 是唯一事实来源**：颜色、圆角、间距、字号、时长、窗口尺寸全取 token；组件与页面里不出现 hex、不出现 `rgba()` 字面量。
2. **页面 CSS 只写 `var(--token)`**，需要新语义先在 `tokens.css` 加，再在页面用；状态用 `data-*`（`data-tone` / `data-active` / `data-open` / `data-paused`），不要拼 class 名。
3. **深色优先**：先写深色，再用 `:root[data-theme="light"]` 覆盖；浅色不保留深色假设（如亮青文字）。
4. 分层：`app.css` 只管外壳（顶栏/侧栏/`.page`/栅格/填满工具/toast），`ui.css` 只管组件，页面样式按页拆分。
5. 图标统一 `lucide-react`：正文 13、按钮 13（sm 12 / lg 14）、导航 14、空态 22、状态点 6；品牌图形是手写 SVG，不用 lucide 的 wifi。
6. Tailwind 4 只用于一次性布局微调；**不用** Tailwind 颜色工具类（`bg-blue-500` 会绕过 token）。
7. 窗口常量必须用 token：`--sidebar-w` / `--topbar-h` / `--gutter` / `--panel-w` / `--panel-h`。
8. 走查：mock 下 `?theme=light|dark` 覆盖主题（真机无效），hash `#/panel` 进面板；`bash scripts/shot.sh <page> [dark|light]` 输出 2x 图到 `/tmp/shots/`；dev server 只监听 `::1`，必须用 `http://localhost:1420`。
9. 动效优先 CSS transition；只有模态与 toast 用 framer-motion，且都要接 `useMotionReduced()`。

## 13 验收清单

```bash
cd macos
pnpm exec tsc --noEmit                  # 类型
pnpm build                              # tsc --noEmit && vite build
pnpm lint                               # eslint src --max-warnings 0
pnpm test                               # vitest run
bash scripts/shot.sh <page> [dark|light] # overview|nodes|connections|traffic|rules|logs|settings|panel → /tmp/shots/
```

- [ ] 没有渐变、发光、彩色投影、eyebrow、呼吸点；全仓 `@keyframes` 为 0。
- [ ] 全界面只有一个蓝；绿/黄/红只出现在状态文字、圆点、小徽标、危险按钮。
- [ ] 卡片无阴影、8px 圆角；无 20/26 圆角；控件 26、表格行 30、导航行 28、设置行 34。
- [ ] 深浅两套主题都自查：卡片、输入框、按钮、表格、图表、面板描边。
- [ ] 长内容不破局：节点名、备注、规则、路径、IPv6 地址在容器内省略或换行，不挤出按钮、不涂到隔壁卡。
- [ ] 所有数字等宽，每秒刷新时列宽不抖、数字不裂。
- [ ] 960 × 640 无横向滚动；1160 × 760 无大块空白（列表/图表填满剩余高度）。
- [ ] Tab 走完全部可交互元素，焦点环可见；模态焦点闭环；日志与表格可键盘滚动。
- [ ] `prefers-reduced-motion` 与「减少动效」下没有任何持续动画。

## 14 已知取舍

1. **上下行共用纵轴**：上行贴着基线显得很小，但这是真实值；要更易读就加显式「上行 ×10」标注，不要偷偷双轴。
2. **`--glass*` 保留但不用**：面板与模态都是纯色，玻璃 token 只为清理前的兼容存在。
3. **最小按钮 22px** 低于 24px 触控建议值，桌面鼠标可接受；面板开关行做了整行命中补偿。
4. **`--tone-good` 借用 `--accent`**：蓝同时表示「交互」与「延迟良好」，所以延迟色只许出现在 `.delay` 与 `.node-dot`。
5. **日志不虚拟滚动**：一次读 300 行、原地追加，19px 行高下足够；超过 1000 行再谈虚拟化。
6. **面板的系统代理开关只读**：Rust 侧只暴露读取接口，面板与设置页都按「可读不可写」呈现，等后端补写接口再放开。
7. **规则页「判定顺序」是静态说明**：顺序抄自 `umbra` 的路由规则生成逻辑，新增规则类型时要同步改这段文案。

## 15 Do / Don't

| Do | Don't |
|---|---|
| 用 1px 发丝线 + 平面底做层级 | 用阴影、内高光、渐变堆立体感 |
| 一个蓝承担全部交互强调 | 给「上行/成功/装饰」再开一个色相 |
| 数字 mono + `tabular-nums`，单位小两号 | 大数字加宽字距、单位与数值同号 |
| 状态 = 点 + 文字 | 只用色块表达成功/失败 |
| 一页一个主按钮 | 页头、hero、快捷卡三处重复同一动作 |
| 表格行 30、卡片 8 圆角 | 行高 44、卡片 20 圆角 |
| 动效只解释因果（hover/选中/浮层） | 呼吸、扫光、入场位移、数字滚动 |
| 语义色只做文字/圆点/小徽标 | 用 `--danger` 铺整块底或整行底 |

## 16 截图与图版

- **改版后**：`macos/design/screens-v04/` 16 张（7 页 + 面板 × 深浅），由 `bash scripts/shot.sh <page> [dark|light]`（CDP 截图）生成，主窗 1160×760 @2x、面板 380×560 @2x。这是当前界面的权威图版；另有 `real-overview-dark.png` / `real-overview-light.png` 是 release 包真机运行截图（1160×760，真实数据，深浅各一张）。
- **改版前**：`macos/design/screens/`（v0.3 的 `app-*.png`、`panel-*.png`、`window-*.png`、`preview-*.png`）只作历史对照，**不代表当前界面**。
- `macos/design/preview.html` 已改写为 v0.4 截图画廊：顶部「这次改了什么」，下面「改版前 / 改版后深色 / 改版后浅色」，浏览器直接打开即可。设计与实现出现偏差时优先信真机与 `tokens.css`，并**回到 token/组件层修**，不要在页面里写死颜色。
