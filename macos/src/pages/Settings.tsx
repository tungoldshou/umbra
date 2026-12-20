// 设置：通用 / 连接 / 内核 / 特权助手 / 数据与更新 / 关于。
// 两列纵向堆叠，所有设置项统一 34px 发丝线行；交互强调只有 --accent 单蓝。
import { useEffect, useState } from "react";
import {
  Activity,
  ArrowUpCircle,
  Copy,
  Download,
  FolderOpen,
  Info,
  LogOut,
  RefreshCw,
  Save,
  ShieldCheck,
  Sparkles,
  Trash2,
  Wrench,
} from "lucide-react";
import { backend } from "@/lib/backend";
import { toastError, toastInfo, toastOk } from "@/lib/errors";
import { formatDuration } from "@/lib/format";
import { copyText } from "@/lib/hooks";
import { quitApp } from "@/lib/window";
import type { AiConfigSafe, ThemeMode, UpdateInfo } from "@/lib/types";
import { useDataStore } from "@/stores/data";
import { useUiStore } from "@/stores/ui";
import { Card, ErrorState, PageHeader, Segmented, Skeleton, Switch } from "@/components/primitives";
import "@/styles/pages/settings.css";

const THEME_OPTIONS: Array<{ value: ThemeMode; label: string }> = [
  { value: "dark", label: "深色" },
  { value: "light", label: "浅色" },
  { value: "system", label: "跟随系统" },
];

/** CLI 的 tag 是机器名，界面上要给人看的中文。 */
const TAG_LABEL: Record<string, string> = {
  "pc-proxy-domains": "走代理名单",
  "pc-direct-domains": "直连名单",
  "pc-ai-domains": "AI 专用名单",
  "pc-proxy-processes": "代理进程名单",
  "pc-direct-processes": "直连进程名单",
  active: "当前节点",
};

function tagLabel(tag: string): string {
  return TAG_LABEL[tag] ?? tag;
}

export function SettingsPage() {
  const boot = useDataStore((state) => state.boot);
  const bootStatus = useDataStore((state) => state.bootStatus);
  const snapshot = useDataStore((state) => state.snapshot);
  const busy = useDataStore((state) => state.busy);
  const setBusy = useDataStore((state) => state.setBusy);
  const saveSettings = useDataStore((state) => state.saveSettings);
  const runPriv = useDataStore((state) => state.runPriv);
  const installHelper = useDataStore((state) => state.installHelper);
  const uninstallHelper = useDataStore((state) => state.uninstallHelper);
  const loadBootstrap = useDataStore((state) => state.loadBootstrap);

  const themeMode = useUiStore((state) => state.themeMode);
  const setThemeMode = useUiStore((state) => state.setThemeMode);

  const [update, setUpdate] = useState<UpdateInfo | null>(null);
  const [checking, setChecking] = useState(false);

  const [aiCfg, setAiCfg] = useState<AiConfigSafe | null>(null);
  const [aiProvider, setAiProvider] = useState("openai");
  const [aiEndpoint, setAiEndpoint] = useState("");
  const [aiModel, setAiModel] = useState("");
  const [aiKeyDraft, setAiKeyDraft] = useState("");
  const [savingAi, setSavingAi] = useState(false);

  useEffect(() => {
    void backend
      .aiConfigGet()
      .then((cfg) => {
        setAiCfg(cfg);
        setAiProvider(cfg.provider);
        setAiEndpoint(cfg.endpoint);
        setAiModel(cfg.model);
      })
      .catch(() => undefined);
  }, []);

  async function saveAiConfig() {
    if (savingAi) return;
    setSavingAi(true);
    try {
      const next = await backend.aiConfigSave({
        provider: aiProvider,
        endpoint: aiEndpoint,
        model: aiModel,
        ...(aiKeyDraft.trim() ? { apiKey: aiKeyDraft.trim() } : {}),
      });
      setAiCfg(next);
      setAiKeyDraft("");
      toastOk("AI 接口配置已保存", `${next.provider} · ${next.model}`);
    } catch (error) {
      toastError(error, "保存 AI 配置失败");
    } finally {
      setSavingAi(false);
    }
  }

  async function copyMcpSnippet() {
    const cliPath = `${boot?.root ?? "/Users/zc/Projects/proxyctl"}/proxyctl`;
    const snippet = JSON.stringify(
      { mcpServers: { proxyctl: { command: cliPath, args: ["mcp"] } } },
      null,
      2,
    );
    const ok = await copyText(snippet);
    if (ok) toastOk("已复制 MCP 配置", "可粘贴到 Claude Code / Cursor / T3 Code MCP 配置中");
  }

  const settings = boot?.settings ?? null;
  const helper = boot?.helper ?? null;

  async function patchSettings(patch: Parameters<typeof saveSettings>[0]) {
    const next = await saveSettings(patch);
    if (!next) toastError(null, "设置保存失败");
  }

  // 应用配置：只做「能热的」和「报告要重启的」，绝不偷偷重启内核。
  // 真要重启用户点旁边的「重启内核」（走特权助手，TUN 模式也免 sudo）。
  // 失败也保留 CLI 的 state/code/detail，按「回滚 / 已停 / 其他」分别说清楚。
  async function applyConfig() {
    if (busy) return;
    setBusy("apply");
    try {
      const result = await backend.applyConfig();
      const applied = result.applied.map(tagLabel).join("、");
      const pending = result.cold.map((item) => item.label).join("、");
      if (!result.ok) {
        const fallback =
          result.state === "rolled_back"
            ? "重启失败，已回滚到旧配置"
            : result.state === "failed"
              ? "重启失败且内核已停止"
              : "应用配置失败";
        const hint =
          result.state === "rolled_back"
            ? "内核仍在跑旧配置；修好配置后可再试"
            : result.state === "failed"
              ? "内核当前没有运行，检查配置后重新启动"
              : "看「日志」页的报错，或跑 proxyctl apply --dry-run 看会改什么";
        toastError({
          code: `apply_${result.code}`,
          message: result.detail.trim() || fallback,
          hint,
        });
        return;
      }
      // 内核没跑时 CLI 只校验并写盘；此时说「配置已是最新」是谎报。
      if (result.pid == null) {
        toastInfo("配置已校验并写好", "内核未运行，下次启动生效");
        return;
      }
      if (result.needs_restart) {
        if (result.applied.length > 0) {
          toastInfo(
            "已热生效，另有改动待重启",
            `${applied}；另有 ${result.cold.length} 项需重启内核${pending ? `：${pending}` : ""}`,
          );
        } else {
          toastInfo("这些改动必须重启内核才生效", pending || undefined);
        }
        return;
      }
      if (result.applied.length > 0) {
        toastOk("已热生效", `${applied}（内核没重启）`);
        return;
      }
      toastInfo("配置已是最新", result.detail || undefined);
    } catch (error) {
      toastError(error, "应用配置失败");
    } finally {
      setBusy(null);
    }
  }

  async function checkUpdate() {
    setChecking(true);
    try {
      const info = await backend.checkUpdate();
      setUpdate(info);
      if (info.up_to_date) toastOk("已是最新版本", info.current);
      else toastInfo("发现新版本", info.latest ? `${info.current} → ${info.latest}` : undefined);
    } catch (error) {
      toastError(error, "检查更新失败");
    } finally {
      setChecking(false);
    }
  }

  if (bootStatus === "error" && !boot) {
    return (
      <div className="page-body">
        <PageHeader title="设置" desc="外观、连接、内核与特权助手" />
        <ErrorState message="配置读取失败，请确认 ProxyCtl 安装完整。" onRetry={() => void loadBootstrap()} />
      </div>
    );
  }

  if (!boot || !settings) {
    return (
      <div className="page-body">
        <PageHeader title="设置" desc="外观、连接、内核与特权助手" />
        <Card title="通用">
          <Skeleton rows={6} />
        </Card>
      </div>
    );
  }

  const proxied = Object.entries(snapshot?.sysproxy ?? {}).filter(([, state]) => state.enabled);

  return (
    <div className="page-body settings-page">
      <PageHeader
        title="设置"
        desc="外观、连接、内核与特权助手"
        actions={
          <button type="button" className="btn btn-ghost" onClick={() => void loadBootstrap()}>
            <RefreshCw aria-hidden="true" />
            重新读取
          </button>
        }
      />

      <div className="grid-2">
        <div className="stack">
          <Card title="通用" subtitle="外观与启动行为">
            <div className="field">
              <div>
                <div className="field-label">主题</div>
                <div className="field-hint">浅色 / 深色 / 跟随系统外观</div>
              </div>
              <div className="field-trail">
                <Segmented
                  value={themeMode}
                  options={THEME_OPTIONS}
                  onChange={(mode) => {
                    setThemeMode(mode);
                    void patchSettings({ theme: mode });
                  }}
                  ariaLabel="主题"
                />
              </div>
            </div>
            <div className="field">
              <div>
                <div className="field-label">减少动效</div>
                <div className="field-hint">关闭页面切换与呼吸动画</div>
              </div>
              <div className="field-trail">
                <Switch
                  checked={settings.reduce_motion}
                  onChange={(value) => void patchSettings({ reduce_motion: value })}
                  label="减少动效"
                />
              </div>
            </div>
            <div className="field">
              <div>
                <div className="field-label">菜单栏显示速率</div>
                <div className="field-hint">在菜单栏标题里展示实时上下行速率</div>
              </div>
              <div className="field-trail">
                <Switch
                  checked={settings.tray_title}
                  onChange={(value) => void patchSettings({ tray_title: value })}
                  label="菜单栏显示速率"
                />
              </div>
            </div>
            <div className="field">
              <div>
                <div className="field-label">开机自启</div>
                <div className="field-hint">登录时自动启动并保持菜单栏常驻</div>
              </div>
              <div className="field-trail">
                <Switch
                  checked={settings.launch_at_login}
                  onChange={(value) => void patchSettings({ launch_at_login: value })}
                  label="开机自启"
                />
              </div>
            </div>
          </Card>

          <Card title="连接" subtitle="本地端口与系统代理">
            <div className="field">
              <div>
                <div className="field-label">混合代理端口</div>
                <div className="field-hint">HTTP / SOCKS 共用端口</div>
              </div>
              <div className="field-trail mono">{snapshot ? snapshot.port : "—"}</div>
            </div>
            <div className="field">
              <div>
                <div className="field-label">Clash API 端口</div>
                <div className="field-hint">内核控制接口，仅本机监听</div>
              </div>
              <div className="field-trail mono">{snapshot ? snapshot.api_port : "—"}</div>
            </div>
            <div className="field">
              <div>
                <div className="field-label">TUN 接口</div>
                <div className="field-hint">全局透明代理使用的虚拟网卡</div>
              </div>
              <div className="field-trail mono">
                {!snapshot
                  ? "—"
                  : !snapshot.running
                    ? (snapshot.tun_enabled ? "已配置（内核未运行）" : "未启用")
                    : (snapshot.tun_iface ?? (snapshot.tun_enabled ? "未就绪" : "未启用"))}
              </div>
            </div>
            <div className="field">
              <div>
                <div className="field-label">DNS</div>
                <div className="field-hint">内核下发的 DNS 服务器</div>
              </div>
              {snapshot && snapshot.dns.length > 0 ? (
                <ul className="field-trail mono field-trail-long">
                  {snapshot.dns.map((server) => (
                    <li key={server} className="field-item">
                      {server}
                    </li>
                  ))}
                </ul>
              ) : (
                <div className="field-trail mono">—</div>
              )}
            </div>
            <div className="field">
              <div>
                <div className="field-label">系统代理</div>
                <div className="field-hint">网络服务级别的代理开关，当前仅展示</div>
              </div>
              {proxied.length > 0 ? (
                <ul className="field-trail mono field-trail-long">
                  {proxied.map(([name]) => (
                    <li key={name} className="field-item">
                      {name}
                    </li>
                  ))}
                </ul>
              ) : (
                <div className="field-trail mono">全部关闭</div>
              )}
            </div>
            <div className="field">
              <div>
                <div className="field-label">DNS 配置状态</div>
                <div className="field-hint">
                  {snapshot && snapshot.dns_misconfigured.length > 0
                    ? `被改写：${snapshot.dns_misconfigured.join(", ")}`
                    : "DNS 配置正常"}
                </div>
              </div>
              <div className="field-trail">
                <button
                  type="button"
                  className="btn btn-sm"
                  disabled={busy != null}
                  onClick={() => void runPriv("dnsOn")}
                >
                  重新下发 DNS
                </button>
              </div>
            </div>
          </Card>
        </div>

        <div className="stack">
          <Card title="内核" subtitle="版本与维护操作">
            <div className="field">
              <span className="field-label">内核版本</span>
              <div className="field-trail mono">{boot.core_version}</div>
            </div>
            <div className="field">
              <span className="field-label">应用版本</span>
              <div className="field-trail mono">{boot.version}</div>
            </div>
            <div className="field">
              <span className="field-label">运行时长</span>
              <div className="field-trail mono">{snapshot ? formatDuration(snapshot.uptime_sec) : "—"}</div>
            </div>
            <div className="field">
              <span className="field-label">安装目录</span>
              <div className="field-trail mono field-trail-long">
                <span className="field-item" title={boot.root}>
                  {boot.root}
                </span>
              </div>
            </div>
            {snapshot?.applied &&
            (snapshot.applied.baseline || snapshot.applied.cold.length > 0 || snapshot.applied.drift.length > 0) ? (
              <div className="applied-badges">
                {snapshot.applied.baseline ? <span className="chip chip-warn">需重启建基线</span> : null}
                {snapshot.applied.cold.length > 0 ? (
                  <span className="chip chip-warn" title={snapshot.applied.cold.map((item) => item.label).join("、")}>
                    {snapshot.applied.cold.length} 项待重启
                  </span>
                ) : null}
                {snapshot.applied.drift.length > 0 ? (
                  <span className="chip chip-accent" title={snapshot.applied.drift.join("、")}>
                    规则集有漂移
                  </span>
                ) : null}
              </div>
            ) : null}
            <div className="settings-actions">
              <button
                type="button"
                className="btn btn-sm"
                disabled={busy != null}
                onClick={() => void applyConfig()}
                title="能热的当场生效（改运行时规则集 / 切节点），必须重启的会列出来"
              >
                <Save aria-hidden="true" />
                应用配置
              </button>
              <button type="button" className="btn btn-sm" disabled={busy != null} onClick={() => void runPriv("restart")}>
                <RefreshCw aria-hidden="true" />
                重启内核
              </button>
              <button type="button" className="btn btn-sm" disabled={busy != null} onClick={() => void runPriv("repair")}>
                <Wrench aria-hidden="true" />
                修复安装
              </button>
              <button
                type="button"
                className="btn btn-sm"
                disabled={busy != null}
                onClick={() => void runPriv("doctorFix")}
              >
                <ShieldCheck aria-hidden="true" />
                体检并修复
              </button>
            </div>
          </Card>

          <Card title="特权助手" subtitle="免密执行 TUN / DNS 等需要 root 的操作">
            <div className="field">
              <div>
                <div className="field-label">安装状态</div>
                <div className="field-hint" title={helper?.error ?? undefined}>
                  {helper?.error ? helper.error.split("（")[0] : "helperd 通过本地 socket 通信，仅放行白名单命令"}
                </div>
              </div>
              <div className="field-trail">
                <span className="status-chips">
                  <span className="status-chip" data-tone={helper?.installed ? "ok" : "warn"}>
                    <ShieldCheck aria-hidden="true" />
                    {helper?.installed ? "已安装" : "未安装"}
                  </span>
                  <span className="status-chip" data-tone={helper?.running ? "ok" : "off"}>
                    <Activity aria-hidden="true" />
                    {helper?.running ? "运行中" : "未运行"}
                  </span>
                </span>
              </div>
            </div>
            <div className="field">
              <span className="field-label">助手版本</span>
              <div className="field-trail mono">{helper?.version ?? "—"}</div>
            </div>
            <div className="field">
              <span className="field-label">Socket</span>
              <div className="field-trail mono field-trail-long">
                <span className="field-item" title={helper?.socket ?? undefined}>
                  {helper?.socket ?? "—"}
                </span>
              </div>
            </div>
            <div className="settings-actions">
              <button
                type="button"
                className="btn btn-sm btn-primary"
                disabled={busy != null}
                onClick={() => void installHelper()}
              >
                <Download aria-hidden="true" />
                {helper?.installed ? "重新安装" : "安装助手"}
              </button>
              <button
                type="button"
                className="btn btn-sm btn-ghost"
                disabled={busy != null || !helper?.installed || Boolean(snapshot?.tun_ready)}
                title={
                  snapshot?.tun_ready
                    ? "TUN 正在接管全局流量：先关掉 TUN 再卸载助手，否则会失去停内核/还原 DNS 的能力"
                    : undefined
                }
                onClick={() => void uninstallHelper()}
              >
                <Trash2 aria-hidden="true" />
                卸载助手
              </button>
            </div>
          </Card>

          <Card
            title="AI 助手与 MCP"
            subtitle="不配置也可使用本地分流引擎；配置后开启 LLM 深度分析"
          >
            <div className="field">
              <span className="field-label">协议</span>
              <div className="field-trail">
                <Segmented
                  size="sm"
                  ariaLabel="AI 接口协议"
                  value={aiProvider as "openai" | "anthropic" | "ollama"}
                  options={[
                    { value: "openai", label: "OpenAI 兼容" },
                    { value: "anthropic", label: "Anthropic" },
                    { value: "ollama", label: "Ollama" },
                  ]}
                  onChange={(p) => setAiProvider(p)}
                />
              </div>
            </div>
            <div className="field">
              <span className="field-label">接口地址</span>
              <div className="field-trail" style={{ flex: 1, maxWidth: 260 }}>
                <input
                  className="input"
                  type="text"
                  style={{ width: "100%", height: 26, fontSize: 11.5 }}
                  placeholder="https://api.openai.com/v1"
                  value={aiEndpoint}
                  onChange={(e) => setAiEndpoint(e.target.value)}
                />
              </div>
            </div>
            <div className="field">
              <span className="field-label">模型</span>
              <div className="field-trail" style={{ flex: 1, maxWidth: 260 }}>
                <input
                  className="input"
                  type="text"
                  style={{ width: "100%", height: 26, fontSize: 11.5 }}
                  placeholder="gpt-4o-mini / qwen2.5:7b"
                  value={aiModel}
                  onChange={(e) => setAiModel(e.target.value)}
                />
              </div>
            </div>
            <div className="field">
              <div>
                <div className="field-label">API Key</div>
                <div className="field-hint">
                  {aiCfg?.has_api_key ? `已保存（${aiCfg.api_key_masked}），留空不修改` : "仅存本地 nodes.json (0600)"}
                </div>
              </div>
              <div className="field-trail" style={{ flex: 1, maxWidth: 220 }}>
                <input
                  className="input"
                  type="password"
                  style={{ width: "100%", height: 26, fontSize: 11.5 }}
                  placeholder={aiCfg?.has_api_key ? "输入新密钥以覆盖" : "sk-...（Ollama 可留空）"}
                  value={aiKeyDraft}
                  onChange={(e) => setAiKeyDraft(e.target.value)}
                />
              </div>
            </div>
            <div className="settings-actions">
              <button
                type="button"
                className="btn btn-sm btn-primary"
                disabled={savingAi}
                onClick={() => void saveAiConfig()}
              >
                <Sparkles aria-hidden="true" />
                {savingAi ? "保存中…" : "保存 AI 配置"}
              </button>
              <button type="button" className="btn btn-sm" onClick={() => void copyMcpSnippet()}>
                <Copy aria-hidden="true" />
                复制 MCP 配置
              </button>
            </div>
          </Card>

          <Card title="数据与更新" subtitle="日志目录与版本检查">
            <div className="field">
              <div>
                <div className="field-label">日志目录</div>
                <div className="field-hint">内核与应用日志所在位置</div>
              </div>
              <div className="field-trail">
                <button type="button" className="btn btn-sm" onClick={() => void backend.openLogFolder()}>
                  <FolderOpen aria-hidden="true" />
                  打开
                </button>
              </div>
            </div>
            <div className="field">
              <div>
                <div className="field-label">检查更新</div>
                <div className="field-hint">
                  {update == null
                    ? "尚未检查"
                    : update.up_to_date
                      ? `已是最新版本 ${update.current}`
                      : `可更新到 ${update.latest ?? "新版本"}`}
                </div>
              </div>
              <div className="field-trail">
                <button type="button" className="btn btn-sm" disabled={checking} onClick={() => void checkUpdate()}>
                  <ArrowUpCircle aria-hidden="true" />
                  {checking ? "检查中…" : "检查"}
                </button>
              </div>
            </div>
          </Card>

          <Card title="关于" subtitle="ProxyCtl">
            <div className="about-block">
              <svg className="about-mark" viewBox="0 0 16 16" aria-hidden="true" focusable="false">
                <path d="M8 1.4 13.7 4.7v6.6L8 14.6 2.3 11.3V4.7L8 1.4Z" stroke="currentColor" strokeWidth="1.2" />
                <circle cx="8" cy="8" r="1.6" fill="currentColor" />
              </svg>
              <div className="about-main">
                <div className="about-name">ProxyCtl</div>
                <div className="about-ver mono">
                  v{boot.version} · 内核 {boot.core_version}
                </div>
              </div>
            </div>
            <p className="about-desc">
              本地优先的代理客户端：内核、特权助手与界面都在你自己的机器上运行，不采集任何使用数据。
            </p>
            <div className="field">
              <span className="field-label">数据目录</span>
              <div className="field-trail mono field-trail-long">
                <span className="field-item" title={boot.root}>
                  {boot.root}
                </span>
              </div>
            </div>
            <div className="settings-actions">
              <button type="button" className="btn btn-sm btn-ghost" onClick={() => void quitApp()}>
                <LogOut aria-hidden="true" />
                退出 ProxyCtl
              </button>
            </div>
          </Card>
        </div>
      </div>

      <div className="settings-foot">
        <Info aria-hidden="true" />
        <span>所有设置保存在本地配置文件中，可直接编辑。</span>
      </div>
    </div>
  );
}
