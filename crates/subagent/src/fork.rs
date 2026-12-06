//! fork 复制引擎（`SubagentMode::Fork`——adk-core-3.0.0/src/subagent.rs:167-170
//! "A copy of the parent's session as it stands when the sub-agent starts: its history
//! (calls still waiting for a response left out) and its session state" 的字面实现）。
//!
//! ============ 五步编排（[`copy_parent_prefix`]） ============
//!
//! ```text
//! 1 读  transcript.read(parent, 0, i64::MAX) 全量（外置行 hydrate，全文在手）
//! 2 筛  业务行跳过（双防线）：
//!       · meta 非 RowMeta 形态（无 meta 或 JSON 无 string 型 invocation_id 键）
//!       · kind ∈ 兜底清单 {6=CHECKPOINT, 7=MODEL_SWITCHED, 11..15=RUN_STARTED/
//!         FINISHED/ERROR/INTERRUPTED/APPROVAL_REQUESTED}——生命周期/审批/错误行
//!         是业务行，即使 meta 畸形也不复制（MODEL_SWITCHED 现无写入方，入清单
//!         防御未来业务面写入非 codec 行）
//! 3 修  尾部修剪（"calls still waiting for a response left out" 字面实现）：
//!       从尾向前扫 codec 行，partial==true 行或含未配对 FunctionCall（其 id 无
//!       FunctionResponse 应答）的行即定界，该行起的尾部 codec 行全部剪除；
//!       meta.actions.state_delta 有值的行在中段原样保留（修剪只剪尾部未闭合段）；
//!       FunctionCall id=None（Gemini 风格）不参与配对判定，保守保留
//! 4 改  逐行 meta["invocation_id"] = fork-{orig}（FORK_INVOCATION_PREFIX，
//!       adk-core-3.0.0/src/subagent.rs:140）；kind/role/agent_path/input_tokens/
//!       output_tokens 列原样透传，text 取 hydrate 后全文、content_ref/digest 置
//!       None 让 append 对 >64KB 重外置到子会话 key（子会话自有 blob 引用，父会话
//!       purge 零联动）；usage 字段原样保留（fork- 前缀承载排除语义）
//! 5 限  行数 > fork_max_events 或 text 累计字节 > fork_max_text_bytes →
//!       subagent_refused 拒绝（先校验后 append——读改限全程内存，append 一次
//!       批量事务，零半写状态）
//! ```
//!
//! ============ 裁定 ============
//!
//! - **物理复制非引用**：session-store `load` 只读本会话事件（无前缀拼接回放）、
//!   框架 `spent_in_session`（subagent.rs:1101）以 invocation_id 前缀排除 fork
//!   复制行——两者都要求复制体是子会话自有事件行；子会话 sessions 行不写
//!   `fork_session_id`/`fork_ordinal`（写引用列触发 audit 归档 Restrict 联动卡住
//!   父会话 purge——audit Restrict 规避；fork 溯源走 `subagent_launches` 登记列）。
//! - **记账口径**：复制不调 LLM 故运行时预算（BudgetTracker 逐事件增量）零消耗；
//!   fork- 前缀对齐框架 `spent_in_session` 排除契约（平台 V1 不消费该函数——crash
//!   resume 预算重建留后续批次）；复制行 usage 原样保留，"复制历史撑大的每轮
//!   input token"按该轮 LLM 响应 usage 计子代理账，无双重记账。
//! - **权威事件 id**：`"{session_id}:{ordinal}"` 合成（meta.id 仅存档），子会话
//!   ordinal 由 append 从 1 重排天然正确。
//! - **fork 空会话合法**：append 空 vec（父会话零历史/全剪光）→ Ok 零统计——
//!   子代理只见 task。
use std::collections::HashSet;

use adk_core::subagent::{FORK_INVOCATION_PREFIX, subagent_refused};
use adk_core::{AdkError, ErrorCategory, ErrorComponent, Part, Result};
use serde_json::Value;
use transcript::{EventKind, NewSessionEvent, SessionEvent, TranscriptStore};
use util::AppError;
use uuid::Uuid;

/// 复制结果统计（host 测试/e2e 断言面）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForkCopyStats {
    /// 复制到子会话的 codec 行数。
    pub copied_events: usize,
    /// 复制行 text 累计字节（hydrate 全文口径；append 重外置不改变该值）。
    pub copied_text_bytes: usize,
    /// 尾部修剪掉的 codec 行数（未闭合 tool_call 段 / partial 行）。
    pub trimmed_tail: usize,
    /// 复制点游标：父会话复制时刻的 max ordinal（read 升序全量末行——含业务行
    /// 与被修剪尾部行，"as it stands" 快照上界）；host fork 臂登记
    /// `subagent_launches.fork_src_ordinal`；父会话零事件取 0。
    pub src_ordinal: i64,
}

/// kind 兜底跳过清单（数值与 transcript lib.rs EventKind 常量一致；跳过面 =
/// 生命周期/审批/错误/内部登记行——codec 写路径经 kind_of 只产
/// MESSAGE/TOOL_CALL/TOOL_RESULT/THINKING/USAGE/COMPACTED/ARTIFACT/STEER 与
/// tool_confirmation 触发的 APPROVAL_REQUESTED，后者属审批业务行同跳）。
const BUSINESS_KINDS: [i16; 7] = [
    EventKind::CHECKPOINT,
    EventKind::MODEL_SWITCHED,
    EventKind::RUN_STARTED,
    EventKind::RUN_FINISHED,
    EventKind::RUN_ERROR,
    EventKind::RUN_INTERRUPTED,
    EventKind::APPROVAL_REQUESTED,
];

/// 全量读取 limit：i64::MAX 口径（sqlite 方言把 LIMIT 绑定为 i64——u64::MAX
/// 会在 sea-query-sqlx 绑定时 PosOverflow；i64::MAX 覆盖一切真实会话规模）。
const ALL_ROWS: u64 = i64::MAX as u64;

/// 把父会话前缀（codec 行）物理复制到子会话。
///
/// `cfg_limits = (fork_max_events, fork_max_text_bytes)`（config `SubagentSection`
/// 两字段，Task 3 从 host 传入）。超限 `subagent.refused` 拒绝，此刻零登记零
/// enqueue（复制在 host.start 校验之后、launch 登记之前调用——重放安全）。
pub async fn copy_parent_prefix(
    transcript: &TranscriptStore,
    parent_session: Uuid,
    child_session: Uuid,
    cfg_limits: (usize, usize),
) -> Result<ForkCopyStats> {
    let (fork_max_events, fork_max_text_bytes) = cfg_limits;
    // 步骤 1 读：全量读取（外置行 hydrate，全文在手）
    let rows = transcript
        .read(parent_session, 0, ALL_ROWS)
        .await
        .map_err(store_adk)?;
    // 复制点游标：父会话 max ordinal（升序全量末行——含业务行与被修剪尾部行；
    // 零事件取 0）
    let src_ordinal = rows.last().map_or(0, |row| row.ordinal);
    // 步骤 2 筛：业务行跳过（meta 探测 + kind 兜底双防线）
    let candidates: Vec<&SessionEvent> = rows.iter().filter(|row| is_codec_row(row)).collect();
    // 步骤 3 修：尾部未闭合段修剪
    let keep = unclosed_tail_start(&candidates).unwrap_or(candidates.len());
    let trimmed_tail = candidates.len() - keep;
    // 步骤 4 改：invocation_id 加 fork- 前缀 + text 字节累计
    let mut events: Vec<NewSessionEvent> = Vec::with_capacity(keep);
    let mut text_bytes = 0usize;
    for row in &candidates[..keep] {
        text_bytes += row.text.as_deref().map_or(0, str::len);
        events.push(retag_invocation(row));
    }
    // 步骤 5 限：先校验后 append（零半写状态）
    if events.len() > fork_max_events {
        return Err(subagent_refused(format!(
            "fork copy exceeds the event limit ({}/{} events)",
            events.len(),
            fork_max_events
        )));
    }
    if text_bytes > fork_max_text_bytes {
        return Err(subagent_refused(format!(
            "fork copy exceeds the text limit ({text_bytes}/{fork_max_text_bytes} bytes)"
        )));
    }
    transcript
        .append(child_session, &mut events)
        .await
        .map_err(store_adk)?;
    Ok(ForkCopyStats {
        copied_events: events.len(),
        copied_text_bytes: text_bytes,
        trimmed_tail,
        src_ordinal,
    })
}

/// codec 行判定（双防线）：kind 不在业务清单兜底，且 meta 是 RowMeta 形态
/// （serde 无 rename_all——JSON 层探测 string 型 `invocation_id` 键，与 codec
/// `row_to_event` 的"业务行跳过"口径一致；不经 RowMeta 结构体往返，规避结构
/// 演化耦合）。
fn is_codec_row(row: &SessionEvent) -> bool {
    if BUSINESS_KINDS.contains(&row.kind) {
        return false;
    }
    row.meta
        .as_ref()
        .and_then(|meta| meta.get("invocation_id"))
        .is_some_and(Value::is_string)
}

/// 尾部未闭合段定界：从尾向前扫，最早一个"未配对 tool_call 或 partial==true"
/// 行的索引（该行起的尾部 codec 行全部剪除）；无触发点返回 None。
///
/// 配对语义：从尾向前，FunctionResponse 的 id 先入应答集合，同行/更前行（时间序
/// call 恒先于 result，逆扫即"已见应答"）的 FunctionCall 按 id 查配对；id=None
/// 不参与判定（Gemini 风格无 id，无法稳定配对——保守保留）。
fn unclosed_tail_start(candidates: &[&SessionEvent]) -> Option<usize> {
    let mut answered: HashSet<String> = HashSet::new();
    for (idx, row) in candidates.iter().enumerate().rev() {
        if row
            .meta
            .as_ref()
            .and_then(|meta| meta.get("partial"))
            .is_some_and(|value| matches!(value, Value::Bool(true)))
        {
            return Some(idx);
        }
        let mut calls: Vec<String> = Vec::new();
        let parts = row_parts(row);
        for part in &parts {
            match part {
                // 同行自答合法：先收 response id，后查 call
                Part::FunctionResponse { id: Some(id), .. } => {
                    answered.insert(id.clone());
                }
                // id=None（Gemini 风格）不参与配对判定——保守保留
                Part::FunctionCall { id: Some(id), .. } => calls.push(id.clone()),
                _ => {}
            }
        }
        for id in calls {
            if !answered.contains(&id) {
                return Some(idx);
            }
        }
    }
    None
}

/// 行内非文本 parts（meta["parts"] 数组逐元素按锁定源码 Part untagged 形态
/// 反序列化；畸形元素跳过——不阻断整条复制）。
fn row_parts(row: &SessionEvent) -> Vec<Part> {
    row.meta
        .as_ref()
        .and_then(|meta| meta.get("parts"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| serde_json::from_value::<Part>(item.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// 步骤 4 改：invocation_id 加 fork- 前缀；kind/role/agent_path/usage 列原样
/// 透传；text 取 hydrate 后全文、content_ref/digest 置 None——append 对 >64KB
/// text 重新外置到子会话 key（`events/{child}/{digest}.bin`）。
fn retag_invocation(row: &SessionEvent) -> NewSessionEvent {
    let mut meta = row.meta.clone().unwrap_or(Value::Null);
    if let Some(obj) = meta.as_object_mut() {
        let orig = obj
            .get("invocation_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        obj.insert(
            "invocation_id".to_string(),
            Value::String(format!("{FORK_INVOCATION_PREFIX}{orig}")),
        );
    }
    NewSessionEvent {
        kind: row.kind,
        role: row.role,
        agent_path: row.agent_path.clone(),
        text: row.text.clone(),
        content_ref: None,
        content_digest: None,
        meta: Some(meta),
        input_tokens: row.input_tokens,
        output_tokens: row.output_tokens,
    }
}

/// TranscriptStore（util AppError 出口）→ adk 错误收敛：与 host.rs `store_adk`
/// 同款映射（Invalid → InvalidInput，其余 → Internal）；fork 拒绝面只透
/// `subagent_refused` 协议码。
fn store_adk(error: AppError) -> AdkError {
    match error {
        AppError::Invalid(msg) => AdkError::new(
            ErrorComponent::Agent,
            ErrorCategory::InvalidInput,
            "invalid_argument",
            msg,
        ),
        other => AdkError::new(
            ErrorComponent::Agent,
            ErrorCategory::Internal,
            "internal_error",
            other.to_string(),
        ),
    }
}
