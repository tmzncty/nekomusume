# G11 丢包 / 延迟 / 黑洞下的 failover 实测 — 2026-12-23

**对象**：`main` `4db4177`（Merge PR #34 `fix/reliable-udp-loss-settlement`，D082，tip
`367b4d7`），release 二进制 `neko-cli` sha256
`56b335d4006c0c3de0d1bb2acc95a692b5183ea5f5c03977dfa164fe12a38dfc`（1,862,160 B；
feimo 独立 worktree `/home/tmzn/review/neko-retest-4db4177` 构建）。对照
`3ed0d94`（Merge PR #31；sha256 `dc8f4d5c…`）与 G11 首轮 `a52986c`（Merge PR #26；
sha256 `53b8ea09…`）。client 在 rafa（NAT 后）→ impair-proxy / 确定性 drop relay →
公网 VPS lh-120。

**目的**：给 `docs/reviews/release-v1-gap-list-20261223.md` 的 G11（真实链路丢包 /
黑洞触发的 failover）与 `docs/bench/evidence-gaps-20261222.md` §4 的「真实链路丢包/
黑洞触发的 failover：未补」一行落一份仓库内证据/摘要：3ed0d94 阶段发现 F1/F2/F3
（F4 by-design）→ D082 修复（PR #34 → `4db4177`）→ `4db4177` 复测（F1 5/5、
F2 2 正 + 1 负控、F3 4/4）。

**这不是**：独立安全评审、发布批准、「真实公网自然丢包」的普遍结论、性能声明或
sustained 证据；不改变 `docs/status.md` 的 `reachability` / `production` blocked
状态，也不改变任何 release flag。实验在 `docs/standing-vps-lab-authorization.md`
边界内（单轮 ≤10 min、端口 40092–40095；未碰 40096/soak）；未改防火墙/路由/qdisc/
隧道/既有服务。

**一句话**：D082 修复在 `4db4177` 上经 WAN 复测：F1（延迟 50±50 / 100±100 ms、20%
丢包 × 3 seeds）**5/5 PASS**、F2（丢两个 Carrier packet ACK / 30% s2c 丢包）**2 正
PASS + 非 AHF 负控按预期 rc=2**、F3（AHF × reliable-udp：suppress / drop-from-3 /
blackout / 无丢包基线）**4/4 PASS**，全部 rc 0/0、classification A、lost/dup 0。
**但**：丢包/延迟/黑洞是 rafa 本机 impair-proxy / drop relay **注入**的（公网段只是
rafa→VPS 的真实路径），**不是公网自然丢包**；每形态 n=1；**F4 形状退化仍未修**
（AHF × reliable-udp 无丢包基线照样在 3×1 s health 窗口到点 failover 到 TCP）；
`udp_noise_response_ignored` 在 12/12 轮里出现 0 次（该形态由 probe 测试覆盖）。

## 身份与主机

| 项 | 值 |
| --- | --- |
| 修复提交 | `4db4177`（Merge PR #34；tip `367b4d7`；含 D082） |
| 修复二进制 | `neko-cli` release，SHA-256 `56b335d4006c0c3de0d1bb2acc95a692b5183ea5f5c03977dfa164fe12a38dfc`（1,862,160 B） |
| 对照提交 | `3ed0d94`（Merge PR #31），二进制 SHA-256 `dc8f4d5cc8d9d6bc650e9e22771048c0baf9b81bf61ee581f2a07ffa0bf51079`（1,850,288 B） |
| G11 首轮 | `a52986c`（Merge PR #26），二进制 SHA-256 `53b8ea090329053cb8b6ef4bc03b3c9cd35f253b61a2ab1a2246f5263bf3be9e` |
| server | VPS lh-120 `120.53.108.179`：`--udp-bind 0.0.0.0:40093`，`--tcp-bind 127.0.0.1:40095`（经 rafa `ssh -L 127.0.0.1:40094 → VPS 127.0.0.1:40095` 到达；TCP 只绑回环，避开公网扫描） |
| client | rafa（NAT 后）：`--addr 127.0.0.1 --udp-port 40092 --tcp-port 40094`；`127.0.0.1:40092` = impair-proxy 或 python `drop_relay.py` → `120.53.108.179:40093` |
| 注入工具 | `impair-proxy` SHA-256 `452af5fbfae448537415ab3939038a86d317cdea0f543aff41d3c5bb2bad9372`（`tools/impair-proxy` release，含 `--upstream-bind`；loss / delay+jitter / c2s+s2c blackout）；确定性 relay = `drop_relay.py`（s2c ordinal 列表或 ≥N 丢弃） |
| 固定参数 | `--count 16 --bytes 1170`（18720 B）`--reliable-udp --diagnostic`；client `--duration 8`；server `--duration 20`（F1/F2）/ `25`（F3） |
| 原始证据 | feimo `/home/tmzn/review/nat-20261223/`：`g11/`（`REPORT.md` sha256 `ba0bcc7f…`）、`retest-3ed0d94/`（`REPORT.md` `5fe4dc5d…`）、`retest-4db4177/`（`REPORT.md` `b271ae59…`、`run4db.log` `de9a557f…`、`rafa/logs/`、`vps/logs/`、`run.sh`/`srv.sh`/`cli.sh`/`drop_relay.py`/`summarize.py`） |
| 日期 | 2026-12-23（G11 首轮、retest-3ed0d94、D082 合入）；`4db4177` 复测 2026-12-23 23:55 – 2026-12-24 00:03 +08:00 |

## 结果总表（`4db4177` 复测，12 轮）

| 轮（tag） | 形态 | 注入 | rc c/s | mode | class | udp_confirm | uncertain | replayed | lost | dup |
|---|---|---|---|---|---|---|---|---|---|---|
| f1_delay50 | F1 延迟 | c2s/s2c delay 50 + jitter 50 | 0/0 | controlled_udp_stop | A | 2 | 14 | 14 | 0 | 0 |
| f1_delay | F1 延迟 | c2s/s2c delay 100 + jitter 100 | 0/0 | controlled_udp_stop | A | 2 | 14 | 14 | 0 | 0 |
| f1_loss20s11 | F1 丢包 20% | c2s/s2c loss 0.2, seed 11 | 0/0 | controlled_udp_stop | A | 2 | 14 | 14 | 0 | 0 |
| f1_loss20s7 | F1 丢包 20% | c2s/s2c loss 0.2, seed 7 | 0/0 | controlled_udp_stop | A | 2 | 14 | 14 | 0 | 0 |
| f1_loss20s12 | F1 丢包 20% | c2s/s2c loss 0.2, seed 12 | 0/0 | controlled_udp_stop | A | 2 | 14 | 14 | 0 | 0 |
| f2_drop24 | F2 确定性丢 | drop relay：s2c ordinal 2,4（两个 Carrier packet ACK） | 0/0 | controlled_udp_stop | A | 2 | 14 | 14 | 0 | 0 |
| f2_loss30 | F2 丢包 30% | s2c loss 0.3, seed 7 | 0/0 | controlled_udp_stop | A | 2 | 14 | 14 | 0 | 0 |
| f2_suppress | F2 负控（非 AHF） | server `--suppress-r9-ack` | **2/2** | — | — | — | — | — | — | — |
| f3_suppress_ahf | F3 | server `--suppress-r9-ack` + client `--automatic-health-failover` | 0/0 | automatic_health_failure | A | 2 | 14 | 14 | 0 | 0 |
| f3_dropfrom3_ahf | F3 变体 | 同上 + relay 丢 s2c ≥3 | 0/0 | automatic_health_failure | A | 1 | 15 | 15 | 0 | 0 |
| f3_baseline_ahf | F3 基线（F4 by-design） | client `--automatic-health-failover`，无丢包 | 0/0 | automatic_health_failure | A | 2 | 14 | 14 | 0 | 0 |
| f3_blackout_ahf | F3 blackout | 同上 + blackout 150–1600 ms 双向 | 0/0 | automatic_health_failure | A | 2 | 14 | 14 | 0 | 0 |

所有 rc=0 轮：`failover_client_ok session=7001 count=16 application_bytes_total=18720`、
`failover_server_ok session=7001 records=16 application_bytes_total=18720`、
`lost/duplicate/conflicting = 0`、`classification A`；`udp_preauth_input_budget_exhausted`
与 `udp_preprogress_expired` **12/12 轮均为 0**。

## 1. 3ed0d94 阶段：G11 发现（D082 之前）

首轮在 `a52986c`（binary `53b8ea09…`，拓扑同上），复测在 `3ed0d94`（binary
`dc8f4d5c…`，同一 impair-proxy、同一拓扑）。两轮结论一致。

### 1.1 首轮（`a52986c`）总表（节选）

| case | client 额外 flags | impair-proxy 注入 | rc c/s | 结果 |
|---|---|---|---|---|
| base | — | 无 | 0/0 | 16 records，2 UDP + 14 TCP replay（controlled_udp_stop） |
| loss20 (seed 7) | — | c2s 20% / s2c 20% | 0/0 | OK；hello 重发 1 次 |
| loss20s11 | — | 同上 seed 11 | **2/2** | client `UDP Noise timeout`；server `udp_preauth_input_budget_exhausted … released=true` |
| loss20s12 | — | 同上 seed 12 | 0/0 | OK |
| loss30 (seed 7) | — | 30% / 30% | **2/2** | 两条 delivery ack 都到、carrier packet-ACK 丢了 → `r9_udp_settlement_incomplete` |
| delay | — | 100 ms + 0–100 jitter 双向 | **2/2** | 4× hello → `UDP authentication failed`；server `udp_preauth_input_budget_exhausted` (6 B, released) |
| baseahf | `--automatic-health-failover` | 无 | 0/0 | warm failover；decided 14.050 s；2/14/14/16 |
| loss20ahf | `--automatic-health-failover` | 20% / 20% | 0/0 | warm failover；decided 14.017 s；0/16/16/16 |
| bhwarm / bhwarm2 / bhwarm3 | `--automatic-health-failover` | s2c blackout（未命中或只丢 1 个重传） | 0/0 | 与 baseahf 相同（等价无丢包基线） |
| bhcold | `--automatic-health-failover --cold-health-failover` | s2c blackout 1500–9000（未命中） | 0/0 | cold failover；decided 13.087 s → new_active 13.683 s（596 ms） |
| bh250warm | `--automatic-health-failover` | 双向 blackout 250–15000 | **2/2** | 黑洞把握手杀掉：client `UDP Noise timeout`；server `udp_preprogress_expired`（预期：黑洞在握手前） |
| bhtrelwarm | AHF warm + `--test-first-data-delay-ms 1500` | 双向 blackout 600–15000 | **2/2** | client `r9 reliable-UDP settlement incomplete`；没进入 health/failover（F3） |
| bhtwarm | AHF warm（**no-reliable**）+ `--test-first-data-delay-ms 1500` | 同上 | 0/0 | ack deadline → TCP resume rejected → fresh handshake 恢复 1 条 → warm failover；decided 18.725 s；1/15/15/16 |
| bhtcold | AHF cold（**no-reliable**）+ 同上 | 同上 | 0/0 | cold → TCP resume rejected → fresh handshake → replay 15；decided 14.606 s → 15.653 s（1046 ms）；1/15/15/16 |

> 不要误读 rc=0 行：AHF 成功轮里 `loss20ahf` 是 `--reliable-udp` 的（carrier ACK 到了、
> `in_flight` 归零）；`bhtwarm` / `bhtcold` 是**去掉 `--reliable-udp`** 才成功的。
> 真黑洞下的 AHF + reliable-udp 是 rc=2（`bhtrelwarm`，F3）。

### 1.2 3ed0d94 复测（F1 仍复现）

| case | 注入 | rc c/s | client stderr | server budget_exhausted | server preprogress_expired | 结果 |
|---|---|---|---|---|---|---|
| loss20s11 | `--c2s-loss 0.2 --s2c-loss 0.2 --seed 11` | **2/2** | `neko: UDP Noise timeout` | **1**（released=true） | 0 | F1 仍复现 |
| delay（100±100） | delay 100 + jitter 100 双向 | **2/2** | `neko: UDP authentication failed` | **1** | 0 | F1 仍复现（hello_sent=4） |
| delay50（50±50） | delay 50 + jitter 50 双向 | **2/2** | `neko: UDP authentication failed` | 0 | **1** | 另一路径：`udp_preprogress_expired`（secure_retired / resume_guard_retired），hello_sent=2 |
| loss20s12 | 20%/20% seed 12 | 0/0 | — | 0 | 0 | PASS，acc 2/14/14/16 |
| loss20s7 | 20%/20% seed 7 | 0/0 | — | 0 | 0 | PASS，acc 2/14/14/16 |

同一轮的 NAT r2–r6（陌生人 TCP @40087）复测 5/5 通过，见
`docs/bench/nat-20261223.md` §6。

### 1.3 裁定（reviewer，2026-12-23）

- **F1 = 缺陷（blocker 级，对「丢包/延迟下 failover 可用」的宣称）**：客户端 100 ms
  重试把 4 包 pre-auth 票据（`PreauthLimits::default()`：4 输入包 / 8192 B）在
  握手期打穿；20% 丢包（seed 11）或 100–400 ms RTT 就能让 UDP 握手失败。
- **F2 = 缺陷（reliable-udp opt-in 路径 P1）**：settlement 循环只有等待、没有 PTO
  重传，Carrier packet ACK 丢一个就到点 `r9 reliable-UDP settlement incomplete`
  （rc=2）。
- **F3 = 缺陷（reliable-udp opt-in 路径 P1）**：AHF + reliable-udp 遇真黑洞在
  settlement 处 fail，没走到 health/failover（无 `udp_health_event` /
  `failover_timing`）。
- **F4 = by-design，但形状退化**：AHF × reliable-udp 的无丢包基线（`baseahf`）同样
  在 3×1 s health 窗口到点 failover 到 TCP（health 窗口的 permitted-progress 只认
  `records[1]` 的 DeliveryAck，而它早于窗口到达）。「AHF × reliable-udp 目前不是
  能用的组合」——本轮 D082 **不动 F4**。

### 1.4 delay50 根因纠正

之前有一版推断把 `delay50` 归为「服务端 pending 票据的 1000 ms idle 耗尽」。`3ed0d94`
复测与 D082 的根因分析把口径**纠正**为：

- 客户端 Noise 接收循环对 `recv_from` 只判 `peer == target`，**不校验帧**——把收到的
  第一个数据报直接当作 Noise response 交给 `InitiatorHandshake::finish(self)`；
  `finish` 消费 `self`，失败不可重试。
- 抖动下，第一次 hello 的 selection 到达后客户端进入 Noise 阶段；服务端对重复 hello
  回的是**缓存的同一 selection 字节**，它在 Noise 阶段到达时被当成 Noise response →
  `finish` 失败 → 直接 `fail("UDP authentication failed")`；真正的 Noise response 随后
  到达时已无 initiator 状态可用。
- 证据：`3ed0d94` 的 delay50 失败文本是 `UDP authentication failed`（不是
  `UDP Noise timeout`，也没有 `budget_exhausted`）；服务端 `udp_preprogress_expired=1`
  是**结果**（客户端已死、不再发 hello，票据随后过期），不是起因。

D082 的修复（F1）：Noise 接收循环先过滤（与已接受 selection 字节相同的迟到重发直接
跳过；其它帧交 `try_finish`，snow 0.10 在 `read_message` 失败时恢复 symmetric-state
checkpoint，被拒帧不终结 initiator 状态），并把客户端重试改为 450 ms 常数、两阶段
共享 4000 ms deadline；服务端给 UDP 面 12/12 的 per-carrier pre-auth 档案
（`PreauthLimits::UDP_RETRY` / `PreauthCarrierProfile::UDP`，idle 2000 ms）。

## 2. D082 修复（PR #34 → `4db4177`）

- 决策：`docs/decisions.md` **D082**（+ ADR amendment `docs/adr/m1-g0-preauth-resource-budget.md`、
  spec 注记 `docs/specs/nekomusume-v1.md` §9.2、`docs/status.md` RSEC-001 更正）。
- 改动：`crates/neko-cli/src/main.rs`（`udp_client_handshake` 共用 helper 450 ms /
  4000 ms、Noise 预过滤、`r9_udp_fire_pto` 共用、settlement PTO clamp、F3 仅 AHF 的
  未确认 reliable-owned 记录降级）、`crates/neko-cli/src/preauth.rs`（UDP carrier
  profile 接入 `admit_carrier(CarrierKind::Udp, …)`）、`crates/neko-crypto/src/lib.rs`
  （`try_finish`、`PreauthLimits::UDP_RETRY` 12/12、`PreauthCarrierProfile::UDP`
  idle 2000 / lifetime 5000 / per-source 12、`admit_state_with_profile`）、
  `crates/neko-cli/tests/probe.rs`（7 条新进程测试 + 既有 B2/过期回归改断言）。
- 单测/探针（同 PR）：crypto `try_finish_rejects_foreign_frame_and_keeps_state_reusable`、
  `udp_retry_profile_packet_ceilings_and_unchanged_defaults`、
  `udp_carrier_profile_idle_source_ceiling_and_ceiling_validation`；preauth
  `udp_carrier_profile_packet_ceilings_and_tcp_default`、
  `udp_same_source_replay_is_charged_and_terminalized_after_twelve`；probe
  `reliable_udp_handshake_survives_loopback_delay` / `…_deterministic_response_drops` /
  `…_lossy_loopback`、`reliable_udp_settlement_pto_recovers_lost_carrier_packet_acks`、
  `reliable_udp_incomplete_settlement_fails_over_under_ahf`、
  `reliable_udp_incomplete_settlement_retains_unconfirmed_reliable_record_under_ahf`、
  `reliable_udp_handshake_ignores_late_selection_and_garbage_in_noise_phase`；B2 正控
  `reliable_udp_initial_record_reorder_over_preauth_budget_stays_alive` 改为第 12 个
  仍收、第 13 个才 `udp_preauth_input_budget_exhausted`；两个 pre-progress 过期回归
  显式 `--test-udp-preauth-idle-ms 1000`。
- 负控（`3ed0d94` + 新测试代码）：`delay` / `drop2` / `ahf` / `ackdrop` 4 条 FAIL；
  loss20 seed 5 FAIL（`UDP Noise timeout`）。
- 提交后 review nits 在 PR #35 修掉（main.rs doc「ten flights」、D082 排序、行号）。

## 3. `4db4177` 复测（2026-12-23 23:55 – 2026-12-24 00:03 +08:00）

拓扑、参数同上。每轮 `--reliable-udp`、`--count 16 --bytes 1170`、client `--duration 8`；
F1/F2 server `--duration 20`，F3 server `--duration 25`。`run4db.log` 有 14 条轮次头（12 个 tag；`f2_loss30` 跑了两遍、
`f3_blackout_ahf` 跑了两个窗口），总表按 `REPORT.md` §1 的 12 个不同 tag 汇总。

### 3.1 F1（延迟 / 20% 丢包 × 3 seeds）— 5/5 PASS

- **delay50**（50±50 ms 双向）：rc 0/0；`udp_hello_sent=1`、`udp_retained_input_charged=1`、
  `udp_preprogress_expired=0`、`udp_preauth_input_budget_exhausted=0`；proxy c2s 实测
  延迟 63.7–97.2 ms；`r9_udp_packet_ack_outcomes applied=2 remaining_in_flight=0`、
  `r9_udp_in_flight_settled`；classification A。
- **delay**（100±100 ms 双向）：同上，rc 0/0；c2s 实测 127.5–194.0 ms；hello_sent=1。
- **loss20 seed 11**：rc 0/0；server `udp_selection_retried=1`、`udp_noise_response_retried=2`、
  `udp_retained_input_charged=4`、`udp_record_rejected=1`；client `udp_hello_sent=2`、
  `r9_udp_pto_fired=1`、`r9_udp_retransmit_sent=1`、`applied=1 remaining=0`、settled。
- **loss20 seed 7**：rc 0/0；server `udp_selection_retried=1`、`udp_retained_input_charged=2`、
  `udp_record_rejected=1`；client `udp_hello_sent=2`、`pto=1`、`retransmit=1`、settled。
- **loss20 seed 12**：rc 0/0；实际丢包只有 s2c 1 个 + c2s 1 个，未触发 PTO；
  `udp_hello_sent=1`、`applied=2 remaining=0`、settled；classification A。
- 对照 `3ed0d94`（同拓扑）：delay50 / delay `UDP authentication failed`，seed 11
  `UDP Noise timeout`；本轮 5/5 通过。

### 3.2 F2（settlement PTO）— 2 正 PASS + 非 AHF 负控 rc=2（按预期）

**f2_drop24**（确定性丢 s2c ordinal 2,4 = 两个 Carrier packet ACK）— PASS：

- relay 证据：`0:6:fw,1:48:fw,2:64:DROP,3:86:fw,4:66:DROP,5:86:fw,…`（2/4 = 64/66 B 的
  Carrier packet ACK 被丢；3/5 = 86 B 的 Session DeliveryAck 送达）。
- rc 0/0、classification A；`failover_client_ok … count=16 application_bytes_total=18720`、
  `failover_server_ok … records=16`；accounting 2/14/14/16，lost 0。
- 事件顺序：`r9_udp_pto_fired` #1（`deadline_us=1000014 fired_at_us=1001451 pto_count=1`）
  → `r9_udp_pto_fired` #2（`deadline_us=2000014 fired_at_us=2001450 pto_count=2`）→
  `r9_udp_retransmit_sent` ×2（`packet_number 3/4, original_packet_number 0/1`）→
  `udp_post_handshake_ignored reason=accepted_empty_logical_ack` →
  `r9_udp_packet_ack_outcomes applied=2 rejected=0 remaining_in_flight=0` →
  `r9_udp_in_flight_settled remaining_in_flight=0`。
  即：**PTO 在最后一个 DeliveryAck 之后由 settlement 循环触发并重传**，之后 applied=2 /
  in_flight=0 结算完成（与 probe 断言一致）。
- 备注：本轮 client 第一条 UDP record 是 record[1]（offset 1170），server 以
  `udp_record_rejected reason=Protocol expected=0` 拒绝，PTO 重传后恢复——既有乱序行为
  （`3ed0d94` 同样出现），不是 D082 引入。

**f2_loss30**（30% s2c 丢包，seed 7）— PASS：proxy s2c recv 13 / sent 9 / drop 4
（30.8%）；rc 0/0、classification A；`r9_udp_pto_fired=1`、`r9_udp_retransmit_sent=2`、
`applied=2 remaining=0`、settled；accounting 2/14/14/16，lost 0；server
`udp_selection_retried=1`；client `udp_hello_sent=2`。

**f2_suppress**（负控：server `--suppress-r9-ack`，非 AHF）— 按预期 rc=2：

- client rc=**2**，stderr `neko: r9 reliable-UDP settlement incomplete`；server rc=2
  `neko: failover timeout`。
- 事件：`r9_udp_delivery_ack_validated=2`、`r9_udp_pto_fired=3`、`r9_udp_retransmit_sent=3`、
  `r9_udp_packet_ack_outcomes applied=0 rejected=0 remaining_in_flight=5`、
  `r9_udp_settlement_incomplete remaining_in_flight=5`；无 classification（fail-closed，
  未走 health/failover）。
- 即 D082 F3 的「**非 AHF 下结算未完成仍是终态 fail**」按预期。

### 3.3 F3（AHF × reliable-udp）— 4/4 PASS（含 F4 by-design 基线）

**f3_suppress_ahf**（`--suppress-r9-ack` + `--automatic-health-failover`）— PASS：rc 0/0；
`failover_mode=automatic_health_failure controlled_udp_stop=false`；classification A；
accounting 2/14/14/16，lost 0，dup 0。`r9_udp_settlement_incomplete remaining_in_flight=6`
（不再 terminal）；`pto=3`、`retransmit=4`；`udp_health_event=3`（unknown → degraded →
failed，`cause=authenticated_delivery_ack_timeout`）、`udp_health_failed threshold=3`、
`tcp_warm_readiness=3`、`failover_timing fallback_class="warm"
promotion_gate="warm_authenticated_resume"`；replay `tcp_delivery_ack_validated` 14 条
（offset 2340…17550 = records 2..15，UDP 已逻辑确认的 record 0/1 不重放）；server
`tcp_delivery_ack_sent=14`、`tcp_readiness_response=3`、`records=16`。

**f3_dropfrom3_ahf**（suppress + relay 丢 s2c ≥3）— PASS：relay
`0:6:fw,1:48:fw,2:86:fw,3:86:DROP,…`（record 0 的 DeliveryAck 送达，ordinal 3 起全丢）；
rc 0/0；classification A；`udp_confirmed=1 uncertain=15 replayed=15 confirmed=16 lost=0`；
`r9_udp_ack_deadline_elapsed session_outstanding=1` → `r9_udp_settlement_incomplete
remaining_in_flight=4`；health 3 → warm（`warm_authenticated_resume`）；replay 15 条
（offset 1170…17550：record 1 的未确认 reliable-owned 记录 + records 2..15，去重后每条
只重放一次）；server `tcp_delivery_ack_sent=15`、`records=16`。

**f3_baseline_ahf**（无丢包基线）— 仍到点 failover（**F4 by-design，不是 D082 回归**）：
rc 0/0、classification A、accounting 2/14/14/16、lost 0。UDP 侧本身成功
（`r9_udp_packet_ack_applied=2`、`applied=2 remaining=0`、`r9_udp_in_flight_settled`，无
`settlement_incomplete`）；但 AHF 的 3×1 s health 窗口仍到点 failed → warm failover →
14 条 ordinary uncertain 走 TCP replay。本轮另有 1 次 `udp_record_rejected`（record 1
先到）→ `pto=1 retransmit=1` 后 settle（同一既有乱序行为）。

**f3_blackout_ahf**（双向 blackout 150–1600 ms）— PASS：proxy c2s recv 9 / sent 5 /
**drop 4**（blackout 内 4 个 hello 重发被丢）、s2c 0 drop；client `udp_hello_sent=5`
（第 5 个 hello 通过 blackout）→ 握手完成 → `udp_retained_input_charged=1`；rc 0/0、
classification A；`applied=2 remaining=0`、`r9_udp_in_flight_settled`；随后 AHF 仍到点
failover（health 3、`failover_timing warm`、`tcp_warm_readiness=3`、replay 14 条、
lost 0）。

> 方法学注记：先跑过一轮 600–2600 ms（2 s）的 blackout，但该轮 proxy 统计为
> c2s 6/6/0、s2c 8/8/0（**窗口没命中任何握手数据报**，hello_sent=1，等价无丢包基线），
> 故总表只记 150–1600 ms 那轮。blackout 是否命中取决于客户端与窗口的时序（G11 首轮
> 观察 5 同）。

### 3.4 事件计数（client 侧，`(s)` = server 侧）

| round | hello_sent | selection_retried(s) | retained_input_charged(s) | budget_exhausted(s) | preprogress_expired(s) | noise_ignored | pto_fired | retransmit_sent | settlement_incomplete | in_flight_settled | udp_health_event | tcp_delivery_ack_validated | post_handshake_ignored |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| f1_delay50 | 1 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 14 | 0 |
| f1_delay | 1 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 14 | 0 |
| f1_loss20s11 | 2 | 1 | 4 | 0 | 0 | 0 | 1 | 1 | 0 | 1 | 0 | 14 | 0 |
| f1_loss20s7 | 2 | 1 | 2 | 0 | 0 | 0 | 1 | 1 | 0 | 1 | 0 | 14 | 0 |
| f1_loss20s12 | 1 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 0 | 14 | 0 |
| f2_drop24 | 5* | 0 | 2 | 0 | 0 | 0 | 2 | 3 | 0 | 1 | 0 | 14 | 1 |
| f2_loss30 | 2 | 1 | 1 | 0 | 0 | 0 | 1 | 2 | 0 | 1 | 0 | 14 | 1 |
| f2_suppress | 1 | 0 | 2 | 0 | 0 | 0 | 3 | 3 | 1 | 0 | 0 | 0 | 2 |
| f3_suppress_ahf | 1 | 0 | 1 | 0 | 0 | 0 | 3 | 4 | 1 | 0 | 3 | 14 | 5 |
| f3_dropfrom3_ahf | 5* | 0 | 1 | 0 | 0 | 0 | 3 | 2 | 1 | 0 | 3 | 15 | 0 |
| f3_baseline_ahf | 1 | 0 | 2 | 0 | 0 | 0 | 1 | 1 | 0 | 1 | 3 | 14 | 2 |
| f3_blackout_ahf | 5 | 0 | 1 | 0 | 0 | 0 | 0 | 0 | 0 | 1 | 3 | 14 | 2 |

- `\*` f2_drop24 / f3_dropfrom3_ahf 的 `udp_hello_sent=5` 是 **relay 启动延迟**：rafa 上
  `python3` 冷启动 ~2.1 s，client 在 relay 绑定前已按 450 ms 重发 hello（第 5 个才被
  转发）；这本身踩在 F1 重试路径上，不影响结论。
- 4 个 F3 轮各有 `failover_timing=1`、`tcp_warm_readiness=3`（表未列）。
- `udp_noise_response_ignored` **12/12 轮 = 0**：本轮没有「迟到 selection 落进 Noise
  接收循环」的实例；该路径的回归由 probe 测试
  `reliable_udp_handshake_ignores_late_selection_and_garbage_in_noise_phase`（以及
  crypto 单测 `try_finish_rejects_foreign_frame_and_keeps_state_reusable`）覆盖。
- 每轮 `r9_udp_packet_ack_outcomes` 与 `r9_udp_in_flight_settled` 的
  `remaining_in_flight` 均为 0（`f2_suppress` / `f3_suppress_ahf` / `f3_dropfrom3_ahf`
  的 `settlement_incomplete` 轮除外）。

**proxy / relay 实际丢包**（数据来自 `rafa/logs/<tag>-proxy.json` 与 relay 的 `<tag>-relay.out`）：

| 轮 | c2s recv/sent/drop | s2c recv/sent/drop | 备注 |
|---|---|---|---|
| f1_delay50 | 5/5/0 | 6/6/0 | c2s 实测延迟 63.7–97.2 ms（=50+U[0,50]） |
| f1_delay | 5/5/0 | 6/6/0 | c2s 实测 127.5–194.0 ms（=100+U[0,100]） |
| f1_loss20s11 | 9/9/0 | 11/7/**4** | seed 11 |
| f1_loss20s7 | 7/7/0 | 9/7/**2** | seed 7 |
| f1_loss20s12 | 6/5/**1** | 8/7/**1** | seed 12 |
| f2_drop24 | relay c2s=12 | s2c seen=18, fw=16, **drop=2** | ordinal 2/4 = Carrier packet ACK（64/66 B） |
| f2_loss30 | 8/8/0 | 13/9/**4** | = 30.8% s2c |
| f2_suppress | 7/7/0 | 6/6/0 | 无丢包；server 未发 packet ACK |
| f3_suppress_ahf | 9/9/0 | 9/9/0 | 无丢包 |
| f3_dropfrom3_ahf | relay c2s=7 | seen=7, fw=3, **drop=4** | ordinal ≥3 全丢 |
| f3_baseline_ahf | 6/6/0 | 8/8/0 | 无丢包 |
| f3_blackout_ahf | 9/5/**4** | 8/8/0 | blackout 150–1600 ms 内 4 个 hello 被丢（server 没收到 → 无 s2c 可丢） |

### 3.5 与 `3ed0d94` 的对照（同拓扑、不同二进制）

| 形态 | `3ed0d94`（`dc8f4d5c…`） | `4db4177`（`56b335d4…`） |
|---|---|---|
| delay50（50±50 ms 双向） | 握手失败 `UDP authentication failed`（迟到 selection 被当 Noise response） | rc 0/0、`udp_preprogress_expired=0`、settle OK |
| delay（100±100 ms 双向） | 握手失败 / 票耗尽 | rc 0/0、`udp_preprogress_expired=0` |
| loss20 seed 11 | rc=2 `UDP Noise timeout` | rc 0/0、PTO 1 / retransmit 1、settle OK |
| loss20 seed 7 / 12 | PASS | PASS（复现一致） |
| settlement PTO（丢 Carrier ACK） | 无 settlement PTO → `r9_udp_settlement_incomplete` fail | PTO 重传后 `applied=2 remaining_in_flight=0`、rc 0/0 |
| AHF × 结算未完成 | 直接 terminal fail（AHF 下也 fail） | `udp_health_event` ×3 → warm promotion → TCP replay → rc 0/0、classification A、lost 0 |
| 非 AHF × 结算未完成（负控） | `r9 reliable-UDP settlement incomplete` rc=2 | **仍 rc=2**（fail-closed 不变） |

## 4. 边界与未闭环

- **注入而非自然丢包**：丢包 / 延迟 / 黑洞由 rafa 本机的 impair-proxy 或 python
  `drop_relay.py` 注入；只有 rafa（NAT 后）→ VPS 这段公网路径是真实的（~32 ms 基线，
  proxy c2s 实测 0.002–0.044 ms 为本地段，端到端延迟由 server 日志时间反映）。
  **不能把本文说成「公网自然丢包」的实测**；它是「有界有损中继上的 WAN 形状」。
- **每形态 n=1**（loss20 是 3 个 seed 各 n=1）；不做统计、置信度或「k/5 次」类宣称。
- **F4 未修（by-design，形状退化仍在）**：AHF × reliable-udp 的无丢包基线照样在
  3×1 s health 窗口到点 failover 到 TCP（§3.3 `f3_baseline_ahf`）。「丢包触发 failover
  更早」在本 shape 里未观测到；丢包只把 udp_confirmed 从 2 变成 0/1。
- **`udp_noise_response_ignored` 12/12 轮 = 0**：这是「客户端的 `try_finish` 重试与
  过滤路径在 WAN 上被走到」的**未覆盖**项；由 probe 进程测试
  `reliable_udp_handshake_ignores_late_selection_and_garbage_in_noise_phase` 覆盖
  （单测不是 WAN 证据）。
- **NAT 重绑定不在本文范围**：见 `docs/bench/nat-20261223.md` §4（真实 NAT 未触发
  映射变更；回环模拟给出静默丢弃形态）。本轮 client 仍在 rafa 的 NAT 后，但不含
  stranger / 黑洞窗口等 NAT 专项序列（NAT r2–r6 的 5/5 见 `retest-3ed0d94` 与
  `docs/bench/nat-20261223.md` §6，PR #31 之后）。
- **未测**：IPv6（见 `docs/bench/ipv6-20261223.md`）、delay+loss 复合、丢包下的
  `--test-udp-preauth-idle-ms` 变体（probe 单测覆盖）、`multistream` / `periodic` /
  `socks` 面上的 UDP 档案行为（D082 profile 在 `admit_carrier(CarrierKind::Udp)` 统一
  生效，本轮只在 `failover` 命令上验证）。
- **不同二进制对照**：`3ed0d94` 与 `4db4177` 各自构建，不是同二进制 A/B；G11 首轮是
  更早的 `a52986c`（`53b8ea09…`）。所有结论是「同一拓扑、不同树」的对照。
- **blackout 窗口**：2 s 窗口那轮未命中（proxy 0 丢包），1.45 s 窗口那轮命中 4 个
  hello；blackout 命中取决于时序，不能保证每次构造成功。
- **sustained 不在本文范围**：G5 的 72 h soak 另见 `docs/standing-vps-lab-authorization.md`
  §9 与 `docs/status.md`。

## 5. 不能宣称的

- 不宣称「公网自然丢包 / 自然黑洞下 failover 已验证」——本文是注入（§4）。
- 不宣称 sustained / 72 h 结果（G5 另计）。
- 不宣称 F4 已修，也不宣称「AHF × reliable-udp 已是可用组合」（基线仍到点 failover）。
- 不宣称 IPv6、NAT66 或 NAT 重绑定（见 `docs/bench/ipv6-20261223.md`、
  `docs/bench/nat-20261223.md`）。
- 不把 `failover` 命令上的 5/5 扩张到其他 UDP 面（`server --transport udp`、
  `endpoint-rebind-server` 的 UDP 档案只有单测）。
- 不宣称性能 / 带宽 / 延迟数字；不宣称普遍可达性。
- 不是独立安全评审，不是发布批准；不改变任何 release flag 或 `reachability` /
  `production` blocked 状态。

## 6. 清理确认

- 收拾（00:07–00:09 +08:00）：rafa 与 VPS 的 `/home/*/neko-retest-4db4177` 已删；rafa 上
  impair-proxy / drop_relay / 40094 隧道已停（40092–40095 无监听）；VPS 40093/40095 无
  监听；两侧 soak 40096 进程仍在（VPS pid 4183323；rafa pid 3073017）。
- 另：VPS 的 40096 上有大量来自 `185.91.69.113` 的 TCP CLOSE-WAIT（外网扫描），与本次
  复测无关，未处理。
- 证据保留在 feimo `/home/tmzn/review/nat-20261223/`（`g11/`、`retest-3ed0d94/`、
  `retest-4db4177/`）；私钥未入证据包。未改任何防火墙 / 路由 / qdisc / 隧道 / 既有服务。
