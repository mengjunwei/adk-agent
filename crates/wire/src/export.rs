//! TS 类型导出（前端唯一类型源，设计 D2）。
//! 导出为纯文件写入：`export_all_ts(dir)` 逐类型调用 ts-rs 10 的 `TS::export_all_to`
//! （连同依赖一并写入目标目录），返回目录内唯一 .ts 文件数。
//! bin 入口见 `src/bin/export_ts.rs`。
use ts_rs::TS;
use util::{AppError, AppResult};

use crate::dto::*;
use crate::sse::SseEvent;

macro_rules! export_type {
    ($dir:expr, $count:expr, $t:ty) => {
        if <$t as TS>::export_all_to(&$dir).is_ok() {
            *$count += 1;
        }
    };
}

pub fn export_all_ts(dir: &str) -> AppResult<usize> {
    std::fs::create_dir_all(dir)
        .map_err(|e| AppError::Internal(format!("创建 TS 导出目录失败 {dir}: {e}")))?;
    let mut ok_calls = 0usize;
    // 信封与分页（泛型按具体实例导出，同时导出泛型定义）
    export_type!(dir, &mut ok_calls, Envelope<serde_json::Value>);
    export_type!(dir, &mut ok_calls, Page<serde_json::Value>);
    export_type!(dir, &mut ok_calls, Envelope<SessionDto>);
    export_type!(dir, &mut ok_calls, Page<SessionDto>);
    // DTO
    export_type!(dir, &mut ok_calls, SessionDto);
    export_type!(dir, &mut ok_calls, SessionPatch);
    export_type!(dir, &mut ok_calls, SessionSettings);
    export_type!(dir, &mut ok_calls, RunMessage);
    export_type!(dir, &mut ok_calls, RunRequest);
    export_type!(dir, &mut ok_calls, SteerRequest);
    export_type!(dir, &mut ok_calls, ApprovalDecision);
    export_type!(dir, &mut ok_calls, AskAnswerRequest);
    export_type!(dir, &mut ok_calls, LoginRequest);
    export_type!(dir, &mut ok_calls, TokenPair);
    export_type!(dir, &mut ok_calls, PairingCode);
    export_type!(dir, &mut ok_calls, ProviderDto);
    export_type!(dir, &mut ok_calls, ProviderUpsert);
    export_type!(dir, &mut ok_calls, ModelCapabilities);
    export_type!(dir, &mut ok_calls, ModelDto);
    export_type!(dir, &mut ok_calls, ModelUpsert);
    export_type!(dir, &mut ok_calls, ProbeResult);
    export_type!(dir, &mut ok_calls, McpServerDto);
    export_type!(dir, &mut ok_calls, McpServerUpsert);
    export_type!(dir, &mut ok_calls, UploadAck);
    export_type!(dir, &mut ok_calls, EventDto);
    export_type!(dir, &mut ok_calls, CapabilityReport);
    // SSE 与错误信封
    export_type!(dir, &mut ok_calls, SseEvent);
    export_type!(dir, &mut ok_calls, util::ErrorEnvelope);
    // 成功写入的文件数以目录内唯一 .ts 文件为准（泛型实例重复导出同一文件会被合并）
    let n = count_ts_files(std::path::Path::new(dir));
    if n == 0 {
        return Err(AppError::Internal(
            "TS 导出零文件（ts-rs export_all_to 全部失败）".into(),
        ));
    }
    Ok(n)
}

/// 递归统计目录内 .ts 文件数（ts-rs 会把 serde_json 依赖写入子目录）。
fn count_ts_files(dir: &std::path::Path) -> usize {
    let mut n = 0usize;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                n += count_ts_files(&path);
            } else if path.extension().is_some_and(|ext| ext == "ts") {
                n += 1;
            }
        }
    }
    n
}
