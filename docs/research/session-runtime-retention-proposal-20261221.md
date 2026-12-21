# 提案：长连接下 SessionRuntime 保留量有界化（P1-1）

**状态**：提案 — 不改代码，等 maintainer 决策（D019 / events 保留历史上界）
**日期**：2026-12-21
**来源**：`docs/reviews/independent-prod-readiness-review-01af251-20261221.md` §5 P1-1
**对照提交**：`01af251376e39835d48cdd8b27598e35b25a1f75`

## 1. 问题（实测）

本机 loopback `socks-server` + `socks-client`，双向各 32 MiB，每记录 1 KiB：

```text
t(s)  已发MiB  server_rss(KB)  server_fd  client_rss(KB)  client_fd
0     0        3 252           10         3 180           10
10    6        11 316          10         11 244          10
20    16       23 864          10         23 792          10
34    32       41 492          10         41 420          10
final 32       43 000          10         42 928          10
```

同一轮 `pump_summary`：`records_admitted=32769 records_retired=32769
max_in_flight=6 backpressure_events=17314 elapsed_ms=35114` —— 应用层 pump 的
队列是常数上界，FD 也恒定；线性增长来自 `neko_session::SessionRuntime` 的
会话级保留：

- `received: BTreeMap<(StreamId, u64), Vec<u8>>`（`crates/neko-session/src/lib.rs:1391`）
  —— 每条收到的记录留一份 payload 副本，只在 `terminate`（cancel/close）时清空；
- `events: Vec<RuntimeEvent>`（同上 `:1405`；`event()` 的 `push` 在 `:1919`）
  —— 每条记录追加 3–4 条事件，没有上界；
- `total_bytes` 是生命周期累加器：达到 `limits.max_total_bytes` 后
  `receive` 返回 `TotalLimit`。socks 的 `limits()` 把 `max_total_bytes` 设为
  测量例外值 2 GiB/连接（`crates/neko-cli/src/socks.rs:62`、`:119`），
  `MAX_CONNS=16`（`:52`）。

**后果**：

1. 一条 socks 连接传输到 2 GiB 就 `TotalLimit` 失败退出（连接寿命上限）；
2. 在那之前单连接 RSS 涨到 ~2 GiB（按 32 MiB → 43 MB 外推），16 并发理论上限
   ~32 GiB，对「长期运行的代理」是硬阻断；
3. 与 D075 文档「memory ceilings remain bounded and test-covered」不符：
   现有 `window_budget_fits_declared_ceilings` 只 pin 了队列宽度和 AckGate。

## 2. 为什么评审没有直接修

- `events` 保留历史在 `docs/reviews/dev-i4-bnd-synthesis-20260921.md`
  （第 11、18 行）被明确标为 **D019 / maintainer gate，"no cap chosen"**；
- `received` 的去重语义直接就是 exactly-once 判据
  （`docs/research/exactly-once-current-state.md`）；
- 在拿到决策前由评审者/agent 发明新上限或改 Session 语义，超出授权。

## 3. 必须保持的不变量

1. **exactly-once**：同一 `(stream, offset, len)` 的字节只进入应用层一次；
   重传 / 重复不重复交付。
2. **冲突检测**：同一 offset 不同字节仍被拒绝（`RuntimeError::Conflict`）。
3. **水位只前进不回退**；`delivery_ack` 不得跨缺口（H-R9-075）。
4. **终止后的 lifetime 事实**（`events`、`total_bytes`、`last_activity_ms`、
   `cancelled`）语义不变——大量 session 单测依赖事件条数与序号。
5. **未确认字节不得回收**（否则重传会重复交付）。

## 4. 选项

### A. 确认前缀回收（typed release）

新增运行时 API，由拥有 DeliveryAck 边界的一方在向对端发出 DeliveryAck 之后
把已确认前缀报告给运行时，例如
`SessionRuntime::release_confirmed_prefix(stream, watermark) -> Result<usize, RuntimeError>`：

- 只回收 `received` 中 `offset + len <= watermark` 的条目；
- 重复判定改为「`offset + len <= confirmed_watermark` 即视为已交付」，
  不再比较字节；重复到达时照常重发 DeliveryAck、不交付；
- 冲突检测在该前缀内退化：同一 offset 的伪造记录会被当作重复而不是 Conflict。
  可选的缓解：每条只保留 32 字节摘要（~1/32 payload），换取冲突检测保留；
- 与现有 `confirmed` 水位绑定，**不引入新的数字上限**。

风险：水印以下「不同字节的数据报」由 Conflict 降级为 duplicate；需在规范里写清。

### B. 有界去重窗口（最近 W 字节）+ 水印

`received` 只保留最近 W 字节，更早的条目按水印判定。

- 对固定窗口发送器（socks pump：`PUMP_WINDOW=6`、`PUMP_CHUNK=1024`，
  `crates/neko-cli/src/socks.rs:54-55`）足够；
- 对乱序/多流/可靠 UDP 的大窗口，W 必须 ≥ 重传窗口，否则乱序去重与冲突检测退化；
- 仍然要选一个数字上限 → 走 D019 门。

### C. 拆分「事件流」与「历史」

`events` 现为无界 `Vec` + iterator（`:1536`、`:1974`）。可选：

- C1 调用方 drain：改变「events 是 lifetime fact」的现有测试语义，需逐个改测试；
- C2 带容量环形缓冲 + `dropped_events` 计数（D019 风格 degraded 观测）；
- C3 只保留最近 N 条，`seq` 继续单调。C2/C3 都要 D019 决策。

### D. 只把 socks 的 `max_total_bytes` 改可配置并文档化

不解决内存增长，只是把「2 GiB 失败」变成明示行为。不建议单独采用。

## 5. 建议

1. **A + C2** 作为一次 D019 补充决策，**默认行为不变**（现有测试零改动），
   socks pump 显式开启；
2. 若 maintainer 只接受一项，**先做 C2**：按实测，事件增长与 payload 同阶
   （32 MiB 数据 → +~40 MB RSS，约 1.25×payload）；
3. 在两项落地前，socks 对外只能声明为「有界研究入口」，不能声称长期连接可用。

## 6. 验收（需要的最小证据）

- 单连接 socks loopback 双向 4 GiB（`NEKO_MEASUREMENT=1` 放宽）完成且
  `TotalLimit` 不触发；RSS 在 1 / 2 / 3 GiB 处持平（固定 < 64 MiB）；
- 回收后重放旧 offset：不交付两次、仍回 DeliveryAck（新增单测）；
- 回收后冲突 offset（不同字节）：行为按选定选项断言（Conflict 或 documented duplicate）；
- 现有全部 session 单测不变；`window_budget_fits_declared_ceilings` 不变；
- 计数器：`released_received_entries` / `dropped_events`（名称待定），
  诊断不输出 payload。

## 7. 需要 maintainer 决定

1. 是否允许 `SessionRuntime` 新增「确认前缀回收」API（它改变 exactly-once 的去重判据）；
2. `events` 保留历史上界怎么定，收口 D019 的 "no cap chosen"；
3. socks 侧是否显式开启回收，`SESSION_TOTAL_BYTES=2 GiB` 是否从「连接寿命上限」
   改定位为「总闸」。
