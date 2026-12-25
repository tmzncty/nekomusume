# Nekomusume v1 发布门禁剩余缺口清单 — 2026-12-23

**性质**：缺口清单 / 对齐材料，不是发布批准，不是安全审计，不改变任何 governance flag。
**依据树**：`a52986c`（`main`，`#26` 已并入）。
**状态更新**：2026-12-23 晚（`main` `65070bf`）见 §5；§1 表内相关行的状态/证据列已就地追加「→ …（§5）」注记，其余原文（含行号，均按 `a52986c`）未删。
**basis**：`docs/spec/m5-release-readiness-gate.md`、`docs/status.md`、
`docs/reviews/independent-prod-readiness-review-01af251-20261221.md`、
`docs/bench/evidence-gaps-20261222.md`、`docs/decisions.md`（D078/D079）。

本文件里的每一行都是「当下仓库或实机里有什么/没什么」的事实陈述；行号按
`a52986c`。凡写「release blocker?」的判定都引用 `m5-release-readiness-gate.md`
的原文条件（下文简称「gate」），不自行发明条件。

---

## 0. 一句话

发布门禁 = **1 个文档状态**（gate 头部 `Status: blocked`，`docs/status.md` 四个 flag 全 `false`）
+ **4 个必须由管理员定的决策**（G1 v1 范围、G4 外部独立安全审计是否硬 blocker、
G8 D019 保留策略与发布默认限额、G9 签名/密钥保管）
+ **4 类还没做的证据**（G5 持续 WAN、G6 真实 NAT、G11 真链路丢包/自然损耗 failover、G10 IPv6，G7 HY2 需重跑）。
**纯内部可做**的缺口（G2 协议冻结文档、G3 向量对账、G9 的 aarch64/SBOM/跨环境复现、G13 文档收尾）都在我们手里。

---

## 1. 总表

`pending maintainer decision` 列标记 G1/G4/G8/G9 四项待管理员决策。

| ID | 项 | 状态 | 证据 / 位置 | 谁该做 | release blocker? | 归属 | pending maintainer decision |
|---|---|---|---|---|---|---|---|
| G1 | explicit scope decision（v1 进哪些命令/模式，哪些留 research） | **未做** | 没有任何文档声明 v1 范围；gate 首段即要求 explicit scope decision；现成输入只有 `capabilities --json` 的 maturity 清单（`crates/neko-cli/src/main.rs:124-145`，人类可读版 `:183`） | 管理员决定 + 赛希落文档 | **是**（gate 明确列为第一条件） | 管理员决策 | **是（G1）** |
| G2 | protocol freeze（`docs/specs/nekomusume-v1.md` + D080） | **进行中（赛希）** | 现状 `docs/specs/nekomusume-session-v0.md` 仅 provisional；`docs/status.md` `normative-spec` = provisional、`FREEZE=false`；`docs/decisions.md` 最新只到 D079（`:2037`） | 赛希写，本审查者审 | **是**（gate：「protocol freeze」/「protocol freeze」是 release 条件之一） | 内部可做 | 否 |
| G3 | canonical vectors | **部分** | `docs/spec/canonical-vectors-v1.md` + `fixtures/canonical-vectors.v1.json`：42 向量 / 10 域，`freeze=true`，`corpus_sha256=f12030c543e37933d44246fbe3c3040d7dc570e559beb38d263fca21f2651339`，`CANONICAL_CORPUS_V1_FROZEN=true`；**corpus-scoped**：只覆盖 `neko-wire` 的 record/frame/negotiation 字节，不含 Noise 报文、密文、carrier 封包、failover/resume、不可靠数据报 API 策略、key-update 状态机（这些行 `bytes_hex:null` 且 `state_only`）；无 previous-release 互操作（无上一冻结版本） | 赛希/本审查者 | **否**——**若 v1 spec 改了任何 wire 字段则需新 corpus**（v2）；否则维持 | 内部可做 | 否 |
| G4 | 独立安全审查 | **未做**（内部只有自我挑战） | 仓库内所有 "independent review" 都是内部自我挑战：`docs/release-security-review-packet.md` 自述「not an audit… not security approval」；`docs/reviews/independent-prod-readiness-review-01af251-20261221.md` 首页也写「本文件不构成独立安全评审」 | **外部**（第三方审计/外部专家） | **管理员裁定**——gate 文本把它列为 release 条件之一（independent security review），但**内部 reviewer 不能替代真正的外部独立安全审计**；是否把外部审计列为发版硬门槛由管理员拍板 | 外部依赖 | **是（G4）** |
| G5 | sustained WAN（72 h soak） | **未做**（进行中，艾尔黛拉） → attempt 2 中止（8 h 05 m，2026-12-24 02:00:19，原因见 §6 / PR #38 修复）；attempt 3 运行中（2026-12-24 02:40 起，预计 2026-12-27 ~02:42 完）（§6） | 现有最长 480 s：`docs/bench/evidence-gaps-20261222.md` §1.2（L3 loopback、W5 公网，480×512 B @1 s，RSS 有界但不释放）；**standing authorization 单次上限 10 min / 256 MiB**（`docs/standing-vps-lab-authorization.md` §3）→ 72 h 必须先由管理员改授权，且不得拆成连续小实验规避；gate 要求 sustained repeated WAN results | 艾尔黛拉跑；管理员放宽授权 | **是** | 授权 = 管理员；执行 = 艾尔黛拉 | 否（但依赖 G-授权） |
| G6 | 真实 NAT（映射行为、空闲超时、映射变更后行为） | **未做**（进行中，艾尔黛拉） → 已入仓 `docs/bench/nat-20261223.md`（§5） | 已有：`a8f49fc` 一次**脚本化源端口变更**（`docs/notes/endpoint-rebind-vps-a8f49fc-20260908.md`）与 2026-12-22 的 W6，且 `docs/bench/evidence-gaps-20261222.md` §1.3 明确写 W6「不是 NAT 证据：源端口变更由客户端自己 bind 第二个本地 UDP socket 产生」；真 NAT/CGNAT 重绑 **零**（→ 2026-12-23 晚：`docs/bench/nat-20261223.md`，§5） | 艾尔黛拉测；本审查者审方案（附录 A） | **是**（gate：NAT/endpoint-change evidence across the declared release matrix） | 内部可做（rafa/feimo 已在局域网 NAT 后） | 否 |
| G7 | HY2 对照 | **历史有，当前候选树没有** → 候选树已重跑并入仓 `docs/bench/hy2-20261223.md`（§5） | `docs/notes/hy2-fair-pair-complete-7680a40-20261001.md`：2026-10-01、HK→23.147.120.24（RTT ~213 ms）、10/10 完整对，hy2 v2.9.3 median 1100 ms / nekomusume 2150 ms（6000 B），边界写死「bounded same-workload pair on one path at one moment — not a general performance claim」；**该对是 `374a6daf` 树，早于 D078（c3018cc）、P1-2 修复与 D079** → 按 `docs/status.md` 的 evidence-at-commit 原则不能当当前候选树证据；端点 23.147.120.24 / vps-104 状态（vps-104 已过期）需管理员确认（→ 2026-12-23 晚：`docs/bench/hy2-20261223.md`，§5） | 艾尔黛拉重跑（若裁定需要）；管理员提供端点 | **是（对候选树重跑）**，是否接受「历史 pair + 声明边界」由管理员定 | 执行=内部；端点/裁定=管理员 | 否 |
| G8 | resource / abuse limits 的发布默认值 | **部分** | 全是候选值、且散落多处：`PreauthLimits::default()` = 输入 8192 B / 4 包、响应 2048 B / 4 包（`crates/neko-crypto/src/lib.rs:1765-1773`）；D019 预认证票据 `idle 1000 ms / max_lifetime 5000 ms`（`crates/neko-crypto/src/lib.rs:1935-1961`，候选）；socks：`MAX_CONNS=16`（`crates/neko-cli/src/socks.rs:53`）、`SESSION_TOTAL_BYTES=2 GiB`（`:65`）、`IDLE_CAP=600 s`（`:69`）；端口 40080–40100、count ≤64、duration ≤30 s（`crates/neko-cli/src/main.rs:59-60`）；`NEKO_MEASUREMENT=1` 全部放宽（research-only）；`docs/status.md` RSEC-001 = `SOURCE_RETENTION_POLICY_BLOCKED`（D019 保留策略为 maintainer 安全策略决策）；adversarial-load suitability 仍 open | 管理员定策略；内部出实测表 | **是（策略决策）+ 部分（adversarial-load 未测）** | 管理员决策 + 内部可做 | **是（G8）** |
| G9 | rollback / reproducible metadata | **部分满足** → 内部部分已落：`docs/release/g9-evidence.json`（SBOM、aarch64 交叉编 + qemu 执行、unsigned；§5） | `docs/release-engineering.md`：x86_64-unknown-linux-gnu 可复现 archive（`SOURCE_DATE_EPOCH` + `*.build.json`，同工具链两次同哈希）；`scripts/release/{build-package,smoke-package,reproducibility-test,check-clean-source}.sh`；安装/升级/回滚 rehearsal：`91a735c→dc90c5f→91a735c` 与 `7cebe6b` 生命周期（READY→DRAINING→STOPPED + 同端口重启）；**缺口**：aarch64（只声明未构建执行）、签名/密钥保管/SBOM/发布流程、跨环境（不同 rustc/容器）可复现、state-schema 迁移策略（无状态迁移）、service-manager 沙箱；P2-3（工具链哈希差异）已记 `docs/bench/isolated-warm-failover.md`（→ 2026-12-23 晚：`docs/release/g9-evidence.json`、`docs/release/nekomusume-0.1.0.cdx.json`，§5） | 赛希/本审查者（aarch64、SBOM、跨环境脚本）；管理员（签名密钥保管/发布流程） | **部分**：aarch64 + 签名/SBOM 属 gate 的「reproducible metadata and rollback」——**签名为管理员决策** | 内部 + 管理员 | **是（G9）** |
| G10 | IPv6 | **BLOCKED_ENVIRONMENT** → 一条真实 IPv6 路径已测（`docs/bench/ipv6-20261223.md`；A 方向 4/4、B 方向 environment-blocked；§5） | `docs/status.md`（IPv6 行）；无自有 IPv6 路径（→ 2026-12-23 晚：lh-120↔nekokb 一条真实 IPv6 路径，`docs/bench/ipv6-20261223.md`，§5）。gate：「independently controlled IPv4/IPv6 … across the declared release matrix」 | 管理员（提供 IPv6 端点/路径） | **是**，除非 G1 的 v1 范围显式把 IPv6 排除出 v1（那就写进 scope decision） | 外部依赖 | 否（被 G1 决定） |
| G11 | 自然链路丢包 / 真黑洞触发的 failover | **未做** → 已测并入仓 `docs/bench/g11-natural-loss-20261223.md`（D082 修复 + `4db4177` 复测；有界、注入、n=1；§5） | `docs/bench/evidence-gaps-20261222.md` §1.3：W3/W4（公网 warm/cold 各 3 轮）故障是**服务端 seam 注入**（`--cease-udp-replies-after`、`--drop-post-auth-delivery-acks`），不是真实链路丢包/黑洞；repeated warm failover 当前线 `BLOCKED_ORCHESTRATION_CURRENT_LINE`；`docs/era4-ledger-2026-08-30.json` 里 `natural_loss: unchecked`（→ 2026-12-23 晚：`docs/bench/g11-natural-loss-20261223.md`，§5） | 艾尔黛拉（有界有损中继 / 真实低质路径） | **是**（gate：sustained repeated WAN results + natural loss） | 内部可做（`impair-proxy --upstream-bind` 已修 a5f04f8，可做双主机中继） | 否 |
| G12 | 研究态命令在 v1 里的定位 | **未做决定**（依赖 G1） | `capabilities --json` 全清单（`crates/neko-cli/src/main.rs:124-145`）：research = `client, server, probe, periodic-server, periodic-client`；research + `NEKO_MEASUREMENT=1` = `bulk-server, bulk-client, socks-server, socks-client`；experimental = `health-observe, failover, multistream, endpoint-rebind-server, endpoint-rebind-client`；fixtures = `scheduler-fairness, key-update, lab, workload`；utility = `keygen, capabilities`；aliases = `failover-server, failover-client`（`:183`）。`socks` 是 D071 research、`NEKO_MEASUREMENT` 门控（`crates/neko-cli/src/socks.rs:938`）；`lab --scenario reliable-udp` 的 USAGE 直接写 not production；`endpoint-rebind-*` 只有脚本化源端口变更证据；`key-update` 是 fixture（synchronized periodic TCP，3/3 有界 VPS 观测，不宣称 dynamic rekey） | 管理员定 → 赛希写进 v1 spec | **是（作为 G1 的一部分）** | 管理员决策 | **是（归入 G1）** |
| G13 | 发布物/flag 与文档状态 | **未做（最后一步）** → 已由 G13 收尾闭合（D084、§6：tag `v1.0`、N0 只翻 `RELEASED=true`） | `docs/status.md`：`RELEASE_CANDIDATE=false`、`FREEZE=false`、`PRODUCTION_READY=false`、`RELEASED=false`；`reachability`/`production` 两行 blocked（`scripts/check-release-boundaries.sh` 强制这两行必须是 blocked）；gate 头部 `Status: blocked`；`docs/release-security-review-packet.md` 是证据索引不是批准（且引用的是 2026-09 的旧树哈希，需回填新树） | 赛希 + 本审查者 + 管理员签字 | 收尾（不是缺口本身，是「最后一脚」） | 内部 + 管理员 | 否 |
| G14 | 已闭合、不再是缺口（备案） | 已满足 | W7 r1 缺陷（`failover --reliable-udp` 初始乱序即死）已修：D079 + `#26`（`a52986c`）；P1-1（D078，c3018cc）/ P1-2（8567526 + 064ff6f）/ P2-1（a5f04f8）/ P2-3（a5f04f8）均闭；P2-2（socks `IDLE_CAP` 600 s）只是设计决策，留档即可 | — | 否 | — | 否 |

---

## 2. 归属汇总：we can do in-house vs needs external / maintainer decision

**纯内部可做（不必等管理员）**
- G2 protocol freeze 文档（赛希）
- G3 对账（若 v1 不改 wire 字段）
- G6 真实 NAT 测量（艾尔黛拉）
- G11 自然丢包 / 真黑洞 failover
- G9 的 aarch64 + SBOM 生成 + 跨环境复现脚本
- G13 文档收尾

**需要管理员拍板（决策，不是活）**
- **G1**：v1 范围 → 直接决定 G10（IPv6）/ G11 / G12 是否成为 blocker
- **G4**：是否把外部独立安全审计列为硬 blocker
- **G8**：D019 保留策略 + 发布默认限额
- **G9**：签名密钥保管 / 发布流程

**需要外部 / 新资源**
- G4 外部审计者
- G5 的 72 h（>10 min）授权豁免
- G7 / G10 的 VPS / IPv6 端点；G5 / G7 执行窗口由管理员给

**诚实标注（请原样带给管理员）**
内部 reviewer（含本审查者）**不能替代真正的外部独立安全审计**。`docs/release-security-review-packet.md` 与
`docs/reviews/independent-prod-readiness-review-01af251-20261221.md` 都是内部自我挑战，自己声明「不构成审计/安全批准」。
所以 G4 的「有」或「无」必须由管理员显式写入决策，文档里不得出现「已完成独立安全审查」这类不实宣称。

---

## 3. Pending maintainer decisions（G1 / G4 / G8 / G9）

> 下面 5 个问题（G1 拆成 2 问）请管理员逐条回答；答案会直接改上表的 release blocker 计数。

1. **G1 — v1 范围：v1 到底是什么产品？** 例：a) 仅库 + probe CLI；b) `failover` 进 v1 但 `--reliable-udp` / `socks` / `lab` / `endpoint-rebind` 标 research；c) 含 `socks` 但**不**含 IPv6。→ 同时定 G10 / G12。
2. **G4 — 外部独立安全审计是否作为 v1 发布的硬 blocker？**
   是 → G4 是外部依赖，发版日历受外部节奏约束；
   否 → 必须显式写成「deferred to post-v1，v1 仅以 research/alpha 名义发布」并保持文档诚实。
3. **G5 授权（非决策但是继续路）— 72 h soak 是否授权**（需 amendment：单次 >10 min、>256 MiB 的豁免），以及可用 VPS 端点（G7 重跑、G10 IPv6）。
4. **G8 — D019 保留策略 + 发布默认限额**：接受现状候选值作 v1 默认，还是先定？
5. **G9 — 发布流程的签名密钥保管 / SBOM / 发布渠道**是否由管理员定，还是明确标「非 v1」。

---

## 4. 逐项证据细目（按需展开）

### G1 范围输入：`capabilities --json` 完整清单（`crates/neko-cli/src/main.rs:124-145`）
- research: `client`, `server`, `probe`, `periodic-server`, `periodic-client`
- research + `NEKO_MEASUREMENT=1`: `bulk-server`, `bulk-client`, `socks-server`, `socks-client`
- experimental: `health-observe`, `failover`, `multistream`, `endpoint-rebind-server`, `endpoint-rebind-client`
- fixture: `scheduler-fairness`, `key-update`, `lab`, `workload`
- utility: `keygen`, `capabilities`
- aliases: `failover-server`, `failover-client`

### G2 当前 provisional 状态
- `docs/status.md` 表 `normative-spec` = `provisional`，证据 `docs/specs/nekomusume-session-v0.md`，boundary = 「Provisional and not frozen」。
- `docs/decisions.md`：D078 `:1946`、D079 `:2037`；无 D080。
- v1 spec 冻结时**必须**逐字段对 G3 的 corpus（若 wire 字段有任何改动 → corpus v2，G3 变 blocker）。

### G3 frozen 语料具体内容
- `docs/spec/canonical-vectors-v1.md`「Freeze boundary」：`freeze=true` 冻结 42 向量 / 10 域语料身份与所代表的字节；**不含** Noise 报文、密文、carrier 封包、failover/resume、全局协议。
- `docs/spec/canonical-vector-corpus-scope.md`：required domains = `negotiation, wire, frame, ack, reliable_udp, datagram, key_update, carrier_transition, close, error`；`close.empty` 是必需行；`key_update` / `carrier_transition` / `ack` / `reliable_udp` 等行 `bytes_hex: null`、`state_only`。
- `docs/status.md`：`CANONICAL_CORPUS_V1_FROZEN=true`，同一行还写 `FREEZE=false`（区分：语料冻结 ≠ 协议冻结）。

### G5 / G11 已有 WAN 形状
- W 编号见 `docs/bench/evidence-gaps-20261222.md` 总表：W1-W9 在 rafa→VPS 公网路径（RTT ~31 ms 基线）；W3/W4 是 seam 注入；W7 r1 FAIL（已修）；W8 仅功能；`--reliable-udp` 的 WAN 证据只有 L4a/L4c loopback + W7 缺陷轨迹。
- standing authorization 边界：`docs/standing-vps-lab-authorization.md` §3（wall-clock ≤ 10 min、app traffic ≤ 256 MiB、concurrent ≤ 32）。

### G9 rewrite/rollback 已做与未做
- 已做：`docs/release-engineering.md`（可复现 archive、clean-source 门、smoke、安装/升级/回滚流程与 rehearsal、`7cebe6b` 生命周期、`91a735c→dc90c5f→91a735c`）。
- 未做（同文档「Honest remaining K」）：aarch64 cross-build/execution、pinned compiler/linker/container 与跨环境复现、signed checksums / signing-key custody / SBOM / publication workflow、service-manager 沙箱、独立安全/发布审查与全部 blocked M5 闸。

### G13 与 gate 的对应
- `docs/spec/m5-release-readiness-gate.md` 的 4 条必须条件原文：explicit scope decision、reproducible metadata and rollback、independent security review、canonical interoperability vectors + sustained repeated WAN results + resource/abuse limits + reviewed comparison protocol（读者可对照 §1 的 G1/G9/G4/G3/G5/G8/G7）。
- `docs/status.md`：`status` 为 blocked 的两行 `reachability` / `production`；`scripts/check-release-boundaries.sh` 会强制这两行为 blocked（改状态要同步改脚本与表，属 G13 收尾）。

---

## 5. 状态更新（2026-12-23 晚，`main` `65070bf`）

> 节名沿用「§5」：只记状态/指针，不改原文。§1 表内相关行已就地追加「→ …（§5）」注记，
> 其余原文（含行号，均按 `a52986c`）未删。本节不是发布批准；未闭环项照实列出。

| ID | 2026-12-23 晚状态 | 仓库内指针 | 仍未闭环 |
|---|---|---|---|
| G11 | **内部证据已落（有界）**：`3ed0d94` 阶段 F1/F2/F3 已由 D082 修复（PR #34 → `4db4177`）；`4db4177` 复测 F1 5/5、F2 2 正 + 非 AHF 负控 rc=2、F3 4/4（含 F4 by-design 基线） | `docs/bench/g11-natural-loss-20261223.md`；`docs/decisions.md` D082；`docs/bench/evidence-gaps-20261222.md` §4「真实链路丢包/黑洞触发的 failover：未补」一行仍按原文（本文档为其指针） | 注入（impair-proxy / drop relay）而非公网自然丢包；每形态 n=1；**F4 形状退化仍在**（AHF × reliable-udp 无丢包基线仍到点 failover 到 TCP）；`udp_noise_response_ignored` 12/12 轮 = 0（由 probe 测试覆盖）；NAT 重绑定不在范围 |
| G6 | **已测（有界）**：NAT 确认 + 端口保持 + `failover --reliable-udp` 在 NAT 后 3 轮 rc=0；回环模拟给出「新源端点静默丢弃」形态；cone/symmetric 判不了；反向不可达 = 边界；另发现并修掉 P1 陌生 TCP 杀 failover server（#31） | `docs/bench/nat-20261223.md` | 真实 NAT 会话中途映射变更未触发（该 NAT 未观察到端口过期）；`endpoint-rebind-server/client` 在真 NAT 映射变更下未测（附录 A.3 (d)）；NAT66 未测 |
| G10 | **部分**：一条真实 IPv6 路径（lh-120 ↔ nekokb）已测：A 方向 4/4 PASS，B 方向 environment-blocked（环境丢 IPv6/UDP，不是 neko-cli） | `docs/bench/ipv6-20261223.md`；D083 | 只有一条路径、一个方向；不是 NAT66、不是注入丢包；B 方向待环境 |
| G7 | **候选树已重跑（有界）**：5 对交替采样，两者 10/10 成功；边界为非同构 / n=5 / 无优越性声明 | `docs/bench/hy2-20261223.md`；D083 | 该对比的证据地位（是否接受、是否进发布说明）仍是管理员裁定；无 `wire_bytes` |
| G9 | **内部部分已落**：SBOM（CycloneDX 1.5，79 components，sha256 `38e73129…`，`generate-sbom.py --check` 已进 `scripts/check.sh`）；aarch64 交叉编 + 包完整性 smoke + qemu-aarch64-static 执行（`capabilities --json`、`lab --scenario reliable-udp --rounds 4`），**未在 aarch64 硬件执行**；两 target 各两构建同哈希；v1 无持久化状态 → 无 state-schema 迁移；**unsigned**（SHA256SUMS 是校验和不是签名） | `docs/release/g9-evidence.json`；`docs/release/nekomusume-0.1.0.cdx.json`；`docs/release-engineering.md` §「G9 v1 release-engineering evidence (2026-12-23)」；D083 | 签名 / 密钥保管 / 发布渠道（管理员）；native aarch64 硬件执行与 aarch64 真网结果；跨环境复现（不同 rustc/容器）；service-manager 沙箱 |

其余行（未改原表）：

- **G1 / G12**：`docs/status.md` 的 scope decision note（maintainer 2026-12-23，写入 v1 spec §1.7–§1.9、D080 引用）仍在「proposal only」段内；是否视为 G1/G12 已裁定由管理员 / 审查者确认。
- **G2 / G3**：D080 / D081 与 `docs/specs/nekomusume-v1.md` 已入（冻结候选）；G3 语料未变（若 v1 §7 不改 wire 字段则仍 corpus v1）。
- **G4**：D083 记「v1 不做外部独立安全审计，deferred to post-v1，列为 not promised」——**外部审计仍是 deferred，没有变成做过**；仓库内所有 review 仍是内部自我挑战。
- **G5**：72 h soak（`docs/standing-vps-lab-authorization.md` §9 waiver）attempt 2 中止（8 h 05 m，2026-12-24 02:00:19；原因与修复见 §6、PR #38）；attempt 3 运行中（2026-12-24 02:40 起，预计 2026-12-27 ~02:42 完）；**完成前不算闭环**。
- **G8**：D083 记 v1 默认 = 当前候选值（`PreauthLimits::default()` 4/4 + D082 UDP per-carrier 档案；socks 16 / 2 GiB / 600 s；端口 1024-65535 默认 UDP 40081 / TCP 40080；count ≤64、duration ≤30 s）；**D019 保留策略仍 `SOURCE_RETENTION_POLICY_BLOCKED`**（RSEC-001 未闭）。
- **G13**：未动——四个 flag 仍 `false`，`reachability` / `production` 仍 blocked，gate 头仍 `Status: blocked`；收尾（tag / 发布物 / flag）是最后一步。→ **已由 G13 收尾闭合**（§6、D084）。

## 附录 A — NAT 变更时 Nekomusume 现状：源码判据（`a52986c`）

> 本附录供 NAT 实测按此判读（可原样转给做测量的人）。所有行号按 `a52986c`。

**结论先行**：`failover`（UDP）路径**没有任何源地址变更处理**；唯一有 challenge→promote 的是 independent experimental 命令 `endpoint-rebind-*`。

### A.1 四条判据

1. **`failover_server` 握手时钉死源地址**：`secure = Some((ss, peer))`（`crates/neko-cli/src/main.rs:2174`，`peer` 是 Noise-first 数据报的 `recv_from` 源 socket 地址）。post-auth UDP 接收第一句 `if datagram_peer != peer { continue; }`（`main.rs:2258-2260`）。
   - 后果：NAT 重绑（客户端公网源端口变了）后，新源地址数据报**被静默丢弃**——不发 ACK、不发诊断、不发 PathChallenge。
   - **可证伪判据**：`udp_datagram_received` 事件（`main.rs:2315-2321`）位于 `if datagram_peer != peer` **之后**，所以服务端 `--diagnostic` 在 rebind 时刻之后**一条 `udp_datagram_received` 都不会出现**——「完全安静」而不是「拒绝」。**不要用「服务端收到并拒绝」描述现状。**
   - 反方向：服务端回包 `udp.send_to(..., peer)` 永远发向旧映射 → 被 NAT 丢弃 → 客户端收不到回包。
2. **客户端侧的唯一反应是 ACK 超时**：`recv_udp_delivery_ack` → `Err("UDP delivery acknowledgement timeout")`（`main.rs:1793`、`:3978`、`:4061`）。
   - 带 `--automatic-health-failover` 时转 TCP 恢复（`main.rs:4061` `Err(...) if automatic_health_failover =>`）。TCP 恢复是**新连接**；`attach_with_negotiation(&remote, &resume_binding, …)`（`main.rs:2682-2688`）里的 `remote` 是 Noise 认证身份，不是 IP:port → TCP 侧不受 UDP 源端口变更影响，**只要服务端 `ResumeGuard` 还在**。而 guard 会随 D019 预认证票据过期（候选 `idle 1000 ms / max_lifetime 5000 ms`，`crates/neko-crypto/src/lib.rs:1935-1961`）而退役 → 之后客户端可能走 `fresh_udp_handshake_recovery`（`main.rs:3378`，P1-2 的修复）或 rc=2。**这是 P1-2 的线，别与「NAT 恢复」混写。**
   - 无 AHF：`--duration` 到点 rc=2（W7 的形状），**无重传、无重握手、无 rebind**。
3. **`endpoint-rebind-server/client`（experimental，`main.rs:5491` / `:5879`）是唯一处理源地址变更的代码**：收到 `endpoint_b != endpoint_a`（`main.rs:5636`）→ `open_unreliable` 解 `ReadinessRequest` 校验 tuple（`:5638-5652`）→ `observe_candidate` → `arm_challenge` → 向新地址发 challenge（`:5690-5696`）→ `validate_and_promote(candidate, 7001, 1, challenge_id)`（`:5766-5767`）。它**不是** failover 路径的一部分，一次只服务一个会话、无 AHF、无多记录；已有证据只是 `a8f49fc` 的**脚本化**源端口变更（客户端自己 bind 第二个 socket），不是 middlebox 改映射。
   - ⇒ 「endpoint-rebind 能救 failover」目前为**假**；「endpoint-rebind 自己在脚本化 rebind 下能 promote」为真。
4. **`periodic` / `socks` 的 NAT 面**：`periodic-*` 是 TCP 单连接（无 UDP 路径变更问题）；`socks-*` 是 D071 research、`NEKO_MEASUREMENT=1` 门控（`crates/neko-cli/src/socks.rs:938`）且 `IDLE_CAP=600 s`（`socks.rs:69`）。**别把 NAT 映射空闲超时（典型 30–120 s）与 socks 的 600 s 空闲拆除混为一谈。**

### A.2 不该宣称的

- 不能把 `endpoint-rebind` 的「source-port change 通过」当作「NAT 重绑后被救回」——前者是脚本，后者是 middlebox。
- 不能把 `failover --automatic-health-failover` 在 NAT 重绑下走 TCP 恢复说成「NAT roaming」——那是 TCP 新连接 + 现有 resume，UDP 侧已死；还要逐项核对服务端 `ResumeGuard` 是否在 5 s 过期前被用上（否则走的是 fresh-handshake 回退）。
- 不能把客户端「超时 rc=2」写成「服务端拒绝」——服务端是静默丢弃（A.1 第 1 条）。
- 不能把 NAT 设备的映射空闲超时与 `IDLE_CAP` / `--duration` 混写。
- 不能宣称「NAT traversal / hole punching / 公网可达」——本仓库没有任何 STUN / 打洞 / 中继代码。

### A.3 最小证伪清单（供方案审阅）

- (a) **NAT 类型（cone vs symmetric）**：同一本地 UDP socket 分别打两个公网端点，看映射端口是否一致。只测 NAT，不碰 nekomusume。
- (b) **映射空闲超时**：同一映射，停发/定期发，记录端口变化时刻（目标 30–120 s 量级）。
- (c) **会话中映射变更**：在 `failover-server/failover-client --udp`（或 `--reliable-udp`）会话中触发源端口变化（或在中间盒上让映射过期后客户端再发 → 新源端口），断言 A.1 第 1 条的**服务端零 `udp_datagram_received`** + 客户端 `UDP delivery acknowledgement timeout`（无 AHF）/ 转 TCP resume（有 AHF，且记录 guard 是否仍有效 → 区分 resume 成功 vs `fresh_udp_handshake_recovery`）。
- (d) **`endpoint-rebind-server/client` 在真 NAT 映射变更下是否成功**（当前只有脚本证据；注意该命令一次只一个会话、受 `--duration` 与授权上限约束）。

---

## 附录 B — 引用文件（均存在于 `a52986c`）

- `docs/spec/m5-release-readiness-gate.md`（gate 文本，首句 `Status: blocked`）
- `docs/status.md`（状态表 + 四个 flag + `CANONICAL_CORPUS_V1_FROZEN=true` + 各种 history 段）
- `docs/reviews/independent-prod-readiness-review-01af251-20261221.md`（P1-1/P1-2/P2-1/P2-2/P2-3 与 §9 后续）
- `docs/bench/evidence-gaps-20261222.md`（W1-W9、L1-L4、§1.1 W7 r1、§1.3 判读说明、§4 边界更新）
- `docs/notes/hy2-fair-pair-complete-7680a40-20261001.md`（历史 HY2 完整 pair）
- `docs/release-engineering.md`、`docs/era4-protocol-release-v1.md`、`docs/release-security-review-packet.md`
- `docs/spec/canonical-vectors-v1.md`、`docs/spec/canonical-vector-corpus-scope.md`、`fixtures/canonical-vectors.v1.json`
- `docs/standing-vps-lab-authorization.md`（§3 边界：10 min / 256 MiB / 32 sessions）
- `docs/decisions.md`（D078 `:1946`、D079 `:2037`）
- 源码：`crates/neko-cli/src/main.rs`、`crates/neko-cli/src/socks.rs`、`crates/neko-crypto/src/lib.rs`、`crates/neko-cli/src/preauth.rs`

---

## 6. G13 收尾闭合（D084）

> 只记 G13 收尾状态；不改上文原文。

- **tag / 提交**：tag `v1.0` 打在 v1.0 发布声明 PR 合入 `main` 后的 merge commit T 上
  （`SOURCE_DATE_EPOCH` = T 的 committer time；tag 不移动）。
- **flag**：`docs/status.md` 的 N0 向量只翻 `RELEASED=true`；`RELEASE_CANDIDATE=false`、
  `PRODUCTION_READY=false`、`FREEZE=false`、`IMPLEMENTATION_COMPLETE=true`、
  `CANONICAL_CORPUS_V1_FROZEN=true` 不变；`reachability` / `production` 仍 `blocked`；
  `docs/spec/m5-release-readiness-gate.md` 仍 `Status: blocked`。
- **门禁脚本**：`scripts/check-governance-status.sh` 的 N0 期望向量 `RELEASED=true`
  （mutation 方向在 `scripts/check-governance-status-test.sh` 同步翻转）；其余门禁未改。
- **发布物**：从 tag 树重建的 x86_64 + aarch64（交叉编译，qemu 执行）archive、2 个
  `*.build.json`（archive 同目录）、归档内 `SHA256SUMS`、SBOM、unsigned；GitHub Release
  body = tag 树中的 `docs/release/v1.0-release-notes.md`。
- **T2 证据**：tag 之后的单独提交写入 `docs/release/v1.0-build-evidence.json`
  （`built_commit` = T、`source_date_epoch`、两 target archive/binary sha256、smoke、
  qemu 注、SBOM sha256、unsigned）。
- **未变**：G4（无外部审计）、D080 的 status 提议段仍是 proposal；其他缺口行照 §5。

### G5 72 h soak 进程（截至本 PR）

- **attempt 1**：被 `pkill` 误杀（非产品缺陷；事故记录见 `docs/bench/nat-20261223.md` 的「附带事故」段）。
- **attempt 2**：2026-12-24 02:00:19 在 8 h 05 m 中止——client `rc=2`、`neko: periodic Session
  disconnected; reconnect/resume unsupported`；根因是 periodic client 握手后未恢复 100 ms
  读轮询，网络停顿（~4 s）把一条 ack 推过 `--ack-timeout-ms`（默认 1000 ms）后以
  `Truncated` 误报断开。修复 PR #38 → `5c624c5`（回归测试
  `periodic_session_late_ack_is_missing_not_a_disconnect`）。日志归档于实验侧（未入仓）。
- **attempt 3**：自 2026-12-24 02:40 起跑（`5c624c5`、driver v4、`--ack-timeout-ms 10000`
  ——既有 flag，允许 1..=10000；attempt 2 用默认 1000 ms），3 × 24 h，预计
  2026-12-27 ~02:42 完成。
- **结果与边界**：以 `docs/bench/soak-20261223.md` 为准（soak 完成后落表；本 PR 合入前
  把最终结果填进 release notes 的 soak 句）。
