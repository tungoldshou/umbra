//! 开机自启与系统服务管理（macOS launchd 为主，附 Linux systemd 兼容封装）。
//!
//! 对应 Python 版 `proxyctl` 的 `cmd_agent` / `cmd_autostart` 以及 `helperd.py` 的
//! LaunchDaemon 管理。所有外部命令都经由 [`CmdRunner`] 执行，测试可注入 mock，
//! 不会触碰真实的 `launchctl` / `systemctl`。

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use proxyctl_core::Paths;
use serde_json::Value;

use crate::platform::{current_uid, have_root, platform_os, CmdRunner};
use crate::proc::running_pid;
use crate::tun_dns::tun_configured;

/// 用户级开机自启 LaunchAgent 标签。
pub const AGENT_LABEL: &str = "com.zc.proxyctl.autostart";
/// 历史遗留标签（老版本装过，会与新任务抢端口）。
pub const LEGACY_AGENT_LABEL: &str = "com.local.proxyctl";
/// 特权助手 LaunchDaemon 标签。
pub const HELPER_LABEL: &str = "com.zc.proxyctl.helper";
/// Linux 特权助手 systemd unit 名。
pub const SYSTEMD_HELPER_UNIT: &str = "proxyctl-helper.service";
/// Linux 开机自启 systemd 用户 unit 名。
pub const SYSTEMD_AGENT_UNIT: &str = "proxyctl-autostart.service";

/// XML 转义（与 Python `_xml_escape` 对齐，额外转义单引号）。
pub fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// 极简 XML / plist 合法性自检（替代 Python `plistlib.loads` 的语法校验）。
///
/// 只做结构校验：标签必须配对、根元素是 `plist`、属性引号闭合、文本里的 `&`
/// 必须是合法实体。足够拦截"路径里带 & 没转义导致渲染出坏 plist"这类问题。
pub fn validate_plist_xml(text: &str) -> Result<(), String> {
    if !text.contains("<?xml") {
        return Err("缺少 XML 声明".to_string());
    }
    if !text.contains("<plist") || !text.contains("</plist>") {
        return Err("缺少 plist 根元素".to_string());
    }
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut stack: Vec<String> = Vec::new();
    let mut saw_plist = false;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            if text[i..].starts_with("<!--") {
                match text[i + 4..].find("-->") {
                    Some(end) => {
                        i += 4 + end + 3;
                        continue;
                    }
                    None => return Err("注释未闭合".to_string()),
                }
            }
            if text[i..].starts_with("<?") {
                match text[i + 2..].find("?>") {
                    Some(end) => {
                        i += 2 + end + 2;
                        continue;
                    }
                    None => return Err("处理指令未闭合".to_string()),
                }
            }
            if text[i..].starts_with("<!") {
                match text[i..].find('>') {
                    Some(end) => {
                        i += end + 1;
                        continue;
                    }
                    None => return Err("DOCTYPE 未闭合".to_string()),
                }
            }
            // 找标签结尾（属性值里的 > 不常见，这里足够）
            let close = match text[i..].find('>') {
                Some(end) => i + end,
                None => return Err("标签未闭合".to_string()),
            };
            let raw = &text[i + 1..close];
            let raw = raw.trim();
            if raw.is_empty() {
                return Err("空标签".to_string());
            }
            if let Some(rest) = raw.strip_prefix('/') {
                let name = rest.trim();
                match stack.pop() {
                    Some(open) if open == name => {}
                    Some(open) => return Err(format!("标签不匹配：<{open}> 被 </{name}> 关闭")),
                    None => return Err(format!("多余的结束标签：</{name}>")),
                }
            } else {
                let self_closing = raw.ends_with('/');
                let inner = if self_closing {
                    raw[..raw.len() - 1].trim()
                } else {
                    raw
                };
                let name: String = inner
                    .chars()
                    .take_while(|c| !c.is_whitespace())
                    .collect();
                if name.is_empty() {
                    return Err("标签名为空".to_string());
                }
                if name == "plist" {
                    saw_plist = true;
                }
                // 属性引号必须成对
                let attr_part = &inner[name.len()..];
                let quotes = attr_part.chars().filter(|c| *c == '"').count();
                if quotes % 2 != 0 {
                    return Err(format!("标签 <{name}> 属性引号不配对"));
                }
                if !self_closing {
                    stack.push(name);
                }
            }
            i = close + 1;
        } else {
            // 文本内容：校验 & 实体
            let next = text[i..].find('<').map(|p| i + p).unwrap_or(bytes.len());
            let seg = &text[i..next];
            let mut j = 0;
            let sb = seg.as_bytes();
            while j < sb.len() {
                if sb[j] == b'&' {
                    let semi = match seg[j..].find(';') {
                        Some(p) => j + p,
                        None => return Err("文本中的 & 没有转义".to_string()),
                    };
                    let ent = &seg[j + 1..semi];
                    let valid = matches!(ent, "amp" | "lt" | "gt" | "quot" | "apos")
                        || (ent.starts_with('#')
                            && (ent[1..].chars().all(|c| c.is_ascii_digit())
                                || (ent[1..].starts_with('x')
                                    && ent[2..].chars().all(|c| c.is_ascii_hexdigit()))))
                        || (ent.starts_with("#x")
                            && ent[2..].chars().all(|c| c.is_ascii_hexdigit()));
                    if !valid {
                        return Err(format!("非法 XML 实体：&{ent};"));
                    }
                    j = semi + 1;
                } else {
                    j += 1;
                }
            }
            i = next;
        }
    }
    if !stack.is_empty() {
        return Err(format!("标签未闭合：<{}>", stack.last().unwrap()));
    }
    if !saw_plist {
        return Err("缺少 plist 根元素".to_string());
    }
    Ok(())
}

fn home_or_env() -> PathBuf {
    if let Some(h) = std::env::var_os("HOME") {
        if !h.is_empty() {
            return PathBuf::from(h);
        }
    }
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp"))
}

// --------------------------------------------------------------------------- macOS 自启 LaunchAgent

/// LaunchAgents 目录下的自启 plist 路径。
pub fn agent_path(home: &Path) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{AGENT_LABEL}.plist"))
}

/// 历史遗留 plist 路径。
pub fn legacy_agent_path(home: &Path) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{LEGACY_AGENT_LABEL}.plist"))
}

/// 仓库/安装目录里的 autostart 模板路径。
pub fn agent_template_path(paths: &Paths) -> PathBuf {
    paths
        .root()
        .join("launchd")
        .join(format!("{AGENT_LABEL}.plist"))
}

/// 渲染 autostart 模板：替换 `__ROOT__`（XML 转义）。
pub fn render_agent_plist(template: &str, root: &Path) -> Result<String, String> {
    let root_str = root.to_string_lossy();
    let text = template.replace("__ROOT__", &xml_escape(&root_str));
    if text.contains("__ROOT__") {
        return Err("模板里还有没替换的占位符：__ROOT__".to_string());
    }
    validate_plist_xml(&text)?;
    Ok(text)
}

/// 安装用户级开机自启（真实 HOME / 当前 uid）。
pub fn agent_install(paths: &Paths, runner: &dyn CmdRunner) -> Result<PathBuf, String> {
    agent_install_in(paths, runner, &home_or_env(), current_uid())
}

/// 安装用户级开机自启（可注入 home / uid，供测试隔离）。
pub fn agent_install_in(
    paths: &Paths,
    runner: &dyn CmdRunner,
    home: &Path,
    uid: u32,
) -> Result<PathBuf, String> {
    let template_path = agent_template_path(paths);
    let tpl = fs::read_to_string(&template_path)
        .map_err(|_| format!("找不到模板：{}", template_path.display()))?;
    let rendered = render_agent_plist(&tpl, paths.root())?;
    let agent_path = agent_path(home);
    if let Some(parent) = agent_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录失败：{}（{e}）", parent.display()))?;
    }
    fs::write(&agent_path, rendered.as_bytes())
        .map_err(|e| format!("写自启 plist 失败：{}（{e}）", agent_path.display()))?;
    let _ = fs::set_permissions(&agent_path, fs::Permissions::from_mode(0o644));
    let domain = format!("gui/{uid}");
    let target = format!("{domain}/{AGENT_LABEL}");
    let _ = runner.sh(&["launchctl", "bootout", &target], Duration::from_secs(15));
    let res = runner.sh(
        &[
            "launchctl",
            "bootstrap",
            &domain,
            &agent_path.to_string_lossy(),
        ],
        Duration::from_secs(15),
    );
    if res.rc != 0 {
        return Err(format!(
            "bootstrap 失败（{}）：{}",
            res.rc,
            res.combined_trimmed()
        ));
    }
    Ok(agent_path)
}

/// 卸载结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentUninstallOutcome {
    pub removed_agent: bool,
    pub removed_legacy: bool,
}

/// 卸载用户级开机自启（真实 HOME / 当前 uid）。
pub fn agent_uninstall(
    runner: &dyn CmdRunner,
) -> Result<AgentUninstallOutcome, String> {
    agent_uninstall_in(runner, &home_or_env(), current_uid())
}

/// 卸载用户级开机自启（可注入 home / uid）。
pub fn agent_uninstall_in(
    runner: &dyn CmdRunner,
    home: &Path,
    uid: u32,
) -> Result<AgentUninstallOutcome, String> {
    let domain = format!("gui/{uid}");
    let _ = runner.sh(
        &["launchctl", "bootout", &format!("{domain}/{AGENT_LABEL}")],
        Duration::from_secs(15),
    );
    let mut out = AgentUninstallOutcome::default();
    let path = agent_path(home);
    if path.exists() {
        fs::remove_file(&path)
            .map_err(|e| format!("删除 {} 失败：{e}", path.display()))?;
        out.removed_agent = true;
    }
    let legacy = legacy_agent_path(home);
    if legacy.exists() {
        let _ = runner.sh(
            &["launchctl", "unload", &legacy.to_string_lossy()],
            Duration::from_secs(15),
        );
        fs::remove_file(&legacy)
            .map_err(|e| format!("删除 {} 失败：{e}", legacy.display()))?;
        out.removed_legacy = true;
    }
    Ok(out)
}

/// `launchctl list` 查询结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentStatusInfo {
    /// `launchctl list` 里包含 AGENT_LABEL 的第一行；未加载为 `None`。
    pub loaded_line: Option<String>,
    /// 是否存在历史遗留的 `com.local.proxyctl.plist`。
    pub legacy_present: bool,
}

/// 查询用户级开机自启状态（真实 HOME）。
pub fn agent_status(runner: &dyn CmdRunner) -> AgentStatusInfo {
    agent_status_in(runner, &home_or_env())
}

/// 查询用户级开机自启状态（可注入 home）。
pub fn agent_status_in(runner: &dyn CmdRunner, home: &Path) -> AgentStatusInfo {
    let res = runner.sh(&["launchctl", "list"], Duration::from_secs(15));
    let loaded_line = res
        .combined_trimmed()
        .lines()
        .find(|l| l.contains(AGENT_LABEL))
        .map(|l| l.to_string());
    let legacy_present = legacy_agent_path(home).exists();
    AgentStatusInfo {
        loaded_line,
        legacy_present,
    }
}

/// `proxyctl autostart` 的决策结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutostartDecision {
    /// 内核已在运行，跳过。
    SkipRunning,
    /// TUN 模式且非 root，跳过并提示。
    SkipTunNeedsRoot,
    /// TUN 模式且是 root，按 TUN 启动。
    RunTun,
    /// 普通模式，按系统代理启动。
    RunNormal,
}

/// 计算开机自启入口该做什么（对应 Python `cmd_autostart`）。
pub fn autostart_decision(
    cfg: &Value,
    paths: &Paths,
    runner: &dyn CmdRunner,
) -> AutostartDecision {
    if running_pid(paths, runner).is_some() {
        return AutostartDecision::SkipRunning;
    }
    if tun_configured(cfg) {
        if !have_root() {
            return AutostartDecision::SkipTunNeedsRoot;
        }
        return AutostartDecision::RunTun;
    }
    AutostartDecision::RunNormal
}

// --------------------------------------------------------------------------- 特权助手 plist 渲染

/// 渲染特权助手 LaunchDaemon plist（直接运行原生二进制 `<installed_bin> helper serve --root`）。
///
/// 对应 `helperd.py` 的 `render_plist`：占位符全部替换、值 XML 转义、渲染后做
/// 结构自检。模板内置，不依赖仓库文件（安装目录/发布包里也不必有模板）。
pub fn render_helper_plist(
    installed_bin: &Path,
    root: &Path,
) -> Result<String, String> {
    let bin = xml_escape(&installed_bin.to_string_lossy());
    let root_esc = xml_escape(&root.to_string_lossy());
    let text = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{HELPER_LABEL}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{bin}</string>
		<string>helper</string>
		<string>serve</string>
		<string>--root</string>
	</array>
	<key>WorkingDirectory</key>
	<string>{root_esc}</string>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<true/>
	<key>StandardOutPath</key>
	<string>/var/log/proxyctl-helper.log</string>
	<key>StandardErrorPath</key>
	<string>/var/log/proxyctl-helper.log</string>
	<key>ProcessType</key>
	<string>Background</string>
	<key>ThrottleInterval</key>
	<integer>5</integer>
</dict>
</plist>
"#
    );
    for ph in ["__ROOT__", "__PYTHON__", "__HELPERD__", "__BIN__"] {
        if text.contains(ph) {
            return Err(format!("模板里还有没替换的占位符：{ph}"));
        }
    }
    validate_plist_xml(&text)?;
    Ok(text)
}

// --------------------------------------------------------------------------- Linux systemd 兼容封装

/// 渲染 Linux 特权助手 systemd unit。
pub fn render_systemd_helper_unit(installed_bin: &Path, root: &Path) -> String {
    format!(
        "[Unit]\n\
Description=proxyctl privileged helper\n\
After=network.target\n\
\n\
[Service]\n\
Type=simple\n\
ExecStart={} helper serve --root\n\
Environment=PROXYCTL_HOME={}\n\
Restart=always\n\
RestartSec=2\n\
\n\
[Install]\n\
WantedBy=multi-user.target\n",
        installed_bin.display(),
        root.display()
    )
}

/// 渲染 Linux 开机自启 systemd 用户 unit。
pub fn render_systemd_agent_unit(cli_bin: &Path, root: &Path) -> String {
    format!(
        "[Unit]\n\
Description=proxyctl autostart\n\
After=network-online.target\n\
\n\
[Service]\n\
Type=oneshot\n\
ExecStart={} autostart\n\
Environment=PROXYCTL_HOME={}\n\
\n\
[Install]\n\
WantedBy=default.target\n",
        cli_bin.display(),
        root.display()
    )
}

fn write_file_0644(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("创建目录失败：{}（{e}）", parent.display()))?;
    }
    fs::write(path, content.as_bytes())
        .map_err(|e| format!("写入 {} 失败：{e}", path.display()))?;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o644));
    Ok(())
}

/// 写入 systemd unit 文件（0644，自动创建父目录）。
pub fn write_systemd_unit(path: &Path, content: &str) -> Result<(), String> {
    write_file_0644(path, content)
}

/// Linux：安装并（可选）启用特权助手 systemd unit。
pub fn systemd_helper_install(
    unit_dir: &Path,
    installed_bin: &Path,
    root: &Path,
    runner: &dyn CmdRunner,
    enable: bool,
) -> Result<PathBuf, String> {
    let unit_path = unit_dir.join(SYSTEMD_HELPER_UNIT);
    write_file_0644(&unit_path, &render_systemd_helper_unit(installed_bin, root))?;
    let _ = runner.sh(&["systemctl", "daemon-reload"], Duration::from_secs(15));
    if enable {
        let res = runner.sh(
            &["systemctl", "enable", "--now", SYSTEMD_HELPER_UNIT],
            Duration::from_secs(30),
        );
        if res.rc != 0 {
            return Err(format!(
                "systemctl enable 失败（{}）：{}",
                res.rc,
                res.combined_trimmed()
            ));
        }
    }
    Ok(unit_path)
}

/// Linux：停止、禁用并删除特权助手 systemd unit。
pub fn systemd_helper_uninstall(
    unit_dir: &Path,
    runner: &dyn CmdRunner,
) -> Result<bool, String> {
    let _ = runner.sh(
        &["systemctl", "disable", "--now", SYSTEMD_HELPER_UNIT],
        Duration::from_secs(30),
    );
    let unit_path = unit_dir.join(SYSTEMD_HELPER_UNIT);
    let mut removed = false;
    match fs::remove_file(&unit_path) {
        Ok(()) => removed = true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("删除 {} 失败：{e}", unit_path.display())),
    }
    let _ = runner.sh(&["systemctl", "daemon-reload"], Duration::from_secs(15));
    Ok(removed)
}

/// Linux：安装开机自启 systemd 用户 unit（`~/.config/systemd/user/`）。
pub fn systemd_agent_install_in(
    home: &Path,
    cli_bin: &Path,
    root: &Path,
    runner: &dyn CmdRunner,
    enable: bool,
) -> Result<PathBuf, String> {
    let unit_dir = home.join(".config").join("systemd").join("user");
    let unit_path = unit_dir.join(SYSTEMD_AGENT_UNIT);
    write_file_0644(&unit_path, &render_systemd_agent_unit(cli_bin, root))?;
    let _ = runner.sh(
        &["systemctl", "--user", "daemon-reload"],
        Duration::from_secs(15),
    );
    if enable {
        let res = runner.sh(
            &["systemctl", "--user", "enable", "--now", SYSTEMD_AGENT_UNIT],
            Duration::from_secs(30),
        );
        if res.rc != 0 {
            return Err(format!(
                "systemctl --user enable 失败（{}）：{}",
                res.rc,
                res.combined_trimmed()
            ));
        }
    }
    Ok(unit_path)
}

/// Linux：卸载开机自启 systemd 用户 unit。
pub fn systemd_agent_uninstall_in(
    home: &Path,
    runner: &dyn CmdRunner,
) -> Result<bool, String> {
    let unit_dir = home.join(".config").join("systemd").join("user");
    let _ = runner.sh(
        &["systemctl", "--user", "disable", "--now", SYSTEMD_AGENT_UNIT],
        Duration::from_secs(30),
    );
    let unit_path = unit_dir.join(SYSTEMD_AGENT_UNIT);
    let mut removed = false;
    match fs::remove_file(&unit_path) {
        Ok(()) => removed = true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("删除 {} 失败：{e}", unit_path.display())),
    }
    let _ = runner.sh(
        &["systemctl", "--user", "daemon-reload"],
        Duration::from_secs(15),
    );
    Ok(removed)
}

/// Linux：查询 systemd 用户 unit 是否处于 active。
pub fn systemd_agent_status_in(runner: &dyn CmdRunner) -> Option<String> {
    let res = runner.sh(
        &["systemctl", "--user", "is-active", SYSTEMD_AGENT_UNIT],
        Duration::from_secs(10),
    );
    let text = res.combined_trimmed();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// 当前平台是否支持 macOS launchd 用户自启。
pub fn agent_supported() -> bool {
    platform_os() == "darwin"
}
