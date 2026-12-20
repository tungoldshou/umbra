//! clap 子命令定义：对齐 Python 版 `build_parser()` 的全部参数名、短选项与默认值。

use clap::{Args, Parser, Subcommand, ValueEnum};
use proxyctl_core::VERSION;

#[derive(Parser, Debug)]
#[command(
    name = "proxyctl",
    version = VERSION,
    about = "自建轻量代理客户端（sing-box 前端）",
    disable_help_subcommand = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Args, Debug, Clone, Default)]
pub struct UpArgs {
    /// 启动时选用的节点
    #[arg(long)]
    pub node: Option<String>,
    /// 覆盖代理端口
    #[arg(long)]
    pub port: Option<i64>,
    /// 覆盖 clash api 端口
    #[arg(long)]
    pub api_port: Option<i64>,
    /// 不改系统代理
    #[arg(long)]
    pub no_sysproxy: bool,
    /// TUN 模式下也强开系统代理
    #[arg(long)]
    pub sysproxy: bool,
    /// 启用 TUN（需要 root）
    #[arg(long, conflicts_with = "no_tun")]
    pub tun: bool,
    /// 退出 TUN，回到系统代理模式（会先还原系统 DNS）
    #[arg(long)]
    pub no_tun: bool,
    /// 启动后不做延迟自测
    #[arg(long)]
    pub no_test: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct ApplyArgs {
    /// 需要重启时直接重启（预检 → 停旧 → 起新 → 健康检查 → 失败回滚）
    #[arg(short = 'r', long)]
    pub restart: bool,
    /// 只报告会做什么，不动任何文件
    #[arg(long)]
    pub dry_run: bool,
    /// 重启后不做延迟自测
    #[arg(long)]
    pub no_test: bool,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct ReloadArgs {
    #[arg(short = 'r', long)]
    pub restart: bool,
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long)]
    pub no_test: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct AllowArgs {
    /// 域名（一个或多个）
    #[arg(required = true)]
    pub domain: Vec<String>,
    /// 加入 AI 专用分流名单（走 ai 策略组）
    #[arg(long)]
    pub ai: bool,
    /// 只改名单，不重新生成配置
    #[arg(long)]
    pub no_gen: bool,
    /// 改完立即重启内核生效
    #[arg(long)]
    pub restart: bool,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct DenyArgs {
    /// 域名（一个或多个）
    #[arg(required = true)]
    pub domain: Vec<String>,
    /// 只改名单，不重新生成配置
    #[arg(long)]
    pub no_gen: bool,
    /// 改完立即重启内核生效
    #[arg(long)]
    pub restart: bool,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct RouteArgs {
    /// [list|rm|clear] [domain...]（缺省 action = list）
    #[arg(value_name = "ARGS", num_args = 0..)]
    pub raw: Vec<String>,
    /// rm/clear 作用的目标名单（默认 all）
    #[arg(long, value_parser = ["proxy", "direct", "ai", "all"], default_value = "all")]
    pub kind: String,
    #[arg(long)]
    pub no_gen: bool,
    #[arg(long)]
    pub restart: bool,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
}

impl RouteArgs {
    /// 解析位置参数（首 token 是 list/rm/clear 时当 action，否则报错，对齐 argparse choices）。
    pub fn parsed(&self) -> Result<(String, Vec<String>), String> {
        self.split(&["list", "rm", "clear"])
    }
    fn split(&self, choices: &[&str]) -> Result<(String, Vec<String>), String> {
        if self.raw.is_empty() {
            return Ok((choices[0].to_string(), Vec::new()));
        }
        let first = self.raw[0].as_str();
        if choices.contains(&first) {
            Ok((first.to_string(), self.raw[1..].to_vec()))
        } else {
            Err(format!(
                "invalid choice: '{}' (choose from {})",
                first,
                choices
                    .iter()
                    .map(|c| format!("'{c}'"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        }
    }
}

#[derive(Args, Debug, Clone, Default)]
pub struct ProcessArgs {
    /// [list|allow|deny|rm|clear] [name...]（缺省 action = list）
    #[arg(value_name = "ARGS", num_args = 0..)]
    pub raw: Vec<String>,
    #[arg(long, value_parser = ["proxy", "direct", "all"], default_value = "all")]
    pub kind: String,
    #[arg(long)]
    pub no_gen: bool,
    #[arg(long)]
    pub restart: bool,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
}

impl ProcessArgs {
    pub fn parsed(&self) -> Result<(String, Vec<String>), String> {
        if self.raw.is_empty() {
            return Ok(("list".to_string(), Vec::new()));
        }
        let choices = ["list", "allow", "deny", "rm", "clear"];
        let first = self.raw[0].as_str();
        if choices.contains(&first) {
            Ok((first.to_string(), self.raw[1..].to_vec()))
        } else {
            Err(format!(
                "invalid choice: '{}' (choose from {})",
                first,
                choices
                    .iter()
                    .map(|c| format!("'{c}'"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        }
    }
}

#[derive(Args, Debug, Clone, Default)]
pub struct ExplainArgs {
    /// 一个或多个域名/URL
    #[arg(required = true)]
    pub domain: Vec<String>,
    /// 不解析 IP（跳过 geoip-cn 判定）
    #[arg(long)]
    pub no_dns: bool,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct LogArgs {
    #[arg(short = 'f', long)]
    pub follow: bool,
    #[arg(short = 'n', long, default_value_t = 40)]
    pub lines: i64,
    /// 按类别聚合本次运行的报错
    #[arg(short = 'e', long)]
    pub errors: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct LogTrimArgs {
    /// 单文件上限 MB（默认取 nodes.json client.log_max_mb）
    #[arg(long)]
    pub max_mb: Option<f64>,
    /// 只算能压多少，不动文件
    #[arg(long)]
    pub dry_run: bool,
    #[arg(short = 'q', long)]
    pub quiet: bool,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct StatsArgs {
    /// 显示最近 N 条采样
    #[arg(short = 'n', long, default_value_t = 20)]
    pub limit: i64,
    /// 采一次样并写入历史（可重复 N 次）
    #[arg(long, num_args = 0..=1, default_missing_value = "1", default_value_t = 0)]
    pub sample: usize,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
    /// 清空采样历史
    #[arg(long)]
    pub reset: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct WakeArgs {
    /// 客户端测到的睡眠秒数，只记进 wake.json，不影响行为
    #[arg(long, default_value_t = 0.0)]
    pub gap: f64,
    /// 只压日志，不碰内核
    #[arg(long)]
    pub no_reload: bool,
    /// 只探测/重启，不压日志
    #[arg(long)]
    pub no_trim: bool,
    /// 延迟探测不通时才预检重启内核（新配置起不来会自动回滚）
    #[arg(long)]
    pub restart_if_unhealthy: bool,
    #[arg(short = 'q', long)]
    pub quiet: bool,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct HelperArgs {
    /// install=安装(需 root) / uninstall=卸载(需 root) / status=状态
    #[arg(value_parser = ["install", "uninstall", "status", "serve"])]
    pub action: Option<String>,
    /// status 输出 JSON
    #[arg(long)]
    pub json: bool,
    /// install：要授权的用户 uid（默认自动探测）
    #[arg(long)]
    pub uid: Option<i64>,
    /// install：用哪个 python 解释器跑 proxyctl（兼容旧调用方，接受并忽略）
    #[arg(long)]
    pub python: Option<String>,
    /// serve：要求以 root 运行（launchd 用）
    #[arg(long)]
    pub root: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct SnapshotArgs {
    /// [list|create|verify|restore] [snapshot]（缺省 action = list）
    #[arg(value_name = "ARGS", num_args = 0..)]
    pub raw: Vec<String>,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
}

impl SnapshotArgs {
    /// 返回 (action, snapshot)。
    pub fn parsed(&self) -> Result<(String, Option<String>), String> {
        let choices = ["list", "create", "verify", "restore"];
        if self.raw.is_empty() {
            return Ok(("list".to_string(), None));
        }
        let first = self.raw[0].as_str();
        if !choices.contains(&first) {
            return Err(format!(
                "invalid choice: '{}' (choose from {})",
                first,
                choices
                    .iter()
                    .map(|c| format!("'{c}'"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        Ok((first.to_string(), self.raw.get(1).cloned()))
    }
}

#[derive(Args, Debug, Clone, Default)]
pub struct RestoreArgs {
    /// 备份文件名（省略则列出全部）
    pub file: Option<String>,
    /// 列出所有备份
    #[arg(short = 'l', long)]
    pub list: bool,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct BackupArgs {
    /// 保留最近几份（默认 10）
    #[arg(long)]
    pub keep: Option<usize>,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct UpdateArgs {
    /// 只检查，不安装
    #[arg(long)]
    pub check: bool,
    /// 无人值守：有新版本就装，失败自动回滚（供定时任务用）
    #[arg(long)]
    pub auto: bool,
    /// 安装指定版本（默认最新）
    #[arg(long)]
    pub version: Option<String>,
    /// 发布源：本地目录或 http(s) 地址
    #[arg(long)]
    pub source: Option<String>,
    /// 同版本也重装
    #[arg(long)]
    pub force: bool,
    /// 装完不重启内核
    #[arg(long)]
    pub no_restart: bool,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct SwitchArgs {
    pub node: String,
    /// 目标策略组（默认 proxy）
    #[arg(long, value_parser = ["proxy", "ai"], default_value = "proxy")]
    pub group: String,
    #[arg(long)]
    pub no_test: bool,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct ModeArgs {
    #[arg(value_parser = ["rule", "global", "direct", "Rule", "Global", "Direct"])]
    pub mode: Option<String>,
    /// 输出 JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct SubAddArgs {
    /// 订阅 URL，或本地文件路径
    pub url: String,
    /// 订阅名（节点前缀，默认取域名）
    #[arg(long)]
    pub name: Option<String>,
    /// 自定义 User-Agent
    #[arg(long)]
    pub ua: Option<String>,
    /// 自动更新间隔小时（默认 24）
    #[arg(long, default_value_t = 24)]
    pub interval: i64,
    /// 首次拉取最多保留节点数
    #[arg(long, default_value_t = 12)]
    pub limit: usize,
    /// 只登记，不立即拉取
    #[arg(long)]
    pub no_update: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct SubRmArgs {
    pub name: String,
    #[arg(long)]
    pub yes: bool,
}

#[derive(Args, Debug, Clone, Default)]
pub struct SubUpdateArgs {
    /// 订阅名；用 --all 更新全部
    pub name: Option<String>,
    #[arg(long)]
    pub all: bool,
    /// 每个订阅最多保留节点数
    #[arg(long, default_value_t = 12)]
    pub limit: usize,
    /// 只写配置，不重启内核
    #[arg(long)]
    pub no_restart: bool,
    #[arg(long)]
    pub quiet: bool,
}

#[derive(Subcommand, Debug)]
pub enum SubCommands {
    /// 添加订阅（默认立即拉取一次）
    Add(SubAddArgs),
    /// 列出订阅
    List,
    /// 查看某订阅的节点
    Show {
        name: String,
    },
    /// 删除订阅及其节点
    Rm(SubRmArgs),
    /// 拉取并实测更新（按延迟排序写入）
    Update(SubUpdateArgs),
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestModeArg {
    Rule,
    Global,
    Direct,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// 初始化：复制内核/规则集
    Setup,
    /// 从 v2rayN 导入节点
    Import {
        /// guiNDB.db 路径
        #[arg(long)]
        db: Option<String>,
    },
    /// 列出节点
    List {
        #[arg(long)]
        json: bool,
    },
    /// 查看节点详情（脱敏）
    Show { node: Option<String> },
    /// 启动内核
    Up(UpArgs),
    /// 停止内核
    Down {
        #[arg(long)]
        keep_sysproxy: bool,
    },
    /// 重启内核
    Restart(UpArgs),
    /// 应用配置：能热则热，必须重启的列出来（预检 + 自动回滚）
    Apply(ApplyArgs),
    /// apply 的别名（老名字，行为同 apply）
    Reload(ReloadArgs),
    /// 运行状态
    Status {
        #[arg(long)]
        json: bool,
    },
    /// TUN 没跑却把 DNS 指过去时自救（开机自动跑）
    Repair,
    /// 热切换节点（支持 --group proxy|ai 及 auto）
    Switch(SwitchArgs),
    /// 查看或热切换分流模式（rule / global / direct）
    Mode(ModeArgs),
    /// 延迟测试
    Test {
        nodes: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// 下载测速
    Speed {
        #[arg(long)]
        node: Option<String>,
        /// 每流字节数(MB)
        #[arg(long, default_value_t = 8)]
        mb: usize,
        #[arg(long, default_value_t = 1)]
        parallel: usize,
        #[arg(long, default_value_t = 2)]
        rounds: usize,
        #[arg(long, default_value_t = 30)]
        timeout: u64,
    },
    /// 自动调参 hy2 带宽声明
    Tune {
        node: Option<String>,
        /// 只测 8 个档位
        #[arg(long)]
        quick: bool,
        /// 每次下载 MB
        #[arg(long, default_value_t = 6)]
        size: usize,
        #[arg(long, default_value_t = 2)]
        rounds: usize,
        #[arg(long)]
        dry_run: bool,
    },
    /// 体检
    Doctor {
        /// 自动修复可修项（权限/系统代理/DNS/规则集）
        #[arg(long)]
        fix: bool,
        /// 顺带检查有没有新版本（会联网）
        #[arg(long)]
        check_update: bool,
        #[arg(long)]
        json: bool,
    },
    /// 停用节点（不进 selector）
    Disable { node: String },
    /// 启用节点
    Enable { node: String },
    /// 删除节点
    Rm {
        node: String,
        #[arg(long)]
        yes: bool,
    },
    /// 生成 sing-box 配置
    Gen,
    /// 规则集管理
    Rules {
        #[arg(value_parser = ["update"])]
        action: String,
        #[arg(long)]
        json: bool,
    },
    /// 系统代理开关
    Sysproxy {
        #[arg(value_parser = ["on", "off", "state"], default_value = "state")]
        state: String,
    },
    /// 系统 DNS 指向 TUN / 还原（TUN 模式下排障用）
    Dns {
        #[arg(value_parser = ["on", "off", "state"], default_value = "state")]
        state: String,
    },
    /// 流量与延迟历史
    Stats(StatsArgs),
    /// 让域名走代理（加 --ai 写入 ai_domains）
    Allow(AllowArgs),
    /// 让域名直连（写入 direct_domains）
    Deny(DenyArgs),
    /// 查看/清理显式分流名单
    Route(RouteArgs),
    /// 按进程名分流（allow / deny / rm / clear / list，热生效）
    Process(ProcessArgs),
    /// 解释域名/URL 会走哪条 DNS 与路由规则、哪个出口
    Explain(ExplainArgs),
    /// 检测节点对 OpenAI / Claude / Gemini / Cursor / Copilot 的可用性与出口地区
    CheckAi {
        nodes: Vec<String>,
        /// 自动把解锁最好的节点绑定到 AI 分组
        #[arg(long)]
        auto_bind: bool,
        /// 只读最近一次缓存结果（不重新发请求）
        #[arg(long)]
        cached: bool,
        #[arg(long)]
        json: bool,
    },
    /// AI 分流顾问：分析实时连接与报错，给出规则优化建议
    Advise {
        /// 启用已配置的 LLM 做语义增强（默认先跑本地启发式）
        #[arg(long)]
        llm: bool,
        #[arg(long)]
        json: bool,
    },
    /// 自然语言分流排障与规则助手
    Ask {
        /// 自然语言问题或指令
        #[arg(required = true)]
        question: Vec<String>,
        /// 自动执行建议中的安全动作
        #[arg(long)]
        apply: bool,
        /// 只用本地确定性引擎，不调外部 LLM
        #[arg(long)]
        no_llm: bool,
        #[arg(long)]
        json: bool,
    },
    /// 查看或配置 AI 助手接口
    AiConfig {
        /// 接口协议
        #[arg(long, value_parser = ["openai", "anthropic", "ollama"])]
        provider: Option<String>,
        /// 自定义 Base URL（例如 http://127.0.0.1:11434/v1）
        #[arg(long)]
        endpoint: Option<String>,
        /// 模型名（例如 gpt-4o-mini / claude-sonnet-4-6 / qwen2.5）
        #[arg(long)]
        model: Option<String>,
        /// API Key（传空串可清除）
        #[arg(long)]
        api_key: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// 启动标准 MCP stdio 服务器
    Mcp,
    /// 查看日志
    Log(LogArgs),
    /// 把日志压回体积上限（运行中也能安全截断）
    LogTrim(LogTrimArgs),
    /// 睡眠唤醒后自愈（压日志；可选探测不通才重启）
    Wake(WakeArgs),
    /// 开机自启（launchd）
    Agent {
        #[arg(value_parser = ["install", "uninstall", "status"])]
        action: String,
    },
    /// 特权助手（装一次，TUN/DNS 免密）
    Helper(HelperArgs),
    /// （launchd 内部）开机自动拉起内核
    Autostart,
    /// 归档本机数据到 backups/
    Backup(BackupArgs),
    /// 列出/还原备份
    Restore(RestoreArgs),
    /// 程序版本快照（升级/回滚用）
    Snapshot(SnapshotArgs),
    /// 检查/安装新版本（失败自动回滚）
    Update(UpdateArgs),
    /// 订阅管理（拉取→去重→实测→排序）
    Sub {
        #[command(subcommand)]
        cmd: SubCommands,
    },
    /// 看门狗：周期巡检内核/系统代理/DNS 并在异常时自愈
    Watchdog {
        #[arg(long)]
        dry_run: bool,
        #[arg(short = 'q', long)]
        quiet: bool,
    },
    /// 监控 VPS 状态（延迟/负载/流量）
    MonitorVps {
        #[arg(long)]
        speed: bool,
        #[arg(short = 'q', long)]
        quiet: bool,
        #[arg(long)]
        json: bool,
    },
}
