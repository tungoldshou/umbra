# proxyctl

macOS 上的自建轻量代理客户端：sing-box 内核的前端，Python 单文件、零第三方依赖。
负责内核/端口/系统代理/TUN/DNS 全生命周期，节点热切换、订阅拉取、延迟测速、带宽自动调参，
以及一组 launchd 守护任务（看门狗、VPS 流量监控、免费节点刷新、开机 DNS 自救）。

- 版本：0.1.0（`./proxyctl -V`）
- 本机路径：`~/Projects/proxyctl`（2026-10-22 从 `~/Projects/test/proxyctl` 迁移）
- 设计文档：[TUN.md](TUN.md)

## 快速开始

```bash
cd ~/Projects/proxyctl

./proxyctl status            # 当前状态（内核、出口节点、TUN、系统代理）
./proxyctl list              # 节点列表
./proxyctl doctor            # 体检：DNS 加密、端口、规则集、日志报错
./proxyctl log -f            # 跟踪内核日志

sudo ./proxyctl up --tun     # TUN 全局接管（需要 root；会自动关系统代理、DNS 指向 TUN）
sudo ./proxyctl down         # 停止（会自动还原 DNS 与系统代理）
```

> 本机当前是 TUN 接管模式（utun9，DNS 172.19.0.2）。TUN 模式下**不要**再开系统代理，
> 否则流量会绕开 TUN 的 DNS 劫持；`proxyctl sysproxy on` 会直接拒绝。

## 常用命令

| 命令 | 作用 |
| --- | --- |
| `proxyctl setup` | 初始化：复制内核、规则集，生成并校验配置 |
| `proxyctl import` | 从 v2rayN 的 guiNDB.db 导入节点（只读） |
| `proxyctl list / show <node>` | 节点列表 / 详情（脱敏） |
| `proxyctl up [--node us] [--tun]` | 启动；默认开系统代理，`--tun` 为全局接管 |
| `proxyctl down / restart` | 停止 / 重启 |
| `proxyctl switch <node>` | 热切换节点（不重启内核） |
| `proxyctl test [node...]` | 延迟测试（走 clash API） |
| `proxyctl speed [--parallel 4]` | 单连接 / 多并发下载测速 |
| `proxyctl tune [node]` | 实测 hysteria2 的 up/down_mbps 最优值并写回 nodes.json |
| `proxyctl doctor` | 体检 |
| `proxyctl rules update` | 更新 geosite/geoip 规则集 |
| `proxyctl dns state / on / off` | 系统 DNS 指向 TUN / 还原（TUN 排障用） |
| `proxyctl repair` | TUN 没跑但 DNS 仍指向 TUN 时自救（登录时自动跑） |
| `proxyctl agent install` | 安装“登录即 `proxyctl up`”的开机自启（`com.local.proxyctl`） |
| `proxyctl sub add/update/list` | 订阅管理（拉取→去重→实测→排序） |

## 目录结构

```
proxyctl/               主程序（单文件 Python，无依赖；ROOT 按 __file__ 解析）
nodes.json              节点与 client 配置（0600，含凭据，不入库）
subs.json               订阅列表（不入库）
bin/sing-box            内核二进制（39M，不入库；proxyctl setup 从 v2rayN 目录复制）
assets/srss/*.srs       geosite/geoip 规则集（不入库；proxyctl rules update 生成）
runtime/                config.json、pid、日志、cache.db、DNS/系统代理备份（不入库）
backups/                本机数据备份（不入库）
launchd/                守护任务模板（__ROOT__ 占位）+ install.sh
tests/test_tun.py       TUN/DNS 防泄漏补丁的回归测试（全部打桩，不碰真系统）
TUN.md                  TUN / DNS 接管的设计与踩坑记录
```

所有路径都相对仓库根目录计算，**整个目录可以整体搬家**，搬家后按下面三步收尾即可。

## launchd 守护任务

`launchd/*.plist` 是模板，`install.sh` 按仓库当前位置渲染到 `~/Library/LaunchAgents` 并加载。
仓库搬家后重跑一次，不要手改 `~/Library` 里的副本。

```bash
bash launchd/install.sh            # 安装 / 重装全部
bash launchd/install.sh status    # 查看加载状态、路径是否匹配当前仓库
bash launchd/install.sh uninstall # 全部卸载
```

| Label | 频率 | 作用 |
| --- | --- | --- |
| `com.zc.proxyctl.repair` | 登录时 | DNS 自救：TUN 没跑却把 DNS 指向 TUN 时自动还原 |
| `com.zc.proxyctl.watchdog` | 每 2 小时 + 登录 | 当前节点挂了自动切换；全挂则刷新节点列表 |
| `com.zc.proxyctl.monitor` | 每小时 | VPS 流量/服务健康/线路延迟巡检 |
| `com.zc.proxyctl.monitor-speed` | 每周一 05:10 | 额外做一次 10MB 测速（消耗流量） |
| `com.zc.proxyctl.refresh` | 每周一 04:00 | 刷新免费节点列表 |

日志：`runtime/launchd-*.log`、`runtime/watchdog.log`、`runtime/monitor.log`；
`repair` 的输出在 `/tmp/proxyctl-repair.log`。

## 维护

```bash
./proxyctl rules update          # 规则集过期时
./proxyctl tune                  # 换了线路/服务端后重测 hysteria2 带宽
./proxyctl sub update --all      # 订阅节点更新
python3 tests/test_tun.py        # 回归测试（隔离沙箱，可随时跑）
```

## 搬家 / 迁移清单

1. 整体移动目录（同一磁盘内 `mv`，不会打断正在运行的内核）。
2. `./proxyctl gen`：重新生成 `runtime/config.json`，把规则集/cache 的绝对路径刷新到新位置。
3. `bash launchd/install.sh`：按新路径重渲染并重载 5 个守护任务。
4. 可选：`sudo ./proxyctl down && sudo ./proxyctl up --tun`，让内核进程的启动参数也指向新路径。
5. `./proxyctl status && ./proxyctl doctor` 验证；`bash launchd/install.sh status` 确认路径匹配。

## 安全约定

- `nodes.json`、`subs.json`、`free-nodes/` 含节点凭据 / 订阅地址，已在 `.gitignore` 中排除，**不要提交**。
- `runtime/` 内有生成的 config、日志、DNS 备份，同样不入库。
- `bin/sing-box`、`assets/srss/` 是可再生成的二进制资产，不入库；换机后跑 `./proxyctl setup`。

## 迁移记录

- **2026-10-22**：从 `~/Projects/test/proxyctl`（临时目录）迁移到 `~/Projects/proxyctl`，纳入 git 管理；
  5 个 launchd 任务改为仓库内模板 + `launchd/install.sh` 渲染安装；`runtime/config.json` 重新生成。
