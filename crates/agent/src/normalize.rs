//! FC/FR 配对归一化（best-practices §2.4，P1-2）：请求级 before_model 清理。
//!
//! 历史裁剪/压缩/模型切换可能残留孤立的 FunctionCall（无响应）或 FunctionResponse
//!（无调用）——严格 provider 会以 400 拒绝此类请求。本模块在每次模型调用前
//!（`BeforeModelResult::Continue` 语义：只替换本次请求、不写回持久历史）补齐配对：
//! 1. 删除孤立 FR（id 为空或不在任何 FC 的 id 集合中）；
//! 2. 删空后仅 role=="function" 的消息整条移除（user/model 空壳保留，防误删上下文）；
//! 3. 为孤立 FC 补占位 FR（`{"error":"[aborted: ...]"}`），空 id 先回写合成 id
//!    `call_s{nonce}_{n}`（防 wire 层 `call_{name}` 兜底撞名）。
//!
//! 规则移植自 cortex mod.rs:213-301，adk 适配差异：FR 的工具名在
//! `function_response.name`（part 顶层无 name 字段）。
use std::sync::atomic::{AtomicUsize, Ordering};

use adk_core::types::FunctionResponseData;
use adk_core::{Content, Part};

/// 孤立 FC 占位 FR 的固定语义载荷。
const ABORTED_PLACEHOLDER: &str = "[aborted: tool result missing after context compaction]";

/// 进程级 nonce（uuid v7 前 8 位），保证跨请求合成 id 不回环。
static NONCE: AtomicUsize = AtomicUsize::new(0);

fn nonce_prefix() -> String {
    uuid::Uuid::now_v7().simple().to_string()[..8].to_string()
}

/// 合成工具调用 id：`call_s{nonce}_{n}`（对标 cortex llm/mod.rs:31-45；
/// 前缀 call_s 与供应商 call_xxx/toolu_xxx 区分，便于日志辨认合成占位）。
fn next_synthetic_call_id(nonce: &str, n: usize) -> String {
    format!("call_s{nonce}_{n}")
}

fn fc_id(p: &Part) -> Option<&str> {
    match p {
        Part::FunctionCall { id, .. } => id.as_deref(),
        _ => None,
    }
}

fn fr_id(p: &Part) -> Option<&str> {
    match p {
        Part::FunctionResponse { id, .. } => id.as_deref(),
        _ => None,
    }
}

/// 孤立 FR 占位 part（role "function"，与 FC 同 id 同名）。
fn aborted_response_part(id: String, name: &str) -> Part {
    Part::FunctionResponse {
        function_response: FunctionResponseData::new(
            name,
            serde_json::json!({ "error": ABORTED_PLACEHOLDER }),
        ),
        id: Some(id),
        annotations: None,
    }
}

/// 请求级 FC/FR 配对归一化。返回改动条数（删 FR part + 删空消息 + 补占位之和）。
pub fn normalize_function_pairs(contents: &mut Vec<Content>) -> usize {
    let mut changed = 0usize;
    let nonce = nonce_prefix();

    // ① 收集全部非空 FC id。
    let fc_ids: std::collections::HashSet<String> = contents
        .iter()
        .flat_map(|c| c.parts.iter())
        .filter_map(fc_id)
        .map(str::to_string)
        .collect();

    // ② 删孤立 FR part（id 为空或不在任何 FC 的 id 集合 → 删）。
    for c in contents.iter_mut() {
        let before = c.parts.len();
        c.parts.retain(|p| match p {
            Part::FunctionResponse { id, .. } => {
                id.as_deref().is_some_and(|i| fc_ids.contains(i))
            }
            _ => true,
        });
        changed += before - c.parts.len();
    }
    let before_len = contents.len();
    contents.retain(|c| !(c.role == "function" && c.parts.is_empty()));
    changed += before_len - contents.len();

    // ③ 孤立 FC 补占位：存活 FR 的 id 集合 = 已配对集合。
    let fr_ids: std::collections::HashSet<String> = contents
        .iter()
        .flat_map(|c| c.parts.iter())
        .filter_map(fr_id)
        .map(str::to_string)
        .collect();

    // 同消息多 FC 的占位合入一条 function 消息（parts 多 FR，贴近真实工具协议）。
    let mut inserts: std::collections::BTreeMap<usize, Vec<Part>> = Default::default();
    let mut seq = 0usize;
    for (idx, c) in contents.iter_mut().enumerate() {
        for part in c.parts.iter_mut() {
            if let Part::FunctionCall { name, id, .. } = part {
                let orphan = match id {
                    Some(i) => !fr_ids.contains(i),
                    None => true,
                };
                if orphan {
                    let id = id.get_or_insert_with(|| {
                        let sid = next_synthetic_call_id(&nonce, seq);
                        seq += 1;
                        sid
                    });
                    inserts
                        .entry(idx + 1)
                        .or_default()
                        .push(aborted_response_part(id.clone(), name));
                    changed += 1;
                }
            }
        }
    }
    // 从后往前插入，保下标稳定；组内 parts 保持原 FC 序。
    for (pos, parts) in inserts.into_iter().rev() {
        contents.insert(pos, Content { role: "function".into(), parts });
    }
    changed
}
