//! 直接委托给底层库 crate 的命令：setup/import/test/speed/tune/doctor/rules/stats/
//! check-ai/advise/ask/ai-config/mcp/wake/backup/restore/snapshot/update/sub/watchdog/monitor-vps。

use proxyctl_ai::advise::{self, AdviseArgs};
use proxyctl_ai::ask::{self, AskArgs};
use proxyctl_ai::config::{self as ai_cfg, AiConfigArgs};
use proxyctl_ai::mcp;
use proxyctl_ai::probe::{self, CheckAiArgs};
use proxyctl_core::paths::Paths;
use proxyctl_ops::backup::{self, BackupArgs, RestoreArgs, SnapshotArgs};
use proxyctl_ops::bench::{self, SpeedArgs, TestArgs, TuneArgs};
use proxyctl_ops::doctor::{self, DoctorArgs, ImportArgs, WakeArgs};
use proxyctl_ops::monitor_vps::{self, MonitorArgs};
use proxyctl_ops::rules::{self, RulesArgs};
use proxyctl_ops::stats::{self, StatsArgs};
use proxyctl_ops::update::{self, UpdateArgs};
use proxyctl_ops::watchdog::{self, WatchdogArgs};
use proxyctl_sub::sub::{self, SubAddArgs, SubRmArgs, SubUpdateArgs};

use crate::cli::{
    BackupArgs as CliBackupArgs, RestoreArgs as CliRestoreArgs, SnapshotArgs as CliSnapshotArgs,
    SubCommands, UpdateArgs as CliUpdateArgs, WakeArgs as CliWakeArgs,
};

pub fn cmd_setup(paths: &Paths) -> i32 {
    doctor::cmd_setup(paths)
}

pub fn cmd_import(paths: &Paths, db: Option<String>) -> i32 {
    doctor::cmd_import(paths, &ImportArgs { db })
}

pub fn cmd_test(paths: &Paths, nodes: Vec<String>, json: bool) -> i32 {
    bench::cmd_test(paths, &TestArgs { nodes, json })
}

pub fn cmd_speed(
    paths: &Paths,
    node: Option<String>,
    mb: usize,
    parallel: usize,
    rounds: usize,
    timeout: u64,
) -> i32 {
    bench::cmd_speed(
        paths,
        &SpeedArgs {
            node,
            mb,
            parallel,
            rounds,
            timeout,
        },
    )
}

pub fn cmd_tune(
    paths: &Paths,
    node: Option<String>,
    quick: bool,
    size: usize,
    rounds: usize,
    dry_run: bool,
) -> i32 {
    bench::cmd_tune(
        paths,
        &TuneArgs {
            node,
            quick,
            size,
            rounds,
            dry_run,
        },
    )
}

pub fn cmd_doctor(paths: &Paths, fix: bool, check_update: bool, json: bool) -> i32 {
    doctor::cmd_doctor(
        paths,
        &DoctorArgs {
            fix,
            check_update,
            json,
        },
    )
}

pub fn cmd_rules(paths: &Paths, action: String, json: bool) -> i32 {
    rules::cmd_rules(paths, &RulesArgs { action, json })
}

pub fn cmd_stats(
    paths: &Paths,
    limit: i64,
    sample: usize,
    json: bool,
    reset: bool,
) -> i32 {
    let limit = if limit < 0 { 0 } else { limit as usize };
    stats::cmd_stats(
        paths,
        &StatsArgs {
            limit,
            sample,
            json,
            reset,
        },
    )
}

pub fn cmd_check_ai(
    paths: &Paths,
    nodes: Vec<String>,
    auto_bind: bool,
    cached: bool,
    json: bool,
) -> i32 {
    probe::cmd_check_ai(
        paths,
        &CheckAiArgs {
            nodes,
            auto_bind,
            cached,
            json,
        },
    )
}

pub fn cmd_advise(paths: &Paths, llm: bool, json: bool) -> i32 {
    advise::cmd_advise(paths, &AdviseArgs { llm, json })
}

pub fn cmd_ask(
    paths: &Paths,
    question: Vec<String>,
    apply: bool,
    no_llm: bool,
    json: bool,
) -> i32 {
    ask::cmd_ask(
        paths,
        &AskArgs {
            question,
            apply,
            no_llm,
            json,
        },
    )
}

pub fn cmd_ai_config(
    paths: &Paths,
    provider: Option<String>,
    endpoint: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    json: bool,
) -> i32 {
    ai_cfg::cmd_ai_config(
        paths,
        &AiConfigArgs {
            provider,
            endpoint,
            model,
            api_key,
            json,
        },
    )
}

pub fn cmd_mcp(paths: &Paths) -> i32 {
    mcp::serve(paths);
    0
}

pub fn cmd_wake(paths: &Paths, args: &CliWakeArgs) -> i32 {
    doctor::cmd_wake(
        paths,
        &WakeArgs {
            gap: args.gap,
            no_reload: args.no_reload,
            no_trim: args.no_trim,
            restart_if_unhealthy: args.restart_if_unhealthy,
            quiet: args.quiet,
            json: args.json,
        },
    )
}

pub fn cmd_backup(paths: &Paths, args: &CliBackupArgs) -> i32 {
    if !args.json {
        return backup::cmd_backup(
            paths,
            &BackupArgs {
                keep: args.keep,
                json: false,
                quiet: false,
            },
        );
    }
    // --json 时 stdout 只能有 JSON：以 quiet 模式归档，再自行打印 payload。
    let keep = args.keep.filter(|k| *k > 0).unwrap_or(backup::BACKUP_KEEP);
    match backup::create_backup_inner(paths, keep, true) {
        Ok((dest, files, size, pruned)) => {
            let payload = serde_json::json!({
                "ok": true,
                "path": dest.to_string_lossy(),
                "files": files,
                "size": size,
                "pruned": pruned,
            });
            crate::output::out(&serde_json::to_string(&payload).unwrap_or_default());
            0
        }
        Err(e) => crate::output::die(&e),
    }
}

pub fn cmd_restore(paths: &Paths, args: &CliRestoreArgs) -> i32 {
    backup::cmd_restore(
        paths,
        &RestoreArgs {
            file: args.file.clone(),
            list: args.list,
            json: args.json,
        },
    )
}

pub fn cmd_snapshot(paths: &Paths, args: &CliSnapshotArgs) -> i32 {
    let (action, snapshot) = match args.parsed() {
        Ok(v) => v,
        Err(e) => crate::output::die_code(&e, 2),
    };
    backup::cmd_snapshot(
        paths,
        &SnapshotArgs {
            action: Some(action),
            snapshot,
            json: args.json,
        },
    )
}

pub fn cmd_update(paths: &Paths, args: &CliUpdateArgs) -> i32 {
    update::cmd_update(
        paths,
        &UpdateArgs {
            check: args.check,
            auto_mode: args.auto,
            version: args.version.clone(),
            source: args.source.clone(),
            force: args.force,
            no_restart: args.no_restart,
            json: args.json,
        },
    )
}

pub fn cmd_sub(paths: &Paths, cmd: &SubCommands) -> i32 {
    match cmd {
        SubCommands::Add(a) => sub::cmd_sub_add(
            paths,
            &SubAddArgs {
                url: a.url.clone(),
                name: a.name.clone(),
                ua: a.ua.clone(),
                interval: a.interval,
                limit: a.limit,
                no_update: a.no_update,
            },
        ),
        SubCommands::List => sub::cmd_sub_list(paths),
        SubCommands::Show { name } => sub::cmd_sub_show(paths, name),
        SubCommands::Rm(a) => sub::cmd_sub_rm(
            paths,
            &SubRmArgs {
                name: a.name.clone(),
                yes: a.yes,
            },
        ),
        SubCommands::Update(a) => sub::cmd_sub_update(
            paths,
            &SubUpdateArgs {
                name: a.name.clone(),
                all: a.all,
                limit: a.limit,
                no_restart: a.no_restart,
                quiet: a.quiet,
            },
        ),
    }
}

pub fn cmd_watchdog(paths: &Paths, dry_run: bool, quiet: bool) -> i32 {
    watchdog::cmd_watchdog(paths, &WatchdogArgs { dry_run, quiet })
}

pub fn cmd_monitor_vps(paths: &Paths, speed: bool, quiet: bool, json: bool) -> i32 {
    monitor_vps::cmd_monitor_vps(
        paths,
        &MonitorArgs {
            speed,
            quiet,
            json,
        },
    )
}
