# TUN 全局接管 + DNS 防泄漏（2026-10-22 起）

> 架构：全 Rust 原生单二进制 `umbra` + sing-box 内核 + Tauri 2 macOS 桌面端，零 Python 运行时依赖。
> 根 `Cargo.toml` 是 workspace（`crates/umbra-core`、`umbra-sys`、`umbra-sub`、`umbra-ai`、`umbra-ops`、`umbra-cli`），
> 用 `cargo build --release --bin umbra` 构建。`umbra watchdog` 与 `umbra monitor-vps` 是内置子命令，
> 不再有独立的 `watchdog.py` / `monitor-vps.py` 脚本。

## 现在是什么状态

所有流量（不只浏览器）走 **TUN 接口 utun9**，DNS 全部指向 TUN 内的 `172.19.0.2`，
由 sing-box 的 `hijack-dns` 接管后经代理用 Cloudflare DoH 解析 ⇒ 运营商和路由器都看不到查询。

- TUN 内核必须以 **root** 运行（建虚拟网卡要权限），所以 `up`/`down` 要 `sudo`。
- TUN 模式下**系统代理是关闭的**（两套一起开会绕开 TUN 的 DNS 劫持）。
- TUN 接口**只配 IPv4**（`172.19.0.1/30`），不再给 utun9 装 IPv6 地址/路由；DNS 层仍然屏蔽 AAAA。

## 日常命令

```sh
sudo umbra up --tun     # 开：全局接管 + DNS 指向 TUN
sudo umbra down         # 关：还原 DNS → 停内核 → 清 TUN 标记
sudo umbra restart --no-tun   # 退出 TUN 但仍要用代理：还原 DNS → 内核重启成系统代理模式
sudo umbra restart --tun      # 反向：从系统代理模式切进 TUN（同样走预检 + 失败回滚）
umbra status            # 看状态（普通用户即可）
umbra dns state         # 每张网卡的 DNS 现状
sudo umbra dns off      # 只救 DNS（TUN 异常时的急救）
umbra repair            # 自动判断：TUN 没跑却把 DNS 指过去就还原（登录时自动跑）
umbra apply             # 应用配置：能热的真热（名单/规则集/切节点），其余列出来等重启
```

`umbra switch` / `umbra sub` 等热操作在 TUN 模式下**不会**重启内核（root 权限问题）。
改完**分流名单**（`allow`/`deny`/`route`/`process`、`switch --group ai`）想立刻生效，什么都不用做：
名单藏在 `runtime/rulesets/pc-*.json`（`pc-proxy-domains` / `pc-direct-domains` / `pc-ai-domains` /
`pc-proxy-processes` / `pc-direct-processes`）里，写盘就被内核的 fswatch 换载，TUN 模式下同样**不需要 sudo**。
手工编辑 nodes.json 的 `client` 段之后跑 `umbra apply`：能热的当场热，剩下的告诉你
「必须重启」（退出码 3）；要**重建 utun**（改 `tun.enabled` / `dns_addr` / `block_ipv6`）就得
`sudo umbra restart`（或 `sudo umbra apply --restart`）。TUN 地址 `172.19.0.1/30` 与 MTU `9000`
写死在 `crates/umbra-core/src/render.rs`，`nodes.json` 里可配的只有 `tun.enabled` / `tun.dns_addr` /
`tun.block_ipv6`，要改地址或 MTU 需要改代码并重新构建。`restart --tun` / `--no-tun`
不是"绕过预检直接重启"：参数会合进内存里的配置，仍旧先 `sing-box check`、再最短空窗重启，
失败自动回滚，并且 `--port` / `--api-port` / `--node` 也走同一条路径。

`apply` / `restart` 的退出码是同一套契约：`0` 全部生效；`3` 热的部分已生效或 dry-run 检出
待重启（`restart` 不会返回 3，它总是尝试重启）；`1` 未发生重启且未完成全部应用（校验没过 /
非 root / 内核拒收等；热路径可能已部分生效，以 `--json` 的 `applied`/`state` 为准）；
`4` 重启失败但已回滚到旧配置；`5` 重启失败且内核当前已停（需要 `sudo umbra up`）。

## 重启之后

`networksetup` 改的 DNS 是持久化的，root 内核不是开机自启的。所以重启后：

1. 登录时 `com.zc.umbra.repair`（`RunAtLoad`）自动检查：TUN 没跑就把 DNS 还原成系统默认
   → 机器至少能正常上网；
2. 看门狗每 2 小时巡检时发现内核没跑也会先自动尝试拉起（TUN 优先走特权助手，失败退
   `sudo -n umbra up --tun`）；仍失败时 TUN 下会 `umbra dns off` 还原系统 DNS，并弹窗提示
   「自动拉起失败，请点击菜单栏图标重试或重启 App」；
3. 想恢复代理：`sudo umbra up --tun`。

**不会**出现"重启后整机无法解析域名"的黑屏状态——这正是 `repair` 存在的理由。

## 为什么 DNS 用 172.19.0.2 而不是 172.19.0.1

`172.19.0.1/30` 是 utun9 自己的地址，内核把它当本地投递，包永远到不了 sing-box；
`172.19.0.2` 才走 on-link 路由进 TUN 被 `hijack-dns` 接管。

## DNS 层屏蔽 AAAA（2026-10-22 18:20 加）

```jsonc
{"action": "predefined", "rcode": "NOERROR", "query_type": [28]}   // 28 = AAAA
```

TUN 模式下节点（VPS）**没有 IPv6 出口**。浏览器拿到 AAAA 记录后会优先连 IPv6，
握手被 VPS 的 `dial tcp6 ... network is unreachable` 打回，页面直接白屏 / ERR_CONNECTION_RESET。
在 DNS 层直接回答「本站无 AAAA」，应用从一开始就只走 IPv4，干净且无 5s 重试。

用 `NOERROR` 空应答而不是 `NXDOMAIN`——后者会让部分应用把整个域名判成不存在。

只影响 TUN + `block_ipv6` 的组合；非 TUN 模式照常返回 AAAA。

## TUN 只装 IPv4（2026-12-01）

以前为了让 IPv6 也走 TUN 再拒绝，utun9 会同时配 `fdfe:dcba:9876::1/126`。问题是 macOS
一旦看到 v6 路由，微信这类**自带 HTTPDNS** 的应用会先拿到 CDN 的 AAAA 记录并尝试 IPv6；
TUN 里的 `ip_version: 6 → reject` 会把它打回，微信图片就加载失败。系统 DNS 的 AAAA 屏蔽
管不到微信自己的 DNS 缓存，所以文字（已建立的 IPv4 长连接）正常，图片（新连接）打不开。

现在 utun9 只配 v4，sing-box 不会安装 v6 路由；应用在系统层就拿不到可用的 IPv6 路径，
会自然回落到 IPv4。`block_ipv6` 现在只控制 DNS 层是否屏蔽 AAAA（以及兜底的 reject 规则），
不再决定 utun9 是否配 v6 地址。代价：本机有原生 IPv6 时，v6 流量会绕过 TUN 直连，
不再有防泄漏。`ip_version: 6` 的 reject 规则保留作兜底，正常不会命中。

## DNS 分流：国内走国内 DNS，被墙走远程 DNS（2026-10-22 19:42 加）

以前 DNS 只有两条路：节点域名用 bootstrap、其余全部 `final: remote`（Cloudflare DoH 经代理）。
结果是**所有域名都用海外 DNS 解析**，包括纯国内站。

两个真实故障都出在这里：

1. **Google 系域名拿到污染 IP**。`geosite-cn` 误收了 104 条 Google 域名（`fonts.googleapis.com`、
   `gstatic.com`、`dl.google.com`、`update.googleapis.com`…），路由层把它们判成国内直连；
   而 DNS 层国内站又该用国内 DNS——两边一凑，Google 域名被国内 DNS 解析成污染 IP
   （实测 `www.google.com → 157.240.7.20`，那是 Facebook 的网段），直连过去必然超时。
2. **国内站拿到海外 CDN 节点**。Cloudflare 给的 IP 离本机很远，直连过去反而慢：
   实测千川 7.6s、compass 6.8s。改用国内 DNS 后拿到本省电信节点，降到 0.2–0.4s。

现在的 DNS 规则顺序（`render_dns()`；更靠前还有节点域名 `bootstrap`、`hosts`、`query_type [64,65]`
回 `NOTIMP`、TUN + `block_ipv6` 时 AAAA 回 `NOERROR` 空应答，以及 Clash `Direct` / `Global` 模式分支）：

```jsonc
{"server": "remote", "domain": [...], "domain_suffix": [...]}   // proxy_domains 强制远程（pc-proxy-domains）
{"server": "direct", "domain": [...], "domain_suffix": [...]}   // direct_domains 强制国内（pc-direct-domains）
{"server": "remote", "rule_set": ["pc-ai-domains"]}             // AI 专用域名 → 远程 DNS
{"action": "predefined", "rcode": "NXDOMAIN", "rule_set": ["geosite-category-ads-all"]}  // 广告
{"server": "direct", "rule_set": ["geosite-private"]}           // 私网/局域网域名 → 直连
{"server": "remote", "rule_set": ["geosite-gfw"]}               // 被墙域名 → 远程 DNS
{"server": "remote", "domain": [...], "domain_suffix": [...]}   // Apple 排除域名（apple_cn_direct 时）
{"server": "direct", "domain": [...], "domain_suffix": [...]}   // Apple/iCloud 国内 CDN（apple_cn_direct 时）
{"server": "direct", "rule_set": ["geosite-cn"]}                // 国内域名 → 国内 DNS
```

路由层（`build_rules()`）与之一致：

```text
1. 局域网与节点自身 → 直连：嗅探、mDNS/LLMNR、hijack-dns、私有 IP / geosite-private、
   节点 IP 与域名、多播、国内 DNS IP / 域名
2. 分流模式 & 进程 & 显式名单：Clash Direct → STUN reject → IPv6 reject → Clash Global →
   proxy_processes → direct_processes（先于域名）→ proxy_domains → direct_domains →
   ai_domains（outbound: ai）→ 广告 reject → block_quic reject
3. 规则集与 Apple CN：geosite-gfw → Apple 排除域名（proxy）→ Apple/iCloud 国内 CDN（direct）
   → geosite-cn → geoip-cn
4. 默认出口：proxy
```

`geosite-gfw` 必须排在 `geosite-cn` 之前：Google 系那 104 条域名同时被两个规则集收录，
gfw 先判才能拿远程 DNS。路由层同理，`geosite-gfw → proxy` 也要排在 `geoip-cn`/`geosite-cn` 之前。

显式名单（`proxy_domains`/`direct_domains`）与 AI 组一律排在规则集之前，广告拦截也排在它们之后：
这样误杀时把域名加进名单就能放行。AI 组（`ai_group`）在 DNS 层走远程 DoH、路由层走独立 `ai` 出站；
按进程名单排在域名名单之前（需 TUN 由内核识别进程）。
`direct_domains` 原先排在 gfw 之后，22:16 挪到 gfw 之前与路由层对齐；
挪之前用临时内核实测现有 5 个域名（`opencode.ai`、`z.ai`、`zcode-ai.com`、`bigmodel.cn`、`chatglm.site`）
都不在 gfw 列表里，解析结果不变。

两个规则集有 30 条后缀重叠（`ldplayer.net`、`hiwifi.com`、`vpser.net`、`wujie.net` 等冷门域名），
gfw 优先后这批域名改走代理。实测都能连上（部分站点本身已停止服务，与规则无关）。

关键 CN 站不受影响：`www.baidu.com` / `www.qq.com` / `www.taobao.com` / `www.163.com` /
`www.jd.com` / `www.bilibili.com` 的 gfw 命中均为 False。

## 广告拦截：DNS 回 NXDOMAIN + 路由 reject（2026-10-22 22:16 加）

`client.ad_block`（默认 `true`）开启后，`geosite-category-ads-all` 规则集同时挂到 DNS 和路由两层：

```jsonc
// render_dns()：显式名单与 AI 组之后、geosite-private/gfw 之前
{"action": "predefined", "rcode": "NXDOMAIN", "rule_set": ["geosite-category-ads-all"]}
// render_config() 路由：进程与显式域名名单（含 AI 组）之后、block_quic 之前
{"action": "reject", "rule_set": ["geosite-category-ads-all"]}
```

**为什么必须排在 `geosite-gfw` 之前**：实测 `adservice.google.com` 同时被 gfw 和 ads 两个规则集收录，
排后面就会被 `gfw → remote` 先命中，广告域名照样解析成功、连接照样放行。

**为什么排在显式名单之后**：误杀时把域名加进 `direct_domains`（国内站）或 `proxy_domains`（海外站）
就能放行，不用关掉整个功能。

DNS 直接回 NXDOMAIN（而不是 0.0.0.0），应用侧看到「域名不存在」；路由层再 reject 一次，
兜住自带 DoH、或用了 DNS 缓存的 IP 的应用。规则集文件不存在时这两条规则自动跳过，不会阻塞启动。

```bash
# 关闭：nodes.json → client.ad_block: false
./umbra rules update     # 刷新规则集（上游 2026-10 起不再发 .srs，自动回退到 geosite.db 导出）
./umbra gen              # 重新生成 + sing-box check
sudo ./umbra up --tun    # TUN 模式重启内核后才生效（会短暂断网）
./umbra doctor           # 检查规则集是否就绪
```

`umbra status` 会显示广告拦截开关状态；`umbra doctor` 在开启但缺规则集时给警告。

**规则集来源与覆盖差异**：`setup` 从 v2rayN 的 `bin/srss` 复制本地资产
（`geosite-category-ads-all.srs` 约 1.2 MB，含 cnzz 这类国内广告联盟）；上游 SagerNet
自 2026-10 起只发 `geosite.db`/`geoip.db`，`rules update` 会回退到
`geosite export category-ads-all` + `rule-set compile`，生成约 8 KB 的 v2 列表——更权威但更窄
（实测少了 cnzz 等国内条目）。体积骤降时 `rules update` 会提示；想恢复旧覆盖就重新
`umbra setup`（从 v2rayN 拷回）或从备份恢复。`geosite-gfw` 在上游 db 里没有对应分类，
只能保持 v2rayN 资产，`rules update` 不会覆盖它。

局限：只按域名拦，拦不住纯 IP 广告、同域路径广告（`site.com/ads/...`），
也可能误杀少数把统计域名当 API 的站点；遇到就用显式名单放行。

## 为什么规则顺序不能乱

```jsonc
{"ip_version": 6, "action": "reject"}     // 必须在 geoip-cn / geosite-cn 之前
```

TUN 现在只配 v4，正常情况下 v6 包进不了 utun9；这条规则留作兜底。万一某个版本/平台仍装了
v6 路由，放后面的话，CN 站的 AAAA 会先命中 `geoip-cn → direct`，再挂在 IPv6 拨号超时上
（实测 5s 卡顿，日志刷 `dial tcp [2404:...]: i/o timeout`）。

## 回归测试

```sh
cargo test --workspace        # Rust workspace 回归测试
bash -n install.sh get.sh build-release.sh migrate-to-umbra.sh launchd/install.sh systemd/install.sh
plutil -lint launchd/*.plist
```

覆盖：DNS 备份权限、备份防投毒、还原失败保留备份、`dns on` 校验返回值、
启动失败不落盘、utun9 未建立时回滚、down 顺序、非 root 不动状态、
TUN 下禁止开系统代理、pid 复用误判、规则顺序、DNS 分流（gfw 远程 DNS 在 cn 之前、
proxy_domains 走远程）、广告拦截（规则集加载、NXDOMAIN/reject 均排在 gfw 之前、
显式名单放行、`ad_block=false` 全关、DNS `strategy=prefer_ipv4`）、
路由优先级（gfw proxy 在 geoip-cn/geosite-cn 之前）、TUN 只配 v4 且 `utun_ready` 认 v4 地址、
`repair` 两条分支。

## hijack-dns 只收 53 端口（2026-10-23 修）

```jsonc
{"network": ["udp"], "port": [5353, 5355], "outbound": "direct"}   // mDNS / LLMNR 先直连
{"protocol": ["dns"], "port": [53], "action": "hijack-dns"}        // 只劫持真正的 DNS 端口
```

**症状**：日志里成串出现

```
router: process DNS packet: unpack request: bad question name: dns: bad rdata
router: process DNS packet: unpack request: bad question name: dns: buffer size too small
```

**定位过程**：267 条报错全部落在 33 个 trace 上，每个 trace 只在 1–2 秒内爆发（连接本身
存活 1–5 分钟）；时间上完全落在 DNS 分流上线（0.1.1）之后的旧进程里，04:43 重启后归零。
报错来自 miekg/dns 的 `Unpack`：`bad rdata` 是 QNAME 标签非法，`buffer size too small`
是报文被截断——两者都表示「交给 DNS 模块的东西不是一条合法 DNS 查询」。

**根因**：原规则 `{"protocol": ["dns"], "action": "hijack-dns"}` 没有端口限制，凡是 sniff
判成 dns 的流量都会被交给 DNS 模块解包。mDNS（5353）与 LLMNR（5355）的报文长得像 DNS，
但多播响应、QU 位、被 MTU 截断的包都会让解包失败，于是刷出上面的错。它们本来就不该走代理。

**已经排除的**：`netstat -rn` 显示 `224.0.0/4 → link#14 en0`、`224.0.0.251 → en0`，
多播根本不进 utun9，所以 mDNS 多播不是来源（`ego Helper` 虽然常驻 `UDP *:5353` 也不背这个锅）。
剩下的可能就集中在**发往 53 端口的单播报文**上。

**实证复现（2026-10-23，决定性证据）**：不用抓包也能证明根因。当时内核还没重启，
跑的是**旧规则**（`hijack-dns` 无端口限制），往不同目标端口各发一个畸形 UDP 报文
（QDCOUNT=1 但 QNAME 标签长度非法），统计日志里 `process DNS packet` 的增量：

| 目标端口 | 报文 | 日志增量 |
| --- | --- | --- |
| `1.1.1.1:5353`（mDNS） | 畸形 | **+2** |
| `1.1.1.1:5355`（LLMNR） | 畸形 | 0 |
| `1.1.1.1:53`（DNS） | 畸形 | 0 |

同一个畸形报文，只有发到 **5353** 才会触发 `bad rdata`，精确坐实了「`hijack-dns` 未限端口
→ mDNS 端口的报文被当成 DNS 解包」这条因果链。复现脚本思路：普通 UDP socket 直发
`172.19.0.2` 之外的公网 IP（TUN 模式下会路由进 utun9），发送前后各 `grep -c` 一次日志。

**仍未知的部分**：具体是哪个客户端在 5353 上发这种畸形包（本机 `sudo` 需要密码，
`sudo -n true` 直接报错，没法 `tcpdump` 确认发送方）。不过既然规则已经把 5353 摘出去，
发送方是谁都不再影响结果。若升级后再出现，用下面的办法抓现行：

```sh
sudo tcpdump -i utun9 -n -X 'udp port 5353'        # 看报文内容与来源端口
# 或者临时把 nodes.json 的 client.log_level 改成 debug，再 umbra apply --restart（或 umbra restart）；排查完改回 warn
```

## 剩下那点 bad rdata 是会话级 sniff（2026-10-23 结案）

限端口之后 5353 通路彻底安静，但 53 端口上还有零星 `bad rdata` / `buffer size too small`。
查到最后发现它跟「哪个客户端」无关，是 **sing-box sniff 的工作方式**造成的：

**决定性复现**（普通 UDP socket，TUN 模式下路由进 utun9）：

| 做法 | 日志增量 |
| --- | --- |
| 只发畸形包（同一个 socket 第一个包就是畸形的） | **0** |
| 先发一条**合法** DNS 查询（拿到 83B 响应），再在同一 socket 上发畸形包 ×5 | **+5** |
| 同上，改成发 4 字节短包 ×5 | **+5** |
| 对 `1.1.1.1:53`、`8.8.8.8:53`、`172.19.0.2:53` 都试 | 都是 +3（每个包一条） |
| 12 字节 header（QDCOUNT=1 但完全没 QNAME）| 0 |

**机制**：sniff 是**按会话**判协议的，不是按包。一个 UDP 会话里只要出现过一条合法 DNS
查询，这个会话就被标记成 `dns`；此后在这个会话上发的**任何**报文都会继续走
`hijack-dns` → `miekg/dns Unpack`。所以：

- 畸形包单独发 → sniff 判不出 dns → 不进 hijack-dns → 不报错；
- 畸形包跟合法查询**同一个 socket** → 会话已被标记 → 照样当 DNS 解包 → 报 `bad rdata`。

这解释了为什么之前所有合成报文实验都打不出报错（每次都是新建 socket 直接发畸形包），
也解释了为什么报错总是「同一个 trace 在 1–2 秒内连爆几条」—— 那是一个已经建立的 DNS
会话（比如浏览器的 network service 复用一个 socket 做 DoH/普通 DNS）里混进了非 DNS 流量。

**影响**：包被丢弃，不进代理、不泄漏，代理功能完全正常。**配置层面消不掉** —— 除非
把 `hijack-dns` 整个去掉（那就没法做 DNS 分流和广告拦截了）。所以现在把它归类成
「会话级 sniff 噪音」，`umbra log --errors` 单独列一段并附归因，`doctor` 里
单独统计、**不计入待处理项**；真正可能指向故障的 DNS 失败（`exchange failed ... timeout`、
`connection reset by peer`）仍然算真实报错。

**排查用的复现脚本**（`/tmp` 下，随手可重写）：

```py
import socket, struct, subprocess, time
HDR = struct.pack(">HHHHHH", 0x1234, 0x0100, 1, 0, 0, 0)   # 一条合法查询的头
Q   = HDR + b"\x07example\x03com\x00" + struct.pack(">HH", 1, 1)
BAD = struct.pack(">HHHHHH", 0x4242, 0x0100, 1, 0, 0, 0) + b"\x40" + b"x"*10  # 标签长度非法

def count():
    return int(subprocess.run(["grep","-c","process DNS packet","runtime/sing-box.log"],
                              capture_output=True, text=True).stdout.strip() or 0)

s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.settimeout(2)
s.sendto(Q, ("1.1.1.1", 53)); s.recvfrom(65535)      # ← 关键：先让这个会话被 sniff 标记成 dns
b = count()
for _ in range(5):
    s.sendto(BAD, ("1.1.1.1", 53)); time.sleep(0.1)
time.sleep(1.5)
print("delta =", count() - b)                          # 期望 +5；去掉上面那两行发合法查询 → 0
```

## Gatekeeper 弹「未打开"sing-box"」怎么办（2026-10-23 记录）

**现象**：macOS 弹一个系统对话框，标题「未打开"sing-box"」，正文「Apple 无法验证
"sing-box"是否包含可能危害 Mac 安全或泄漏隐私的恶意软件」，按钮「完成」/「移到废纸篓」。

**原因**：`bin/sing-box` 是 Go 交叉编译出来的 adhoc/linker-signed 二进制，没有 Apple
开发者签名、也没做公证（notarization）。`spctl -a -t exec bin/sing-box` 会被判
`rejected` —— 这是上游 sing-box 的发行状态，本机消不掉（`spctl --add` 在 macOS 26 上
已直接报 "This operation is no longer supported"；ad-hoc 重签也照样 rejected）。

**影响范围**：只影响**走 LaunchServices 的启动路径** —— Finder 双击、`open`、或某个 GUI
程序把它当 App 打开。`umbra`（Rust 原生二进制）直接以 `execve` 启动内核，**不经过
LaunchServices**，所以 `sudo umbra up --tun` 完全不受影响。

**处置**：
1. 点「完成」。**千万别点「移到废纸篓」** —— 那会把内核二进制删掉（`umbra up` 会报
   「内核缺失」，得从 v2rayN 目录重新 `umbra setup`）。
2. 不要去 Finder 里双击 `bin/sing-box`，它是给 umbra 调用的，不是独立 App。
3. `umbra doctor` 会检查这件事：带 `com.apple.quarantine` 隔离属性算待处理项
   （`doctor --fix` 自动 `xattr -d`）；只是未公证则只打一行提示、不计入失败。
4. 从浏览器下载的发布包解压后可能带 quarantine，`install.sh` 会**先查 xattr 再决定跑不跑**
   内核 —— 带隔离就直接给 `xattr -d com.apple.quarantine <路径>` 提示，不会把安装脚本挂住。

## 睡眠唤醒：报错刷屏的真相与自愈（2026-10-30）

macOS 电池模式下 1 分钟无操作就睡，系统还会隔几分钟 DarkWake 做维护。每次网卡消失，排队中的
DNS 查询与 dial 就整批失败（`network is unreachable` / `no route to internet`）；醒来后旧 QUIC
连接半死，继续报 `can't assign requested address` / `stateless reset`。2026-10-30 那份日志里
3,742 条报错有 3,714 条（99.3%）落在睡眠/唤醒前后 90 秒内 —— 内核没坏，这是 macOS 的省电路径，
不是代理故障。

处置分两层（0.3.6）：

1. **内核层 `umbra wake`**：默认只把日志压回 `client.log_max_mb`（默认 8MB）—— 内核没有
   「重建 outbound」这类接口，所以**不假装**重载传输层。加 `--restart-if-unhealthy` 时先测一次
   延迟，失败后隔 2s 复测；**两次都不通**才走预检重启（新配置起不来会自动回滚旧配置），成功时
   日志里留 `--- wake <时间>：睡了 Ns，延迟不通，已预检重启内核 ---`。20s 内重复唤醒只做一次
   （DarkWake 会连着来），结果写 `runtime/wake.json`。若重启失败且内核已停，`wake.json` 记
   `needs_recovery: true`；下次 `wake --restart-if-unhealthy` 发现没有 pid 且带这个标记时，
   会先尝试恢复启动，而不是一直拿"延迟不通"去测一个根本没跑的内核。
2. **客户端层 `macos/src-tauri/src/power.rs`**：1s 心跳比对墙钟（睡着时 `Instant` 停走、
   `SystemTime` 照走），跳变 ≥5s 判定刚睡醒 → 调 `umbra wake` → 推 `power` 事件弹
   「已从睡眠恢复」。刻意不用 NSWorkspace/IOKit：不加新依赖、不写 unsafe，也不需要 root。

排查时手动跑一次 `./umbra wake --json`；日志体积先用 `./umbra log-trim --dry-run --json` 看。
**注意**：自愈只让后续请求早点走新连接，不会重放睡眠期间已经失败的那批请求。

## 已知边界

- 多播规则（`224.0.0.0/4`、`ff00::/8`）实际不命中——sing-box 不装多播路由，AirDrop/mDNS 走 en0 本来就正常。
- TUN 只配 IPv4：本机有原生 IPv6 时，v6 流量会绕过 TUN 直连，不再有防泄漏。
- 新插网卡 / 新 Wi-Fi 的 DNS 会回落到 DHCP，看门狗会在 2 小时内复查并重新强制。
- 卸载要按顺序：`sudo umbra down`（还原 DNS）→ 再删 launchd 项。先删守护进程会让 DNS 停在死 TUN 上。
