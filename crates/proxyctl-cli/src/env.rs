//! 真实系统环境（`ApplyEnv` 实现）与启动后收尾 `post_start`（对齐 Python `_post_start`）。

use std::time::Duration;

use proxyctl_core::apply::{
    ApplyEnv, PostStartOptions, PostStartResult, RestartOptions, RestartResult,
};
use proxyctl_core::clash;
use proxyctl_core::config::{
    eff_api_port, eff_port, save_cfg, truthy_default, tun_configured, value_to_string,
};
use proxyctl_core::paths::Paths;
use proxyctl_core::routing;
use proxyctl_sys::platform::{have_root, SystemRunner};
use proxyctl_sys::proc::{self, StartCoreOptions, StopCoreOptions};
use proxyctl_sys::sysproxy;
use proxyctl_sys::tun_dns;
use serde_json::Value;

use crate::output;

pub struct SysEnv {
    pub paths: Paths,
}

impl SysEnv {
    pub fn new(paths: Paths) -> Self {
        Self { paths }
    }
}

impl ApplyEnv for SysEnv {
    fn running_pid(&self, paths: &Paths) -> Option<i64> {
        proc::running_pid(paths, &SystemRunner).map(|p| p as i64)
    }

    fn pid_start_epoch(&self, pid: i64) -> Option<f64> {
        proc::pid_start_epoch(pid as u32, &SystemRunner).map(|v| v as f64)
    }

    fn is_root(&self) -> bool {
        have_root()
    }

    fn start_core_try(
        &self,
        paths: &Paths,
        cfg: &Value,
        config_path: &std::path::Path,
        quiet: bool,
    ) -> (bool, String) {
        let opts = StartCoreOptions {
            config_path: Some(config_path.to_path_buf()),
            quiet,
            ..Default::default()
        };
        output::with_stdout_silenced(quiet || output::is_quiet(), || {
            proc::start_core_try_with(cfg, paths, &SystemRunner, &opts)
        })
    }

    fn stop_core(
        &self,
        paths: &Paths,
        quiet: bool,
        clear_active: bool,
        _strict: bool,
    ) -> Result<(), String> {
        let opts = StopCoreOptions {
            quiet,
            clear_active,
        };
        output::with_stdout_silenced(quiet || output::is_quiet(), || {
            proc::stop_core_with(paths, &SystemRunner, &opts)
        })
    }

    fn wait_port_free(&self, paths: &Paths, cfg: &Value, timeout_secs: f64) -> bool {
        let port = eff_port(paths, cfg);
        proc::wait_port_free(
            port,
            Duration::from_secs_f64(timeout_secs.max(0.0)),
            &SystemRunner,
        )
    }

    fn post_start(&self, paths: &Paths, cfg: &Value, opts: &PostStartOptions) -> PostStartResult {
        post_start(paths, cfg, opts)
    }

    fn sysproxy_off(&self, paths: &Paths, quiet: bool) {
        let _ = output::with_stdout_silenced(quiet || output::is_quiet(), || {
            sysproxy::sysproxy_off(paths, &SystemRunner, quiet)
        });
    }

    fn dns_override_off(&self, paths: &Paths, quiet: bool) {
        let _ = output::with_stdout_silenced(quiet || output::is_quiet(), || {
            tun_dns::dns_override_off(paths, &SystemRunner, quiet)
        });
    }

    fn utun_ready(&self) -> bool {
        tun_dns::utun_ready(&self.paths, &SystemRunner, None)
    }

    fn prepared_restart(
        &self,
        paths: &Paths,
        cfg: &Value,
        opts: &RestartOptions,
    ) -> RestartResult {
        output::with_stdout_silenced(opts.quiet || output::is_quiet(), || {
            proxyctl_core::apply::prepared_restart_with_env(paths, cfg, opts, self)
        })
    }
}

/// 启动成功后的收尾：TUN 健康检查 / 系统代理 / DNS / 连通性自测。
/// 返回 `PostStartResult`；当 `tun_strict` 且 TUN 未建立时直接 `die`（与 Python 一致）。
pub fn post_start(paths: &Paths, cfg: &Value, opts: &PostStartOptions) -> PostStartResult {
    let mut res = PostStartResult {
        tun_ok: false,
        sysproxy: "kept".to_string(),
        delay: None,
        error: None,
    };
    let announce = opts.announce && !output::is_quiet();
    let listen = cfg
        .get("client")
        .and_then(|c| c.get("listen"))
        .map(value_to_string)
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let port = opts.port.unwrap_or_else(|| eff_port(paths, cfg));
    let api_port = opts.api_port.unwrap_or_else(|| eff_api_port(paths, cfg));
    let cur = proxyctl_core::config::active_node(paths, cfg).cloned();

    if announce {
        let pid = proc::running_pid(paths, &SystemRunner)
            .map(|p| p.to_string())
            .unwrap_or_else(|| "?".to_string());
        output::ok(&format!(
            "内核已启动：pid {pid}  代理 {listen}:{port}  API {api_port}"
        ));
        if let Some(n) = cur.as_ref() {
            output::out(&format!(
                "  出口节点：{}{}{}  ({} {}:{})",
                output::c(output::C_OK),
                value_to_string(n.get("name").unwrap_or(&Value::Null)),
                output::c(output::C_R),
                value_to_string(n.get("type").unwrap_or(&Value::Null)),
                value_to_string(n.get("server").unwrap_or(&Value::Null)),
                value_to_string(n.get("port").unwrap_or(&Value::Null)),
            ));
        }
    }

    if tun_configured(cfg) {
        let ready = tun_dns::utun_ready(paths, &SystemRunner, None);
        if !ready {
            res.tun_ok = false;
            res.error = Some("tun".to_string());
            if opts.tun_strict {
                let _ = output::with_stdout_silenced(true, || {
                    tun_dns::dns_override_off(paths, &SystemRunner, true)
                });
                let _ = output::with_stdout_silenced(true, || {
                    proc::stop_core_with(
                        paths,
                        &SystemRunner,
                        &StopCoreOptions {
                            quiet: true,
                            clear_active: true,
                        },
                    )
                });
                let mut cfg2 = cfg.clone();
                set_tun_enabled(&mut cfg2, false);
                let _ = save_cfg(paths, &cfg2);
                output::die(&format!(
                    "TUN 接口未建立（{} 不可用，可能被其他 VPN 占用）\n  已回滚：DNS 已还原、系统代理未改、TUN 标记已清",
                    proxyctl_core::config::tun_iface()
                ));
            }
            return res;
        }
        res.tun_ok = true;
        if opts.sysproxy != "keep" {
            let _ = output::with_stdout_silenced(true, || {
                sysproxy::sysproxy_off(paths, &SystemRunner, true)
            });
        }
        let dns_res = output::with_stdout_silenced(!announce, || {
            tun_dns::dns_override_on(cfg, paths, &SystemRunner)
        });
        if let Err(e) = dns_res {
            if !announce {
                output::err_msg(&e);
                std::process::exit(1);
            }
            output::die(&e);
        }
        let bad = tun_dns::dns_misconfigured(cfg, &SystemRunner);
        if !bad.is_empty() {
            output::warn(&format!(
                "这些网卡的 DNS 没指到 TUN：{}（TUN 下可能仍有本地解析）",
                bad.join(", ")
            ));
        }
        if announce {
            output::out(&format!(
                "  TUN：{} {} 全局接管{}（系统代理已关，DNS 指向 {}）",
                output::c(output::C_OK),
                proxyctl_core::config::tun_iface(),
                output::c(output::C_R),
                tun_dns::tun_dns_addr(cfg)
            ));
        }
        res.sysproxy = "off".to_string();
    } else {
        let want = truthy_default(
            cfg.get("client").and_then(|c| c.get("system_proxy")),
            true,
        );
        let do_on = match opts.sysproxy.as_str() {
            "keep" => None,
            "on" | "true" => Some(true),
            "auto" => Some(want),
            _ => Some(false),
        };
        match do_on {
            None => {}
            Some(true) => {
                let r = output::with_stdout_silenced(!announce, || {
                    sysproxy::sysproxy_on(cfg, paths, &SystemRunner, Some(port))
                });
                if let Err(e) = r {
                    if !announce {
                        output::err_msg(&e);
                        std::process::exit(1);
                    }
                    output::die(&e);
                }
                res.sysproxy = "on".to_string();
            }
            Some(false) => {
                let _ = output::with_stdout_silenced(true, || {
                    sysproxy::sysproxy_off(paths, &SystemRunner, true)
                });
                res.sysproxy = "off".to_string();
            }
        }
    }

    if opts.do_test {
        if let Some(n) = cur.as_ref() {
            let name = value_to_string(n.get("name").unwrap_or(&Value::Null));
            let d = clash::delay_test(paths, &name, Some(api_port), 6);
            res.delay = d.map(|v| serde_json::json!(v));
            if announce {
                match d {
                    Some(ms) => output::ok(&format!("连通性自测：{ms} ms")),
                    None => output::warn("连通性自测：延迟测试失败，看 proxyctl log"),
                }
            }
        }
    }
    res
}

/// 设置/清除 `client.tun.enabled`，确保中间对象存在。
pub fn set_tun_enabled(cfg: &mut Value, on: bool) {
    let Some(obj) = cfg.as_object_mut() else {
        return;
    };
    let client = obj
        .entry("client".to_string())
        .or_insert_with(|| serde_json::json!({}));
    if !client.is_object() {
        *client = serde_json::json!({});
    }
    let tun = client
        .as_object_mut()
        .unwrap()
        .entry("tun".to_string())
        .or_insert_with(|| serde_json::json!({}));
    if !tun.is_object() {
        *tun = serde_json::json!({});
    }
    tun.as_object_mut()
        .unwrap()
        .insert("enabled".to_string(), serde_json::json!(on));
}

#[allow(dead_code)]
fn _unused(_: &dyn Fn(&str) -> String) {
    let _ = routing::norm_domain("x");
}
