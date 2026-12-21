# 面向长期运行服务的独立评审 — `01af251`

**评审对象**：`review/prod-readiness` 分支，基线 `01af251376e39835d48cdd8b27598e35b25a1f75`
（2026-12-21），相对 `main` 的 6 个提交。

**评审范围**：以「该研究程序离长期运行的网络服务/代理还差什么」为问题，
审阅 6 个提交的代码、测试与文档，并在两台管理员自有 Linux 主机
（经既有 WireGuard 转发链路互联）上做有界实机验证。

**结论一句话**：6 个提交本身正确、可重复、无明显回归；但研究程序距离
长期运行服务仍有 2 个 P1 级缺口（内存随累计流量线性增长、以及预认证
状态 5 s 过期后 failover 无法恢复），均在本次提交之前已存在，属于
`docs/spec/m5-release-readiness-gate.md` 的 blocked 范围，本次评审不
改变任何 release/production 状态。

本文件不构成独立安全评审、发布批准或生产就绪声明；standing VPS lab
authorization（`docs/standing-vps-lab-authorization.md`）范围内的实机
结果只是有界实验证据。文中的主机地址、隧道地址、密钥材料一律不写入
仓库（授权 §1 要求）。

---

## 1. 审查的提交

| 提交 | 主题 | 评审结论 |
| --- | --- | --- |
| `5224652` | socks：双向 half-close 收尾、ACK 队列上界、截断读 fail-closed | 通过（§3.1） |
| `ea0263d` | benchmark sampler fixture 自收养孤儿、不依赖容器 PID 1 | 通过 |
| `9ef9d01` | 发布包 smoke 在受限调用方 umask 下校验模式一致 | 通过（§2 实机复验） |
| `f9fb1b3` | failover：UDP 地址族匹配 + warm/cold TCP 恢复协商设界 | 通过（§3.3、§4） |
| `952223a` | failover server：TCP 重放范围连续性与交付边界校验 | 通过（§3.2） |
| 文档提交 | `docs/bench/isolated-warm-failover.md` 证据记录 | 通过（一处工具链哈希差异见 §5.5） |

工作树在 `01af251` 上干净；测试、校验脚本均未删断言、未改既有阈值
（`socks_d075.rs` 的吞吐用例在 `main` 上已是 512 KiB，本分支只清掉了
过期注释）。

---

## 2. 构建机上的完整检查

在构建机（Linux x86_64，48 vCPU，rustc 1.98.0 / `88d9e12ae`）对
精确 `01af251` 跑 `scripts/check.sh`（日志 1581 行）：

- `cargo fmt --all -- --check`、`cargo check --workspace --locked`、
  `cargo clippy --workspace --all-targets --locked -- -D warnings` 全部通过；
- `cargo test --workspace --locked`：**52 个 suite，861 passed，0 failed**；
- 全部 governance/证据脚本（`check-governance-status`、`check-era4-*`、
  `check-plan-sync`、`check-decision-index`、canonical vectors、release
  package 可重复性/smoke、sampler、periodic/bench 等）均通过；
  脚本 `set -eu` 下走到最后一行（`periodic command tests: ok`）。

发布包与安装演练：

- `scripts/release/build-package.sh`（`01af251`，rustc 1.98.0）产出
  `nekomusume-0.1.0-x86_64-unknown-linux-gnu.tar.gz`，
  archive SHA-256 `e7284681f6e2d3ce26311215937c2c7dd628cedb0c4f32ac6e9bf3196954dba4`，
  binary SHA-256 `a9abe059d0858a1866e7bf9ad714146f6ffc9bcf0b630299f6e4896c6e937f89`；
- `smoke-package.sh` 通过；在第二台主机（VPS）上走完
  `安装 → 升级切换 → 回滚`（`current -> releases/A → releases/B → releases/A`），
  在 `umask 077` 下解包、`SHA256SUMS` 全 OK、每步 `capabilities --json` 正常，
  演练目录随后删除。这同时是本分支 `9ef9d01` 修复的直接实机验证。

### 2.1 隔离 netns 用例（`scripts/bench/isolated-warm-failover.py`）

对 `01af251` 的 release binary（SHA-256
`c124e90270ce49ea36dc479f9bc09f722b6a5a58d6de44dd6f08d2d1449e1669`）
在构建机上跑 3 轮，每轮 4 个用例全部成功（`rc=0`，`confirmed_bytes=48`）：

| 用例 | kernel_drops | tcp_replays | decision_us（3 轮范围） |
| --- | ---: | ---: | --- |
| data（IPv4 数据丢） | 1 | 2 | 3 509 796 – 3 513 920 |
| ack（IPv4 第二个 ACK 丢） | 1 | 2 | 3 510 458 – 3 511 644 |
| all-acks（IPv4 应用 ACK 全丢） | 2 | 3 | 9 455 739 – 9 456 006 |
| ipv6-cessation（IPv6 对端停答） | — | 2 | 3 510 745 – 3 517 022 |

---

## 3. 代码审阅要点

### 3.1 socks（`5224652`）

- **双向 half-close 收尾**：上传方 `fin_sent && inflight.is_empty()` 后转入
  `wait_for_peer_fin()`；下载方收到对端 FIN 只 `shutdown(Write)` 并
  `mark_peer_fin()`；返回 `up.and(downloaded)`；成功路径只在
  `up.is_err()` 时 `shutdown(Both)`，随后 `control.shutdown(Both)`
  唤醒阻塞在下一帧的下载线程。与 D075「两个 FIN 都完成才算干净退出」一致。
- **ACK 队列上界**：`acked.len() >= PUMP_WINDOW` 即拒；在途窗口固定 6 条、
  对端每条记录恰好一个有序 DeliveryAck，稳态下排队 ACK 不会超过 6；
  超界即断（fail-closed）。
- **截断读**：`frame_read_until` 取代重试循环，半帧+超时不再被当作可重试。
- 非缺陷备注：socks 连接仍受既有 `IDLE_CAP=600s` 空闲拆除约束（§5.4）；
  `--reliable-udp` 的 `udp_prefix=2` 与客户端分区（record 0/1 可靠拥有、
  其余 uncertain）一致。

### 3.2 failover 重放范围（`952223a`）

服务端 `next.map_or(index > udp_prefix, |expected| index != expected)`：

- 首条 TCP 重放允许落在 `0..=udp_prefix`（`--reliable-udp` 为 2，否则 1），
  即只能回放「UDP 拥有前缀」或其后一条；
- 其后必须严格连续到 `replay_end`（migration-back 时排除保留记录）；
- `app.len() != replay_end * bytes` 拒绝边界不完整；
- 客户端 `unacked_retained_records = outstanding + pending_acks`（排序）
  保证「乱序到达后仍按偏移连续」，与上述连续性断言配套。

我最初把 `index > udp_prefix` 误读为「合法条件」，实际是「非法条件」；
手工复跑 `--reliable-udp --drop-post-auth-delivery-acks` 验证：服务端按
0/16/32 连续回放并发出 ACK，无 `unexpected TCP replay range`。

### 3.3 warm/cold TCP 恢复设界（`f9fb1b3`）

`connect_resume` 把 TCP connect、版本协商、Noise、`admit_data` 绑到同一
deadline（客户端为独立的 phase budget，服务端为 `experiment_deadline`）；
`DeadlineReader` 每次读重算剩余时间。`udp_bind_addr` 修复了 `--addr ::1`
时 UDP 绑定 `0.0.0.0` 的地址族错配。既有 `.unwrap()` 换成带类型的错误。

---

## 4. 两主机实机验证（有界）

**方法**：构建机（客户端）与 VPS（服务端）经既有 WireGuard 转发链路直连
（IPv4 与 IPv6 各一条地址）。**未修改**任一主机的防火墙、路由、qdisc/tc；
只启动/停止本轮 `neko-cli` 进程与临时日志；端口均在 40080–40100，
`count=3`、`bytes=16`、单轮 ≤ 40 s，远在授权边界内。服务端用 `setsid`
脱离 SSH 会话，结束后按 PID 终止并校验无残留监听。

### 4.1 受控故障 failover（各 3 轮）

| 场景 | UDP 确认 | TCP 重放偏移 | 决策时刻 | 决策 → 首个重放 ACK | 字节校验 |
| --- | ---: | --- | --- | ---: | --- |
| warm IPv4（服务端 1 次回复后停答） | 1 条 | 16, 32 | 3.97 – 4.01 s | 122 – 124 ms | 48/48 |
| warm IPv6 | 1 条 | 16, 32 | 3.97 – 4.00 s | 123 – 126 ms | 48/48 |
| cold IPv4（对端认证后 DeliveryAck 全扣） | 0 条 | 0, 16, 32 | 9.08 – 9.18 s | 938 – 976 ms | 48/48 |
| cold IPv6 | 0 条 | 0, 16, 32 | 9.18 – 9.19 s | 937 – 966 ms | 48/48 |

每轮客户端 `failover_accounting` 均为 `confirmed_records=3,
confirmed_bytes=48, lost/duplicate/conflicting=0`；服务端均为
`failover_server_ok session=7001 records=3 application_bytes_total=48`。
`recovery_latency_us` 字段（决策 → 首个重放数据被接受）为 warm 52–72 µs、
cold 773–812 ms。

### 4.2 外部（链路外）丢包

仓库自带的 `tools/impair-proxy` 的 UDP 上游 socket 固定绑定
`127.0.0.1:0`（`tools/impair-proxy/src/udp.rs:66`），只能用于本机
loopback，无法作为两台主机之间的在路损伤代理 —— 先前两次失败即此原因，
非被测程序问题。改用临时中继（转发 UDP/TCP，对 server→client 方向在
前 3 个数据报之后丢弃）后：

- **外部 ACK 丢失**：客户端 1 条经 UDP 确认；健康检查失败
  （`udp_health_failed reason=udp_path_degraded
  diagnostic_cause=authenticated_delivery_ack_timeout`）；warm 升格，
  经中继 TCP 回放 16/32 两条，`confirmed_records=3 / 48 bytes`，`rc=0`；
  服务端 48 字节交付并打印 `failover_server_ok`（无 seam 时服务端自报
  `controlled_udp_stop=true`，与 `docs/bench/isolated-warm-failover.md`
  的说明一致）。

### 4.3 120 s 周期 TCP 长连接 + 资源采样

`periodic-server`/`periodic-client`，500 ms 间隔、256 B、共 240 条：

- 客户端：`attempted=240 confirmed=240 missing=0 duplicates=0`，
  p50 27 ms / p95 30 ms，`reconnects=0`，`cleanup=verified`；
- 服务端：`authenticated=true received=240 confirmed=240 duplicates=0
  elapsed_ms=120134 cleanup=verified`；
- 采样（每 15 s）：客户端 RSS 3 116 → 3 160 KB，FD 恒 4，线程恒 1。

---

## 5. 发现的问题

### P1-1（既有，系统性）socks 长连接的会话历史随累计字节线性增长，并在 2 GiB 处失败

**现象**：本机 loopback 跑 `socks-server` + `socks-client`，双向各
32 MiB（1 KiB 记录）：

```text
t(s)  已发MiB  server_rss(KB)  server_fd  client_rss(KB)  client_fd
0     0        3 252           10         3 180           10
10    6        11 316          10         11 244          10
20    16       23 864          10         23 792          10
34    32       41 492          10         41 420          10
final 32       43 000          10         42 928          10
```

`pump_summary`：`records_admitted=32769 records_retired=32769
max_in_flight=6 backpressure_events=17314 elapsed_ms=35114`
—— pump 自身正常，增长来自 `neko_session::SessionRuntime`：

- `received: BTreeMap<(StreamId, u64), Vec<u8>>` 为每条收到的记录保留
  一份数据副本，只在会话终止（cancel / close）时清空；
- `events: Vec<RuntimeEvent>` 每条记录追加 3–4 条事件，无任何上界；
- `total_bytes` 是生命周期累加器，达到 `limits.max_total_bytes`
  后 `receive` 返回 `TotalLimit`。socks 的 `limits()` 用测量例外值
  **2 GiB/连接**（`SESSION_TOTAL_BYTES`），`MAX_CONNS=16`。

**后果**：一条 socks 连接传输到 2 GiB 就会失败退出；在此之前单连接
RSS 可涨到 ~2 GiB，16 并发上限下理论峰值 ~32 GiB。对「长期运行的代理」
是硬阻断，也与 D075 文档「memory ceilings remain bounded and
test-covered」的表述不符——现有 `window_budget_fits_declared_ceilings`
只 pin 了队列宽度和 AckGate。

**根因归属**：`SessionRuntime` 是「有界实验」语义（`events` 保留历史
在 `docs/reviews/dev-i4-bnd-synthesis-20260921.md` 已被标为
**D019/maintainer gate**，另一份评审明确写「No new numeric cap may be
invented by the reviewer or coding agent to patch this」）。本次评审
**未**擅自修改核心语义或发明上限。建议（需 maintainer 决策）：

1. 为运行时增加显式的「有损载体可安全回收」接口（例如调用方确认已发送
   DeliveryAck 后，按已确认前缀回收 `received` 去重历史），默认行为不变；
2. 把 `events` 保留历史上界与 D019 一起决策；
3. socks 侧确认回收后，`SESSION_TOTAL_BYTES` 才可作为总闸而不是连接寿命上限。

### P1-2（既有，设计边界）服务端预认证状态过期后，failover 无法恢复

**复现**：两主机路径，外部中继把 client→server 的 UDP 数据报丢弃
（握手 2 个数据报通过，其后全丢）。客户端：

```text
r9_udp_ack_deadline_elapsed session_outstanding:1
udp_uncertain_range_sent ... offset:16
neko: TCP resume frame failed      (client rc=2)
```

服务端：

```text
udp_authenticated session=7001 generation=0
udp_preprogress_expired ... secure_retired:true resume_guard_retired:true
tcp_negotiated session=7001 generation=1 version=0
（之后无 tcp_authenticated，连接被静默丢弃）
```

**根因**：服务端 `handshake_admission` 只在首个通过认证的 Data
（`runtime.receive(...).is_ok()`）时才 `preauth.release`；若上行数据全丢，
`preauth.expire()` 按 D019 候选值（`idle_timeout_ms=1000`、
`max_lifetime_ms=5000`）到期，服务端清掉 `secure` 与 `ResumeGuard`
（`udp_preprogress_expired`，该行为由
`expired_preprogress_udp_session_is_retired_before_delivery_and_fresh_handshake_recovers`
pin 住）。客户端此时（`--duration 6` → 应用期限 6 s + 3 个健康窗口 ≈ 9 s）
才发起 warm TCP 恢复，`guard.as_mut()...attach_with_negotiation(...)` 为
false → 服务端不发握手响应即丢连接 → 客户端 `connect_resume` 读到截断帧，
硬失败。

**后果**：failover 仅在「握手后 1 秒内有数据被服务端收到」或「5 秒内完成
恢复」时可用；「UDP 一整段黑洞（> 5 s）」恰好打不中。这不是本分支引入
的回归（`main` 上同样时机），但也是当前**没有任何测试覆盖**的边界。

**建议**：把「ResumeGuard 是否跟随预认证票据过期」提交 maintainer 决策；
若保留过期语义，客户端在 TCP 恢复被拒后应回退到全新握手（新逻辑会话），
而不是硬失败。

### P2-1 `tools/impair-proxy` 只能 loopback

`tools/impair-proxy/src/udp.rs:66` 上游 socket 绑定 `127.0.0.1:0`，
`README.md` 也写明是 loopback 代理。作为 WAN 在路损伤工具不可用；
若要「真实链路上的有损段」，需可指定绑定地址的中继，或继续用隔离 netns。
本次评审用的是临时 Python 中继（未入库）。

### P2-2 socks 空闲 600 s 直接拆除

`IDLE_CAP = 600s`：空闲超过 10 分钟无对端帧即判死。对研究用 SOCKS 入口
是既定安全边界，但对长期连接（心跳间隔长的应用）不够用；是否放宽属设计决策。

### P2-3 发布包二进制哈希与本分支文档记录不同（工具链差异）

`docs/bench/isolated-warm-failover.md` 记录 `9ef9d014` 的包二进制
SHA-256 `8a8a7e0d…`（Rust 1.100.1）。本次在构建机用 **rustc 1.98.0**
重建 `01af251`：archive `e7284681…`（`scripts/check.sh` 的包可重复性自检
也产出同一 archive 哈希），binary `a9abe059…`。不同是工具链差异所致，
不是缺陷；建议文档补上 archive 哈希与 rustc 版本，避免被误读为「可复现失败」。

---

## 6. 未验证 / 证据边界

- 未做：公网 Internet 路径（本次只在自有主机间 WireGuard 转发链路上跑，
  RTT ~28 ms，无丢包）；NAT/地址变更；主机重启/进程崩溃恢复；>120 s soak；
  并发多连接压测；HY2 对照。
- 未做：`--reliable-udp` 与长时间/多记录的组合。
- 未做：第三方目标、扫描、任何主机网络配置变更。
- 本轮所有实机进程均已停止、临时目录已清理。

---

## 7. 建议的下一步（按优先级）

1. **P1-1**：maintainer 决策 `SessionRuntime` 历史回收接口与 `events`
   上界（D019）；在此之前 socks 对外只能声明为「有界研究入口」。
2. **P1-2**：决定 `ResumeGuard` 是否随预认证票据过期；若保留，客户端
   增加「TCP 恢复被拒 → 全新握手」回退路径，并补一个覆盖「上行数据全丢
   超过 5 s 后 failover」的进程级回归。
3. **P2-1**：给 `impair-proxy` 增加可配置绑定地址，或补一个双主机中继
   脚本用于 WAN 有损实验。
4. **P2-2**：socks 空闲上限独立评审。
5. **P2-3**：文档补 archive 哈希与工具链版本。

---

## 8. 复现命令（地址已脱敏）

```bash
# 构建机（<HOST_A>），精确提交
git checkout 01af251376e39835d48cdd8b27598e35b25a1f75
bash scripts/check.sh > check-01af251.log 2>&1; echo $?

# 隔离 netns warm failover ×3（构建机）
cargo build --locked --release -p neko-cli
for i in 1 2 3; do unshare -Urn python3 scripts/bench/isolated-warm-failover.py \
    target/release/neko-cli; done

# 发布包 + 安装演练
OUT=dist bash scripts/release/build-package.sh
bash scripts/release/smoke-package.sh dist/*.tar.gz

# 两主机（<HOST_A> → <HOST_B> 经既有隧道）
# 服务端： failover-server --udp-port 40090 --tcp-port 40091 \
#           --udp-bind <B4>:40090 --tcp-bind <B4>:40091 \
#           --count 3 --bytes 16 --duration 15 --diagnostic <seam>
# 客户端： failover-client --addr <B4> --udp-port 40090 --tcp-port 40091 \
#           --count 3 --bytes 16 --duration 6 --diagnostic <flags>
#   warm: 服务端 --cease-udp-replies-after 1；客户端 --automatic-health-failover
#   cold: 服务端 --drop-post-auth-delivery-acks；
#         客户端 --automatic-health-failover --cold-health-failover
# IPv6：同上，把地址换成 <B6>，服务端 --udp-bind [<B6>]:40090 等
```

`--diagnostic` 日志中的 `failover_timing` / `failover_accounting` /
`udp_health_failed` / `tcp_delivery_ack_validated` / `ordered_records_complete`
与 `failover_server_ok` 是本次所有表格数字的直接来源。

---

## 9. 后续（2026-12-21）

- **P1-2 已修**（`8567526`、`064ff6f`）：客户端在 TCP 恢复被拒后先用 UDP 重新
  握手，在阶段预算内重送尚未确认的 UDP-owned 记录，再在同一新 guard 上完成
  TCP 恢复；回归测试
  `cold_health_failover_after_preprogress_expiry_recovers_by_fresh_handshake`
  —— 不带修复时失败于 `TCP resume frame failed`，带修复通过。本地门禁在
  `064ff6f` 上 `scripts/check.sh` rc=0（52 suite，862 passed，0 failed）。
- **P1-1 已修**（`c3018cc`、`3000024`；决策 D078）：`SessionRuntime` 新增
  `release_confirmed_prefix` / `release_confirmed_send`（确认前缀与已确认发送
  额度回收，从 `total_bytes` 扣除），`events` 改 4096 条环形缓冲 +
  `events_dropped()`；socks 在 ack 后显式回收。`3000024` 上 feimo
  `scripts/check.sh` rc=0（52 suite，872 passed，0 failed）；socks 双向各 2 GiB
  （合计 4096 MiB）loopback 实测 200.65 s 完成、越过 2 GiB 无 `TotalLimit`、
  RSS 全程持平（~3.4 MB，斜率 0.0 KB/MiB）；main `53f9f6e` 负控复现线性增长
  （~590 KB/MiB）。设计提案
  `docs/research/session-runtime-retention-proposal-20261221.md` 已标记已采纳。
- **P2-1 已修**（`a5f04f8`）：`impair-proxy` 新增 `--upstream-bind HOST:PORT`，
  UDP 上游 socket 与 NAT rebind 共用同一地址；默认仍是与 upstream 同地址族的
  loopback（IPv4 行为不变）。feimo 上 impair-proxy 单元 26 + e2e 18 全过；
  跨回环快速验证用 `192.168.16.249:9410/9411`，上游看到源地址
  `192.168.16.249`。
- **P2-3 已记**（`a5f04f8`）：`docs/bench/isolated-warm-failover.md` 补
  `01af251`/rustc 1.98.0 的 archive `e7284681…` 与 binary `a9abe059…` 哈希，
  并注明哈希只在同一工具链内比较。
- **未动**：P2-2（socks 空闲 600 s 拆除）待设计决策；§6 的未验证边界仍在。
