//! proxyctl CLI 入口：恢复 SIGPIPE 默认行为、处理 BrokenPipe、解析路径、分发子命令。

mod cli;
mod delegate;
mod env;
mod lifecycle;
mod nodes;
mod output;
mod routing_cmds;

use clap::Parser;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;

use proxyctl_core::paths::Paths;

use cli::{Cli, Commands};
use env::SysEnv;

/// 解析数据根目录：`PROXYCTL_HOME`（helperd 子进程注入）> `PROXYCTL_ROOT`（测试隔离）> 自动探测。
fn resolve_paths() -> Paths {
    if let Ok(home) = std::env::var("PROXYCTL_HOME") {
        let t = home.trim();
        if !t.is_empty() {
            return Paths::new(PathBuf::from(t));
        }
    }
    Paths::detect()
}

fn run() -> i32 {
    let paths = resolve_paths();
    let _ = std::fs::create_dir_all(paths.runtime_dir());
    let cli = Cli::parse();
    dispatch(&paths, cli)
}

fn dispatch(paths: &Paths, cli: Cli) -> i32 {
    let _env = SysEnv::new(paths.clone());
    match cli.command {
        Commands::Setup => delegate::cmd_setup(paths),
        Commands::Import { db } => delegate::cmd_import(paths, db),
        Commands::List { json } => nodes::cmd_list(paths, json),
        Commands::Show { node } => nodes::cmd_show(paths, node.as_deref()),
        Commands::Up(args) => lifecycle::cmd_up(paths, &args),
        Commands::Down { keep_sysproxy } => lifecycle::cmd_down(paths, keep_sysproxy),
        Commands::Restart(args) => lifecycle::cmd_restart(paths, &args),
        Commands::Apply(args) => lifecycle::cmd_apply(paths, &args),
        Commands::Reload(args) => lifecycle::cmd_reload(paths, &args),
        Commands::Status { json } => lifecycle::cmd_status(paths, json),
        Commands::Repair => lifecycle::cmd_repair(paths),
        Commands::Switch(args) => nodes::cmd_switch(paths, &args),
        Commands::Mode(args) => nodes::cmd_mode(paths, &args),
        Commands::Test { nodes: n, json } => delegate::cmd_test(paths, n, json),
        Commands::Speed {
            node,
            mb,
            parallel,
            rounds,
            timeout,
        } => delegate::cmd_speed(paths, node, mb, parallel, rounds, timeout),
        Commands::Tune {
            node,
            quick,
            size,
            rounds,
            dry_run,
        } => delegate::cmd_tune(paths, node, quick, size, rounds, dry_run),
        Commands::Doctor {
            fix,
            check_update,
            json,
        } => delegate::cmd_doctor(paths, fix, check_update, json),
        Commands::Disable { node } => nodes::cmd_toggle(paths, &node, true),
        Commands::Enable { node } => nodes::cmd_toggle(paths, &node, false),
        Commands::Rm { node, yes } => nodes::cmd_rm(paths, &node, yes),
        Commands::Gen => nodes::cmd_gen(paths),
        Commands::Rules { action, json } => delegate::cmd_rules(paths, action, json),
        Commands::Sysproxy { state } => lifecycle::cmd_sysproxy(paths, &state),
        Commands::Dns { state } => lifecycle::cmd_dns(paths, &state),
        Commands::Stats(args) => {
            delegate::cmd_stats(paths, args.limit, args.sample, args.json, args.reset)
        }
        Commands::Allow(args) => routing_cmds::cmd_allow(paths, &args),
        Commands::Deny(args) => routing_cmds::cmd_deny(paths, &args),
        Commands::Route(args) => routing_cmds::cmd_route(paths, &args),
        Commands::Process(args) => routing_cmds::cmd_process(paths, &args),
        Commands::Explain(args) => routing_cmds::cmd_explain(paths, &args),
        Commands::CheckAi {
            nodes: n,
            auto_bind,
            cached,
            json,
        } => delegate::cmd_check_ai(paths, n, auto_bind, cached, json),
        Commands::Advise { llm, json } => delegate::cmd_advise(paths, llm, json),
        Commands::Ask {
            question,
            apply,
            no_llm,
            json,
        } => delegate::cmd_ask(paths, question, apply, no_llm, json),
        Commands::AiConfig {
            provider,
            endpoint,
            model,
            api_key,
            json,
        } => delegate::cmd_ai_config(paths, provider, endpoint, model, api_key, json),
        Commands::Mcp => delegate::cmd_mcp(paths),
        Commands::Log(args) => nodes::cmd_log(paths, &args),
        Commands::LogTrim(args) => nodes::cmd_log_trim(paths, &args),
        Commands::Wake(args) => delegate::cmd_wake(paths, &args),
        Commands::Agent { action } => lifecycle::cmd_agent(paths, &action),
        Commands::Helper(args) => lifecycle::cmd_helper(&args),
        Commands::Autostart => lifecycle::cmd_autostart(paths),
        Commands::Backup(args) => delegate::cmd_backup(paths, &args),
        Commands::Restore(args) => delegate::cmd_restore(paths, &args),
        Commands::Snapshot(args) => delegate::cmd_snapshot(paths, &args),
        Commands::Update(args) => delegate::cmd_update(paths, &args),
        Commands::Sub { cmd } => delegate::cmd_sub(paths, &cmd),
        Commands::Watchdog { dry_run, quiet } => delegate::cmd_watchdog(paths, dry_run, quiet),
        Commands::MonitorVps { speed, quiet, json } => {
            delegate::cmd_monitor_vps(paths, speed, quiet, json)
        }
    }
}

fn is_broken_pipe_panic(payload: &(dyn std::any::Any + Send)) -> bool {
    let msg = if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        return false;
    };
    msg.contains("Broken pipe")
        || msg.contains("failed printing to stdout")
        || msg.contains("failed printing to stderr")
}

fn main() {
    // SIGPIPE 恢复系统默认：`proxyctl status | head` 这类管道关闭时直接退出，不 panic。
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
    let default_hook = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let msg = if let Some(s) = payload.downcast_ref::<&str>() {
            *s
        } else if let Some(s) = payload.downcast_ref::<String>() {
            s.as_str()
        } else {
            ""
        };
        if msg.contains("Broken pipe") || msg.contains("failed printing to stdout") {
            // 管道已关闭：不打印 traceback，静默退出
            std::process::exit(0);
        }
        default_hook(info);
    }));
    let code = match panic::catch_unwind(AssertUnwindSafe(run)) {
        Ok(c) => c,
        Err(payload) => {
            if is_broken_pipe_panic(payload.as_ref()) {
                0
            } else {
                101
            }
        }
    };
    std::process::exit(code);
}
