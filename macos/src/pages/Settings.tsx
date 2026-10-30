// 设置：通用 / 连接 / 内核 / 助手 / 数据 / 关于。
import { useState } from "react";
import {
  Activity,
  ArrowUpCircle,
  Download,
  FolderOpen,
  Info,
  LogOut,
  RefreshCw,
  ShieldCheck,
  Trash2,
  Wrench,
} from "lucide-react";
import { backend } from "@/lib/backend";
import { toastError, toastInfo, toastOk } from "@/lib/errors";
import { formatDuration } from "@/lib/format";
import { quitApp } from "@/lib/window";
import type { ThemeMode, UpdateInfo } from "@/lib/types";
import { useDataStore } from "@/stores/data";
import { useUiStore } from "@/stores/ui";
import { Card, ErrorState, Kv, PageHeader, Segmented, Skeleton, Switch } from "@/components/primitives";

const THEME_OPTIONS: Array<{ value: ThemeMode; label: string }> = [
  { value: "dark", label: "深色" },
  { value: "light", label: "浅色" },
  { value: "system", label: "跟随系统" },
];

export function SettingsPage() {
  const boot = useDataStore((state) => state.boot);
  const bootStatus = useDataStore((state) => state.bootStatus);
  const snapshot = useDataStore((state) => state.snapshot);
  const busy = useDataStore((state) => state.busy);
  const saveSettings = useDataStore((state) => state.saveSettings);
  const runPriv = useDataStore((state) => state.runPriv);
  const installHelper = useDataStore((state) => state.installHelper);
  const uninstallHelper = useDataStore((state) => state.uninstallHelper);
  const loadBootstrap = useDataStore((state) => state.loadBootstrap);

  const themeMode = useUiStore((state) => state.themeMode);
  const setThemeMode = useUiStore((state) => state.setThemeMode);

  const [update, setUpdate] = useState<UpdateInfo | null>(null);
  const [checking, setChecking] = useState(false);

  const settings = boot?.settings ?? null;
  const helper = boot?.helper ?? null;

  async function patchSettings(patch: Parameters<typeof saveSettings>[0]) {
    const next = await saveSettings(patch);
    if (!next) toastError(null, "设置保存失败");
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
        <PageHeader eyebrow="SETTINGS" title="设置" />
        <ErrorState message="配置读取失败，请确认 ProxyCtl 安装完整。" onRetry={() => void loadBootstrap()} />
      </div>
    );
  }

  if (!boot || !settings) {
    return (
      <div className="page-body">
        <PageHeader eyebrow="SETTINGS" title="设置" />
        <Card title="通用">
          <Skeleton rows={6} />
        </Card>
      </div>
    );
  }

  return (
    <div className="page-body">
      <PageHeader
        eyebrow="SETTINGS"
        title="设置"
        desc="外观、连接、内核与特权助手的偏好。改动即时保存，无需重启应用。"
        actions={
          <button type="button" className="btn" onClick={() => void loadBootstrap()}>
            <RefreshCw aria-hidden="true" />
            重新读取
          </button>
        }
      />

      <div className="settings-grid">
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
              <div className="field-hint">关闭页面切换与呼吸动画，适合低性能或视觉敏感场景</div>
            </div>
            <div className="field-trail">
              <Switch
                checked={settings.reduce_motion}
                onChange={(value) => void patchSettings({ reduce_motion: value })}
                label="减少动效"
                tone="ok"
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
                tone="ok"
              />
            </div>
          </div>
          <div className="field">
            <div>
              <div className="field-label">开机自启</div>
              <div className="field-hint">登录时自动启动 ProxyCtl 并保持菜单栏常驻</div>
            </div>
            <div className="field-trail">
              <Switch
                checked={settings.launch_at_login}
                onChange={(value) => void patchSettings({ launch_at_login: value })}
                label="开机自启"
                tone="ok"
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
            <div className="field-trail mono">{snapshot?.tun_iface ?? "未启用"}</div>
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
            {snapshot && Object.keys(snapshot.sysproxy).length > 0 ? (
              <ul className="field-trail mono field-trail-long">
                {Object.entries(snapshot.sysproxy).map(([name, state]) => (
                  <li key={name} className="field-item">
                    {name} {state.enabled ? "开" : "关"}
                  </li>
                ))}
              </ul>
            ) : (
              <div className="field-trail mono">—</div>
            )}
          </div>
          <div className="field">
            <div>
              <div className="field-label">DNS 配置状态</div>
              <div className="field-hint">
                {snapshot && snapshot.dns_misconfigured.length > 0
                  ? `以下网络服务的 DNS 被改写：${snapshot.dns_misconfigured.join(", ")}`
                  : "DNS 配置正常"}
              </div>
            </div>
            <div className="field-trail">
              <button type="button" className="btn btn-sm" disabled={busy != null} onClick={() => void runPriv("dnsOn")}>
                重新下发 DNS
              </button>
            </div>
          </div>
        </Card>

        <Card title="内核" subtitle="内核版本与维护操作">
          <Kv k="内核版本" v={boot.core_version} />
          <Kv k="应用版本" v={boot.version} />
          <Kv k="安装目录" v={boot.root} title={boot.root} />
          <Kv k="Python 运行时" v={boot.python} title={boot.python} />
          <Kv k="运行时长" v={snapshot ? formatDuration(snapshot.uptime_sec) : "—"} />
          <div className="settings-actions">
            <button type="button" className="btn btn-sm" disabled={busy != null} onClick={() => void runPriv("restart")}>
              <RefreshCw aria-hidden="true" />
              重启内核
            </button>
            <button type="button" className="btn btn-sm" disabled={busy != null} onClick={() => void runPriv("repair")}>
              <Wrench aria-hidden="true" />
              修复安装
            </button>
            <button type="button" className="btn btn-sm" disabled={busy != null} onClick={() => void runPriv("doctorFix")}>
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
          <Kv k="助手版本" v={helper?.version ?? "—"} />
          <Kv k="Socket" v={helper?.socket ?? "—"} />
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
              disabled={busy != null || !helper?.installed}
              onClick={() => void uninstallHelper()}
            >
              <Trash2 aria-hidden="true" />
              卸载助手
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
            <span className="brand-mark" aria-hidden="true" />
            <div>
              <div className="about-name">ProxyCtl</div>
              <div className="about-ver mono">
                {boot.version} · 内核 {boot.core_version}
              </div>
            </div>
          </div>
          <p className="about-desc">
            本地优先的代理客户端：内核、特权助手与界面都在你自己的机器上运行，不采集任何使用数据。
          </p>
          <Kv k="数据目录" v={boot.root} />
          <div className="settings-actions">
            <button type="button" className="btn btn-sm btn-ghost" onClick={() => void quitApp()}>
              <LogOut aria-hidden="true" />
              退出 ProxyCtl
            </button>
          </div>
          <div className="settings-foot">
            <Info aria-hidden="true" />
            <span>所有设置保存在本地配置文件中，可直接编辑。</span>
          </div>
        </Card>
      </div>
    </div>
  );
}
