# ProxyCtl UI 改版 v0.4 施工规范（近单色 / 单蓝 / 紧凑工具）

> 用户原话（m00007）：**「我觉得我们的UI/UX太丑了， 另外看起来太花里胡哨了」**
> 已确认方向：**连信息架构一起重做**（不是换皮）+ **近单色 + 单蓝**。
> 参照物：macOS 活动监视器 / 控制台 / 系统设置、Surge、Proxyman 那种「信息密度高、层级靠灰阶和发丝线」的专业工具。
> 本文是施工合同：与本文件冲突的旧样式（`styles/pages.css`、`design/preview.html`）一律以本文为准。

## 1. 硬性设计约束（违反即返工）

禁止：
- 渐变（含图表渐变填充、按钮渐变、卡片渐变、背景极光）；`--grad-*` / `--card-grad*` 已全部降级为扁平值，不要再引用。
- 发光/光晕/彩色投影/呼吸点动画；`--shadow-accent`、`--accent-glow` 已废弃。
- 装饰性动效：无页面切换动画、无入场位移、无 `orb` 呼吸。过渡只允许颜色/背景，时长 ≤ 160ms。
- 大写 + 宽字距的英文 eyebrow（`OVERVIEW` / `NODES`…）：`PageHeader` 已删除该视觉，不要再加。
- 彩色大块底色、第三种强调色（青/紫已合并到蓝）。
- 大数字加宽字距（旧版 `91 . 4` 的元凶）：数值用 `font-variant-numeric: tabular-nums`，字距只能 ≤ 0，单位必须小一号并弱化。
- 一个页面里同一动作出现两次（旧版页头按钮 + hero 按钮 + 快捷操作卡三处重复测速/重启）。

必须：
- 只有 **一个蓝色** `--accent` 承担交互强调；绿/黄/红只用于状态文字、圆点、小徽标。
- 卡片 = 平面底色 + 1px 发丝线，**无阴影**；阴影只给菜单/模态/面板窗口。
- 圆角：控件 6px、卡片 8px、弹层 10–12px、徽标 4px；不要再出现 20/26px。
- 控件高度：按钮 26（sm 22 / lg 30）、输入 26、表格行 30、导航行 28、设置行 34。
- 所有颜色/尺寸来自 `styles/tokens.css`；页面 CSS 只写 `var(--token)`，不写死 hex。
- 中文界面；保留原有全部功能、快捷键、aria 语义（`role=log`、label、键盘可达）。

## 2. 设计语言速查

- 表面：`--bg` 窗口 / `--bg-deep` 侧栏与内凹井 / `--surface` 卡片 / `--surface-2` 控件 / `--surface-3` 选中。
- 文本：`--text` 主 / `--text-2` 次 / `--text-3` 辅助（11.5–12px）。
- 字号：页标题 17/600；卡标题 12.5/600；正文 12–13；辅助 11–11.5；数字等宽 11.5–15（主 KPI 15，面板速率 18–22 上限）。
- 间距：页内 `gap: var(--card-gap)`=12；卡片内边距 12；页边距 `14px var(--gutter)=20px 24px`。
- 布局：`.page-body`（纵向 flex，gap 12）+ `.stat-strip` + `.grid-2-1`（1.6:1）/ `.grid-2` / `.stack`。窗口最小 960×640，1040px 以下自动单列。
- 图表：只有蓝色深浅（`--chart-down` 蓝 / `--chart-up` 浅蓝），扁平面积填充，无渐变。`AreaChart` 已改造，直接复用。

## 3. 信息架构（按页）

### 概览（Overview）
1. `PageHeader`：标题「概览」；desc 一行动态摘要（运行中 · 出口 · 类型 / 已停止）；actions：`测速`（btn）+ `刷新`（IconButton）。
2. **状态卡**（Card，两行）：
   - 第一行：`StatusDot` + 运行中/已停止 + `已运行 6 天 4 小时` + `PID 65721 · 端口 10808`（mono 弱化）；中部：当前出口 `vps-hy2` + `hysteria2 · 451 ms` + 「切换」ghost 按钮 → `navigate("nodes")`；右侧：下行/上行速率（`RateNumber` md）+ 60s `Sparkline` 128×28。
   - 第二行（发丝线上边）：`StatusChip` 行：TUN / 系统代理 / DNS / 特权助手 + 右侧 `重启`(btn) `停止`(btn-danger)。
3. **StatStrip 5 格**：24h 下行 / 24h 上行 / 平均延迟 / 连接数 / 运行时长；`foot` 放峰值或更新时间。
4. `.grid-2-1`：左 `24 小时流量`（AreaChart height≈220，legend 放 card-hd-action，sub 放「均值 ↓x ↑y · N 采样点」）；右 `体检`（前 5 条 check-row + 「体检并修复」按钮，空态/正常态都要好看）。
5. 删除：hero 大卡、发光球、ONLINE 胶囊、4 张指标卡、节点列表卡、快捷操作卡、Kv 当前状态卡、重复的停止/重启。

### 节点（Nodes）
1. PageHeader「节点」+ desc「13 个节点 · 13 已启用 · 平均 451 ms」；actions：刷新(IconButton) + `全部测速`(btn-primary)。
2. 一个全宽 Card 承载工具栏 + 表格：工具栏 = 搜索框（名称/协议/地址）+ `Segmented` 筛选（全部/已启用/已停用）+ `Segmented` 排序（默认/延迟/名称/协议）+ spacer + 计数「13 / 13」。
3. 表格列：状态点 24 / 名称（主名 + remark） / 类型 90 / 服务器（mono，可截断） / 带宽 88 / 延迟 80 / 启用 56 / 详情 32。
   - 行高 30–34；当前节点 `data-active` 轻底色 + 名称前 `Check`；点击行展开详情（协议/地址/上下行/延迟/备注 + 切换/测速/启停），展开行用 `td colSpan` 铺满。
   - 延迟用 `DelayPill`；未测速显示 `—`（text-3），不要「未测速」大字。
4. 删除：4 张汇总 Metric 卡、行内大开关色块（换 26px `Switch`）。

### 连接（Connections）
1. PageHeader「连接」+ desc「39 条连接 · ↓ 6.4 GB ↑ 1.5 GB · 每 2 秒」；actions：刷新(IconButton)。
2. 全宽 Card：工具栏 = 搜索 + 网络 `Segmented`（全部/TCP/UDP）+ 去向 `Segmented`（全部/代理/直连）+ 「自动刷新」`Switch` + spacer + 计数。
3. 表格列：主机（host + `ip:port · 进程名` 次行，2fr）/ 规则 0.8fr / 链路 0.8fr（direct 用弱化色）/ 网络 56 / 上行 80 / 下行 80 / 持续 72。全部数字右对齐等宽。
4. 删除：4 张 Metric 卡（数字进 desc/工具栏）、`net-tag` 彩色小方块。

### 流量（Traffic）
1. PageHeader「流量」+ desc「最近 24 小时 · 170 采样点 · 5 分钟粒度」；actions：`Segmented` 1/6/24 小时。
2. `StatStrip` 4 格：峰值下行 / 峰值上行 / 区间下行 / 区间上行（foot 放均值）。
3. 全宽 Card「速率曲线」：AreaChart height≈240；card-hd-action 放 legend（含均值）；**卡片底部一行**（发丝线上边）放 采样点 / 采样间隔 / 峰值连接数 / 均值 上行·下行，用 `.status-chips` 或 inline kv —— 不允许右侧留一大块空白。
4. 删除：`.grid-2-1` 右侧「区间摘要」独立卡。

### 规则（Rules）
1. PageHeader「分流规则」+ desc「强制代理 n · 强制直连 m · 探测实时」；actions：刷新。
2. 全宽 Card「域名分流探测」：工具栏 = 输入框（域名/URL）+ `探测`(btn-primary) + 右侧 totals（`chip` 代理 n / 直连 m）；结果用 3 列表格（域名 / 命中规则 / 结论 pill：走代理·直连·默认），最多显示最近 5 条；空态一行提示。
3. `.grid-2`：强制代理 / 强制直连 两张 Card：card-hd-action = 计数 + `清空`(btn-ghost btn-sm，Modal 确认)；body 顶部「输入 + 添加」行，下面规则列表（单行，域名 mono + hover 出现删除 IconButton；空态文案）。
4. 删除：explain 时间线序号圆点/装饰线；保留 Modal 语义与键盘行为。

### 日志（Logs）
1. PageHeader「日志」+ desc「实时 tail · 300 行 · 错误 2 / 警告 3」；actions：`日志目录`(btn) + `暂停/继续`(btn)。
2. 诊断摘要改为**可折叠条**（默认收起）：一行「错误 2 · 警告 3 · 展开分组」，展开后显示 log-groups（每组标题 + 前 3 行），不占右侧整列。
3. 全宽 Card「实时日志」：工具栏 = 搜索 + level `Segmented`（全部/INFO/WARN/ERROR/DEBUG）+ spacer + 复制/重读 IconButton；
   `.log-view` 高约 `calc(100vh - 210px)`，`font-size 11.5 / line-height 19`，ts 弱化，level 40px，msg 可换行；未跟随态「回到最新」按钮保持。
4. 错误/警告行只上文字色，不用整行底色。

### 设置（Settings）
1. PageHeader「设置」+ desc「外观、连接、内核与特权助手」；actions：`重新读取`(btn-ghost)。
2. 两列纵向堆叠（`.grid-2` 里各放 `.stack`）：左 = 通用 / 连接；右 = 内核 / 特权助手 / 数据与更新 / 关于。
3. 设置项统一 `.field`（34px，label 左 / 控件右，发丝线分隔）；端口、DNS、系统代理等长值行用 `.field-trail-long` + `.field-item`。
4. 关于卡：24px 品牌图形（单色描边）+ ProxyCtl 版本 + 一句话本地优先说明 + 数据目录（mono）+ 退出按钮；不要渐变 logo。
5. 所有原控件与行为（主题/减少动效/菜单栏速率/自启/重启内核/修复安装/体检/助手安装卸载/检查更新/日志目录/退出）都要保留。

### 菜单栏面板（Panel, 380×560）
1. 纯色 `--surface` + 1px 描边 + 10px 圆角；**不要玻璃模糊/渐变**（窗口本身 transparent，浏览器 mock 下透明，卡片自己铺满）。
2. 头部 40px：`StatusDot` + 已连接/已停止（13/600）+ 节点名（12 text-2）+ spacer + 隐藏 `Minus` IconButton；次行 mono「hysteria2 · 已运行 6 天 4 小时 · 451 ms」（11 text-3）。
3. 速率区：`↓ 91.4 KB/s` `↑ 1.2 KB/s`（18px mono）+ 60s 下行 Sparkline 全宽 28px 高。
4. 开关区：两行 `.field`：系统代理 / TUN（Switch + 状态文字）。
5. 快速节点：3 行 30px（dot + 名称 + 类型 + 延迟），当前项 `Check`，点击切换；`全部` 链接 → `openMainWindow("nodes")`。
6. 底部：`打开主界面`(btn-primary btn-block) + 退出（IconButton）。
7. 删除：发光球、panel-meta、2×2 快捷开关宫格、panel-foot 双大按钮、玻璃高光。

## 4. 文件边界（严格）

| 归属 | 文件 |
| --- | --- |
| Lead（只读，不要改） | `src/styles/tokens.css`、`src/styles/ui.css`、`src/styles/app.css`、`src/components/primitives.tsx`、`src/components/charts.tsx`、`src/components/TopBar.tsx`、`src/components/Sidebar.tsx`、`src/App.tsx`、`src/lib/mock.ts`、`package.json`、任何 `src-tauri/` |
| A | `src/pages/Overview.tsx`、`src/styles/pages/overview.css` |
| B | `src/pages/Nodes.tsx`、`src/pages/Connections.tsx`、`src/components/NodeRow.tsx`、`src/styles/pages/nodes.css`、`src/styles/pages/connections.css` |
| C | `src/pages/Rules.tsx`、`src/pages/Logs.tsx`、`src/components/RuleCard.tsx`、`src/components/LogRow.tsx`、`src/styles/pages/rules.css`、`src/styles/pages/logs.css` |
| D | `src/pages/Traffic.tsx`、`src/pages/Settings.tsx`、`src/pages/Panel.tsx`、`src/styles/pages/traffic.css`、`src/styles/pages/settings.css`、`src/styles/pages/panel.css` |

- 每个页面文件顶部 `import "@/styles/pages/<page>.css";`（Vite 支持，顺序在 app.css 之后）。
- `styles/pages.css` 已废弃（Lead 会删除）；**不要 import 它，不要往里加样式**。
- 缺原语/缺 token → send_message 给 lead，不要自己改共享文件，也不要在页面里造第二套按钮/卡片。

## 5. 可用原语与 class

React（`@/components/primitives`）：`Card`、`StatStrip`/`Stat`、`StatusDot`、`RateNumber`、`DelayPill`、`Sparkline`、`Switch`、`PageHeader`、`Toolbar`/`ToolbarSpacer`、`Segmented`、`StatusChip`、`EmptyState`/`ErrorState`/`Skeleton`、`Kv`、`Progress`、`IconButton`、`SectionHead`；`@/components/charts`：`AreaChart`、`ChartLegend`；`@/components/Modal`：`Modal`（勿改）。
class（`ui.css`，直接用）：`.card/.card-hd/.card-hd-main/.card-title/.card-sub/.card-hd-action/.card-body/.card-tight/.card-interactive`、`.page-header/.page-title/.page-desc/.page-actions`、`.toolbar/.toolbar-spacer`、`.btn/.btn-primary/.btn-ghost/.btn-danger/.btn-ok/.btn-sm/.btn-lg/.btn-icon/.btn-block`、`.pill(-ok/-warn/-danger/-accent/-muted/-sm)`、`.dot[data-tone]`、`.chip(-accent/-ok/-warn/-danger)`、`.delay[data-tone]`、`.status-chips/.status-chip`、`.input/.input-sm/.input-group`、`.field/.field-label/.field-hint/.field-trail/.field-trail-long/.field-item`、`.switch/.checkbox`、`.segmented`、`.table/.table-wrap/.cell-main/.num/.mono`、`.row-list/.row/.row-main/.row-title/.row-sub/.row-trail/.node-dot`、`.kv/.progress/.rate/.rate-item/.rate-lg`、`.chart*`、`.log-view/.log-row/.log-ts/.log-level/.log-msg`、`.check-row/.check-icon`、`.empty/.skeleton`、`.menu`、`.modal*`、`.stat-strip/.stat/.stat-label/.stat-value/.stat-unit/.stat-foot`、`.stack/.grid-2/.grid-2-1/.grid-3/.page-body/.settings-grid`。
可用 token：见 `tokens.css`（`--accent`、`--ok`、`--warn`、`--danger`、`--text*`、`--surface*`、`--line*`、`--chart-*`、`--radius-*`、`--card-gap`、`--gutter`…）。

## 6. 验收与截图（每人都要自检并附图）

- dev server（Lead 已起，勿重启）：`http://localhost:1420`（vite 只监听 ::1，必须用 localhost）
- 截图：`bash scripts/shot.sh <page> [dark|light]` → `/tmp/shots/<page>-<theme>.png`，用 `read_image` 看；页面 `overview|nodes|connections|traffic|rules|logs|settings|panel`。
- 类型检查：`cd macos && pnpm exec tsc --noEmit`（只看自己文件的报错；别人的报错忽略，最后 Lead 统一收口）。
- 视觉自检清单：无渐变/发光/eyebrow；只有一个蓝；深浅两套主题都看；数字不裂、单位弱化；页面无大块空白；同一动作不重复；960×640 不横向溢出；键盘 Tab 可达；空态/加载态不塌。
- 提交前把自检截图路径、改动文件、未解决问题发给 lead（5–10 行）。
