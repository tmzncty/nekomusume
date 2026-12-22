# 证据缺口实测 — 2026-12-22

**对象**：`main` `bfd848b`（P1-1/P1-2 修复合并后）。
**目的**：补 `docs/reviews/independent-prod-readiness-review-01af251-20261221.md`
§6 列出的未验证边界：真实公网路径、进程崩溃恢复、>120 s soak、并发多连接、
`--reliable-udp` 与多记录/长时长组合、WAN 源端点变更。

本文不是独立安全评审或发布批准；结果是有界实验证据，不改变 release /
production 的 blocked 状态。所有实验都在
`docs/standing-vps-lab-authorization.md` 的边界内（单次 ≤10 min、≤256 MiB、
≤32 并发 session、端口 40080–40100），未改防火墙/路由/qdisc/隧道/既有服务。

**一句话**：10 项里 9 项按预期通过；**W7 r1 测出一个真缺陷**
（`failover --reliable-udp` 初始两条记录遇乱序即死，见 §1.1；该 lane 的 P1，
不是 D078 回归，`failover` maturity=experimental）。其余负结果/细节见 §1.2–1.3。

## 身份与主机

| 项 | 值 |
| --- | --- |
| 提交 | `bfd848b`（Merge PR #24 `fix/p1-1-session-retention`） |
| 二进制 | `target/release/neko-cli`，SHA-256 `1c3446855485f802feb02c43cc64edf0b3a6f45df2e7b20a4231950fe648d89f`（1832824 B） |
| 工具链 | rustc 1.98.0 (`88d9e12ae` 2026-08-18)，feimo 构建，同一 sha256 部署到 VPS 与 rafa |
| loopback 主机 | feimo-server（Linux 6.8.0-147-generic，48 vCPU） |
| WAN 客户端 | rafa（Linux 6.8.0-147-generic，16 vCPU）→ VPS 公网 IP，无隧道 |
| WAN 服务端 | bj-lh-relay VPS 公网 IP（Linux 6.8.0-124-generic，2 vCPU，2 GB） |
| 公网路径基线 | `ping` 5 包 0% 丢包，min/avg/max = 30.687 / 31.015 / 31.558 ms |
| 原始证据 | feimo `/home/tmzn/review/loop-20261222/`（`REPORT.md`、`L1/ L2/ L3/ L4/`）；`/home/tmzn/review/wan-20261222/`（`REPORT.md`、`vps/logs/`、`rafa/logs/`） |

## 结果总表

| 项 | 位置 | 形状 | 结果 | rc |
| --- | --- | --- | --- | --- |
| L1a failover server kill -9（TCP replay 阶段） | loopback | reliable-udp 64×1170 | PASS：client rc=2，kill 后 0.0036 s 退出；重启后新会话 rc=0 | 2（被 kill 方 137） |
| L1b failover client kill -9（TCP replay 阶段） | loopback | 同上 | PASS：server rc=2，kill 后 0.003–0.007 s 退出（stderr 视读/写竞态为 `bad TCP data frame` 或 `TCP response send failed`）；重启后 rc=0 | 2 |
| L1c socks-server kill -9 传输中 | loopback | socks 2 s（已发 22.5 MB） | PASS：本地连接 0.001 s EOF；socks-client 不退出、有 pump_summary；重启后新连接 ok | — |
| L2 socks 16 并发 | loopback | 16×2 MiB 双向 | PASS：16/16 全成（1.06 s）；第 17 条被拒；收尾后再开 1 条成功 | — |
| L3 periodic 480 s soak | loopback | 480×512 B / 1 s | rc=0 双方，480/480；RSS 见 §1.2（不是 D078 证据） | 0/0 |
| L4a `--reliable-udp` 64×1170 | loopback | count 64 | PASS（client dur 10 / server dur 30，15.7 s，64 records/74880 B） | 0/0 |
| L4b `lab --scenario reliable-udp --rounds 64` | loopback | fixture | PASS（0.99 s，delivered 64，dup 0，conflict 0，pto fired 12） | 0 |
| L4c reliable-udp 长时长 | loopback | `NEKO_MEASUREMENT=1`，client 60 / server 90 | PASS（65.70 s，64 records） | 0/0 |
| W1 TCP 公网基础 | rafa→VPS | 16×1200 B | PASS（1588 ms，16/16；含 Nagle 伪影见 §1.3） | 0/0 |
| W2 UDP 公网基础 | rafa→VPS | 8×64 B | PASS（293 ms，8/8） | 0/0 |
| W3 warm failover 公网 ×3 | rafa→VPS | 3×16 B | 3/3 PASS（故障为服务端 seam 注入，见 §1.3） | 0/0 每轮 |
| W4 cold failover 公网 ×3 | rafa→VPS | 3×16 B | 3/3 PASS（同上） | 0/0 每轮 |
| W5 periodic 480 s soak 公网 | rafa→VPS | 480×512 B / 1 s | PASS 480/480，p50=p95=34 ms；RSS 见 §1.2 | 0/0 |
| W6 endpoint-rebind 公网 | rafa→VPS | 2×16 B | PASS（线缆源端口变更，非 NAT） | 0/0 |
| W7 reliable-udp 公网多记录 | rafa→VPS | 64 条 | **r1 FAIL（真缺陷，§1.1），r3 PASS**；r2 为 512 B 另一配置 | r1 2/2，r3 0/0 |
| W8 socks 公网入口 | rafa→VPS | 2 MiB 双向 | PASS（仅功能；9.26 s，0.432 MiB/s 合计；不是 D078 证据） | 0 |
| W9 multistream 公网 | rafa→VPS | 4 流×16×128 B | PASS（8192 B，events_dropped 0） | 0/0 |

## 1. 发现（负结果与需跟进项）

### 1.1 W7 r1 FAIL：`failover --reliable-udp` 初始两条记录遇乱序即死（真缺陷）

`failover --reliable-udp --count 64 --bytes 1170`（client duration 10，server
duration 25，**未带 `--automatic-health-failover`**）：

- client rc=2 @10.12 s：`UDP delivery acknowledgement failed: "UDP delivery
  acknowledgement timeout"`；server rc=2 @25.07 s：`failover timeout`。
- client 已发 record 0（`udp_datagram_sent` 1250 B）与 record 1
  （`r9_udp_record_sent offset:1170`），收到 `r9_udp_delivery_ack_validated
  offset:0`，之后 10 s 无进展。
- server 日志两条 1250 B `udp_datagram_received`（两包都到了，**不是丢包**），
  预认证 admission ticket 被保留两次（`udp_retained_input_charged` ×2，只有
  `receive` 成功的分支 `handshake_admission.take()` 才释放），随后只发出一条
  `udp_packet_ack_sent seq:0` + `udp_delivery_ack_sent seq:0`。
- **源级机制（reviewer 逐条对行号）**：
  1. 客户端初始两条可靠记录（record 0 `main.rs:3744-3762`、record 1
     `main.rs:3802-3819`）各发一次；随后的等待循环
     `while !outstanding.is_empty()`（`main.rs:3881`）**没有** `due_pto_probe`
     / `admit_retransmit`（`due_pto_probe` 唯一调用点 `main.rs:5046` 在
     `if automatic_health_failover && recovery_enabled` 的 post-return 块内）。
     本命令未带该 flag → 初始阶段无任何重传。
  2. 服务端 `main.rs:2303-2314` 是 `if ... runtime.receive(...).is_ok() { ... }`
     **没有 else**：乱序 record 在 `neko-session/src/lib.rs:1739-1741` 返回
     `Protocol` → 整段被跳过：不 `on_packet_received`、不发 packet ACK/Delivery
     ACK、无诊断负反馈，admission 不释放。
  3. 客户端超时：`recv_udp_delivery_ack` 返回 `UDP delivery acknowledgement
     timeout`（`main.rs:1793`）；只有带 `--automatic-health-failover` 才降级为
     保留 + 后续 TCP 重放（`main.rs:3901-3910`），否则 `fail(e)`
     （`main.rs:3916-3918`）→ 10.12 s rc=2，与 `--duration 10` 吻合。
- **性质**：`--reliable-udp` 研究 seam 的真缺陷（该 lane 的 P1）；**不是 D078
  回归**（`c3018cc` 未碰这些行）；**不是 release blocker**（`failover`
  maturity=experimental）。影响面：没有 `--automatic-health-failover` 的
  `--reliable-udp` 模式；带该 flag 时同样乱序会走降级 → TCP 重放。
- **是否已知边界**：无文档依据（`docs/decisions.md` 没有 `failover
  --reliable-udp` 的条目，D070 是 bulk UDP 窗口化；`USAGE` 里没写
  `--reliable-udp`；测试无「初始两条乱序」用例）。
- **修复方向**：(i) 服务端 `receive` 返回 `Protocol` 时发 typed 负反馈/诊断、
  不把 admission 挂住，更根本是会话窗口内乱序缓冲或给客户端可感知的丢包信号；
  (ii) 客户端把 PTO 接到初始两条（复用 `due_pto_probe`/`admit_retransmit`），
  或让可靠子集服从 `--automatic-health-failover`。
- **同配置的样本**：1170 B 跑了 2 次（r1 FAIL、r3 PASS，r3 带 VPS 有界
  `tcpdump -i any -s 96 -c 60 'udp port 40086'`，13 包，只覆盖头部窗口前 3 个
  datagram，显示两包按序到达：1250@.373898 → 64+86 B → 1250@.374294 → …）。
  1 失 1 成，**n=2 不给比例**；r2（64×512）是另一配置的 PASS，不能混算。
  r1 原样保留为负证据。
- 说明：`--bytes 1200` 不是合法 `failover` 载荷，`neko: bytes outside 1-1170`
  （`MAX_UNRELIABLE_DATAGRAM 1200 − PROCESS_DATA_HEADER_LEN 30 = 1170`）。

### 1.2 periodic 的 RSS：有界但不释放（不是 D078 证据）

- L3（loopback 480 s）：server VmRSS 3144 → 3448 KB（+304 KB，≈0.63 KB/record），
  client 3084 → 3180 KB（+96 KB），fd 恒 5/4。
- W5（公网 480 s，握手后基线）：client 3096@1 s → 3192 KB（+96 KB）；server
  2872@1 s → 3148@4 s（建会话）→ 3456 KB（+308 KB）。标题级数字 88→3192 /
  1168→3456 含启动/建连，不是增长。
- 原因：`periodic.rs` 不调用 D078 的 `release_confirmed_prefix/send`（只有
  `socks.rs` 调用）；server 端 `received` 保留 480×512 = 240 KB 载荷 + 每记录
  ~1 条事件 + BTreeMap 开销。量级被 periodic 上限约束（count ≤600、bytes
  ≤1170 → 载荷 ≤702 KB；measurement 下 32 MiB / 65530 条）。
- 定性：**有界、未发现失控**；本次 soak 没碰 D078 代码路径（事件环 4096
  `neko-session/src/lib.rs:32` 从未到达、回收 API 从未调用），**不能当 D078
  证据**。RSS 本身分不清「保留状态」与「微泄漏」，结论靠算术 + 上限。

### 1.3 行为细节（非缺陷，判读时需知道）

- **`--duration` 不是端到端墙钟上限**：服务端已死时 `failover` client 的失败
  墙钟约 2×duration（TCP 被拒）～3×duration（SYN 黑洞）。`--reliable-udp` 下
  client 先在 settle 循环等到自己 duration 到点（`main.rs:4060-4100`）才做
  TCP replay（~80 ms/record × 62 ≈ 5 s），replay 预算又是全新一个 `--duration`
  （`main.rs:4686`）→ 成功需 `server_duration > client_duration + replay + 握手`。
  该约定只写在测试注释（`crates/neko-cli/tests/probe.rs:2947`："the server must
  outlive that boundary"），USAGE 未写 → **默认对称 duration 下
  `--reliable-udp` 对任何 count 都失败**（server 的 deadline 先于 client
  settle 结束）。L4a 的 25/30 与 5/30 两次 rc=2 就是这个参数边界（不是协议失败）。
- **W1 的 99 ms/record 是实现伪影，不是路径基线**：31 ms RTT 下 16 次往返 +
  3 RTT 握手应 ≈0.59 s，实测 1588 ms（≈3 RTT/record）。原因同 L4a 的
  ~80 ms/record：`apply_f1_nodelay` 只用于 bulk/multistream/periodic/socks，
  probe/failover 的 TCP 路径不设 `TCP_NODELAY`，且 `write_frame` 是
  header/body 两次写（`main.rs:589-593`）→ Nagle + delayed ACK（~40 ms×2）。
  **不可跨路径对比**。
- **W3/W4 的故障是服务端注入 seam**（`--cease-udp-replies-after 1` /
  `--drop-post-auth-delivery-acks`），验证「failover 机制在公网路径上工作」，
  **不是真实链路丢包/黑洞触发的 failover**。
- **W3 的 `recovery_latency_us` 定义**（`main.rs:4740-4785`）：
  `first_resumed_data_accepted_us − failure_decided_at_us`（本地切换量，39/50/52
  µs）。应用可见的恢复是 `first_resumed_ack_at_us − failure_decided_at_us`
  ≈ **+122 ms**（2 RTT）。
- **socks 可观察面**：`socks-client` 丢弃 `client_connection` 的 Err，无 stderr
  行、不退出；应用连接只看到 EOF/RST（无 SOCKS5 错误回复帧，0x00 已在 CONNECT
  阶段发过）。socks-server 是常驻 accept 循环、无 duration/信号 handler。
  socks server 的 `denied` 计数是内部 AtomicU64，无输出行（容量拒绝只能从连接
  侧观察：greeting `05 00` 后 CONNECT 无回复即被关）。
- **W5 服务端 `--duration 495`**（客户端 480）：`periodic-server` 的 deadline
  从自身启动算，服务端先启动几秒，同设 480 会在末条前到期；交换仍是 480 条 ×
  512 B × 1000 ms，客户端墙钟 479.03 s。
- **W6 不是 NAT 证据**：源端口变更由客户端自己 bind 第二个本地 UDP socket 产生
  （线缆上真实源端口变更、VPS 侧 challenge → validated → promoted），没有
  middlebox 改映射。
- **W8 只是功能 PASS**：2 MiB 公网、0.43 MiB/s 与 6×1 KiB 窗口 @31 ms 自洽；
  不能作为 D078 的 2 GiB 总闸证据（该证据仍只有 loopback 的 2 GiB 正控）。
- **L1a/L1b 的时间口径**：日志的 12.31/12.41 s 从脚本 t0 起算；按 client
  启动算是 12.0 s。**PASS 范围**：kill 落在 TCP replay 阶段。没测 kill 落在
  10 s UDP settle 内——按源码那条路是 `connect_resume` 被拒 → `fresh_udp_handshake_recovery`
  （budget = duration）→ rc=2 约 2×duration，不是 0.0036 s。所以「有界失败」
  应表述为 ≤ ~2×duration。
- **L1b 的 `processes=1` 已查明**：`ps aux | grep -c "[n]eko-cli"` 把远端
  `zsh -c '<整串命令>'` 自身命令行计为 1（那次命令文本含 heredoc 里的二进制路径
  `.../neko-cli` 字面）。隔离重跑（`L1/l1b_recheck.log`，命令文本不含该字面）：
  client 启动后 12.00 s 被 SIGKILL → server rc=2，kill 后 0.0066 s 退出；r1 后
  `pgrep -a neko-cli` 无输出、`pgrep_rc=1`，listener none；r2 重启后双 rc=0
  （0.96 s），同样 `pgrep_rc=1`、0 个进程、监听 none。
- **L1b stderr 说明**：`b1-s.err` 是 `neko: bad TCP data frame`（server 在 TCP
  replay 循环 `read_frame` 下一个 record 时对端已死 → EOF，`main.rs:2751`）；
  若 kill 落在 server 正在 `write_frame` 发 DeliveryAck 的瞬间则是 `TCP response
  send failed`（`main.rs:4699`）——读/写位置竞态，隔离重跑跑到的是后者，两种都是
  rc=2 有界退出。

## 2. 公网 failover 数字（rafa → VPS，RTT ~31 ms）

W3 warm ×3（`--cease-udp-replies-after 1`，count 3 ×16 B，client duration 6）：

| 轮 | readiness_satisfied_us | failure_decided_at_us | new_active_at_us | first_resumed_ack_at_us | recovery_latency_us | udp_confirmed / uncertain / replayed / confirmed |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| r1 | 874245 | 3997217 | 3997247 | 4119895 | 39 | 1 / 2 / 2 / 3 |
| r2 | 884879 | 4008731 | 4008770 | 4131959 | 50 | 1 / 2 / 2 / 3 |
| r3 | 865717 | 3982088 | 3982129 | 4106398 | 52 | 1 / 2 / 2 / 3 |

W4 cold ×3（`--drop-post-auth-delivery-acks` + `--cold-health-failover`）：

| 轮 | failure_decided_at_us | cold_promotion_ready_us | new_active_at_us | first_resumed_ack_at_us | recovery_latency_us | udp_confirmed / uncertain / replayed / confirmed |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| r1 | 9186053 | 9465824 | 9956278 | 10119602 | 770230 | 0 / 3 / 3 / 3 |
| r2 | 9083068 | 9397896 | 9887912 | 10050646 | 804848 | 0 / 3 / 3 / 3 |
| r3 | 9085374 | 9411347 | 9933268 | 10108205 | 847900 | 0 / 3 / 3 / 3 |

顺序约束 `readiness_satisfied <= failure_decided <= new_active <=
first_resumed_ack` 3/3 成立；6 轮均 rc=0 双方、0 duplicate/lost/conflict。
client 墙钟 warm ≈4.1–4.3 s、cold ≈10.3–10.4 s；server warm 7.0 s、cold
13.2–13.4 s。`recovery_latency_us` 定义见 §1.3（不是应用可见恢复时间）。

## 3. 崩溃恢复的判据（reviewer 从 `bfd848b` 源码给出）

- **无跨进程持久化**：`SessionRuntime`（neko-session/src/lib.rs:1389-1420）、
  `SecureSession`（neko-crypto/src/lib.rs:591-596）、`ResumeGuard`
  （:3663-3695，仅 failover_server 握手后建，main.rs:2166）、预认证
  `ListenerAdmission`（preauth.rs:18-21）全在内存；全仓 fs 写入只有 identity
  和 `bulk_udp --ready-file`。⇒ kill -9 后除静态 identity 全部丢失，重启后
  必须新握手，旧密文不可解、旧 resume 因 guard=None 被拒（main.rs:2628-2634）。
  每次握手 ephemeral 新密钥、`NonceManager::new(0)`/`ReplayWindow::new`
  （:598-610）全新 → 同身份重启无 nonce 复用风险。
- **failover-client 失败预算**：
  - 握手阶段服务端已死：20×100 ms×2 ≈ 4 s → rc=2 `UDP handshake timeout` /
    `UDP Noise timeout`（main.rs:3602-3684）。
  - 无 `--automatic-health-failover`：`--duration` 到点 rc=2
    `UDP delivery acknowledgement failed: "UDP delivery acknowledgement timeout"`（:3916）。
  - 有 `--automatic-health-failover`：`tcp_resume_rejected` →
    `fresh_handshake_started` → 双失败 rc=2 `TCP resume failed (...); fresh
    handshake recovery failed: fresh handshake deadline elapsed`（:3530）；墙钟
    ≈ 2×duration（TCP 被拒）～3×duration（SYN 黑洞），cold 再 +3 s，不走
    3 个 1 s 健康窗。
  - 若 server 在 fresh-handshake budget 内同身份/端口重启，client 会
    `fresh_handshake_recovery` 成功并继续。
- **服务端退出边界**：failover-server 到 `start+duration` 才 `failover timeout`
  rc=2（main.rs:2084/3225）；periodic-server 到 duration 无客户端 rc=2、会话中
  客户端消失立刻 rc=2 `periodic Session disconnected; reconnect/resume
  unsupported`、SIGTERM → summary rc=0（periodic.rs:357-360/426/534）；
  socks-server 常驻 accept、无 duration/信号 handler（socks.rs:966-1024）。
- **socks 中途服务端死**：socks-client `let _ = client_connection(...)`
  （socks.rs:1207）丢弃 Err → 无 stderr 行、进程不退出；可观察的是本地应用
  连接 EOF/RST（无 SOCKS5 错误回复帧）、stdout `pump_summary`、新连接 ≈5 s
  （DIAL_TIMEOUT）内被关、重启后新连接成功。

## 4. 对评审 §6 边界的状态更新

| §6 未验证项 | 本次后状态 |
| --- | --- |
| 公网 Internet 路径 | 已补（rafa → VPS 公网 IP，31 ms RTT 基线；W1/W2） |
| NAT / 地址变更 | 部分：线缆源端口变更通过（W6）；**无真实 NAT/CGNAT 重绑** |
| 主机重启 / 进程崩溃恢复 | 已补进程 kill -9（L1a/b/c，loopback，仅 TCP replay 阶段）；**未做整机重启/掉电** |
| >120 s soak | 已补 480 s（loopback L3 + 公网 W5）；**>10 min 需新授权** |
| 并发多连接 | 已补 socks 16 并发 + 第 17 拒绝（loopback L2）；**公网并发未测** |
| `--reliable-udp` × 多记录/长时长 | 已尝试：L4a/L4c（loopback）PASS；**W7 r1 发现真缺陷（§1.1）**，修复前不算闭合 |
| 真实链路丢包/黑洞触发的 failover | 未补（W3/W4 是服务端 seam 注入） |
| D078 的 2 GiB 总闸在 WAN 上 | 未补（仍只有 loopback 的 2 GiB 正控；W8 只有 2 MiB） |
| HY2 对照 | **未做**（本次范围外） |

## 5. 清理确认

- 测试结束（2026-12-22T01:41Z）：VPS 与 rafa 的 `40080–40100` 无 listener、
  无 `neko-cli`/helper 进程；feimo `40080–40100` 无 listener、无 neko-cli 进程
  （`loop-20261222/cleanup-check.txt` @ 09:36:55、`wan-20261222/REPORT.md`）。
- L1b 日志里 `ps aux | grep -c "[n]eko-cli"` 的 `processes=1`（09:36:44）已查明是
  远端 `zsh -c` 命令行自匹配（那串命令的 heredoc 文本含二进制路径）；隔离重跑
  `L1/l1b_recheck.log`（09:54）以 `pgrep -a neko-cli`（`pgrep_rc=1`）与
  `grep -c`=0 确认 r1/r2 后均 0 个进程、无 listener。09:55:20 再次
  `cleanup_check.sh`：无 listener、无 neko-cli/echo_server/driver 进程。
- 证据文件保留在 feimo `/home/tmzn/review/{loop,wan}-20261222/`；VPS
  `/home/ubuntu/neko-wan-20261222/` 与 rafa `/home/rafa/neko-wan-20261222/`
  的 work dir（binary/helpers/identities/logs）留作复现，私钥未入证据包。
