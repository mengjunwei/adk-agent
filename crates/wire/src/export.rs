//! TS 类型导出（前端唯一类型源，设计 D2）。
//! 导出为纯文件写入：`export_all_ts(dir)` 逐类型调用 ts-rs 10 的 `TS::export_all_to`
//! （连同依赖一并写入目标目录），返回目录内唯一 .ts 文件数。
//! 任一类型导出失败即返回携带类型名清单的 AppError，绝不静默吞错。
//! bin 入口见 `src/bin/export_ts.rs`。
use ts_rs::TS;
use util::{AppError, AppResult};

use crate::dto::*;
use crate::sse::SseEvent;

macro_rules! export_type {
    ($dir:expr, $failures:expr, $t:ty) => {
        if let Err(e) = <$t as TS>::export_all_to(&$dir) {
            $failures.push(format!("{}: {e:?}", std::any::type_name::<$t>()));
        }
    };
}

pub fn export_all_ts(dir: &str) -> AppResult<usize> {
    std::fs::create_dir_all(dir)
        .map_err(|e| AppError::Internal(format!("创建 TS 导出目录失败 {dir}: {e}")))?;
    let mut failures: Vec<String> = Vec::new();
    // 信封与分页（泛型按具体实例导出，同时导出泛型定义）
    export_type!(dir, &mut failures, Envelope<serde_json::Value>);
    export_type!(dir, &mut failures, Page<serde_json::Value>);
    export_type!(dir, &mut failures, Envelope<SessionDto>);
    export_type!(dir, &mut failures, Page<SessionDto>);
    // DTO
    export_type!(dir, &mut failures, SessionDto);
    export_type!(dir, &mut failures, SessionPatch);
    export_type!(dir, &mut failures, SessionSettings);
    export_type!(dir, &mut failures, RunMessage);
    export_type!(dir, &mut failures, RunRequest);
    export_type!(dir, &mut failures, SteerRequest);
    export_type!(dir, &mut failures, ApprovalDecision);
    export_type!(dir, &mut failures, AskAnswerRequest);
    export_type!(dir, &mut failures, LoginRequest);
    export_type!(dir, &mut failures, TokenPair);
    export_type!(dir, &mut failures, PairingCode);
    export_type!(dir, &mut failures, ProviderDto);
    export_type!(dir, &mut failures, ProviderUpsert);
    export_type!(dir, &mut failures, ModelCapabilities);
    export_type!(dir, &mut failures, ModelDto);
    export_type!(dir, &mut failures, ModelUpsert);
    export_type!(dir, &mut failures, ProbeResult);
    export_type!(dir, &mut failures, McpServerDto);
    export_type!(dir, &mut failures, McpServerUpsert);
    export_type!(dir, &mut failures, UploadAck);
    export_type!(dir, &mut failures, EventDto);
    export_type!(dir, &mut failures, CapabilityReport);
    export_type!(dir, &mut failures, GoalSnapshot);
    export_type!(dir, &mut failures, ContextBreakdownItem);
    // 组织与权限域（Task 4.2）
    export_type!(dir, &mut failures, MeDto);
    export_type!(dir, &mut failures, MeUser);
    export_type!(dir, &mut failures, MeTenant);
    export_type!(dir, &mut failures, MeTeam);
    export_type!(dir, &mut failures, TenantDto);
    export_type!(dir, &mut failures, TeamDto);
    export_type!(dir, &mut failures, MemberDto);
    export_type!(dir, &mut failures, RoleDto);
    export_type!(dir, &mut failures, PermItemDto);
    export_type!(dir, &mut failures, AccountDto);
    export_type!(dir, &mut failures, AccountTenantRef);
    export_type!(dir, &mut failures, GrantDto);
    export_type!(dir, &mut failures, ResourceGrantBody);
    export_type!(dir, &mut failures, GrantEntry);
    export_type!(dir, &mut failures, VisibilityBody);
    // 项目域（P2 批 2）：项目投影
    export_type!(dir, &mut failures, ProjectDto);
    // 附件/产物库域（item 316 G7）：附件投影
    export_type!(dir, &mut failures, AttachmentDto);
    export_type!(dir, &mut failures, Page<AttachmentDto>);
    // 插件域（QA-DEF-P3-PLUGIN 批 1 骨架）：插件投影
    export_type!(dir, &mut failures, PluginDto);
    // SSE 与错误信封
    export_type!(dir, &mut failures, SseEvent);
    export_type!(dir, &mut failures, util::ErrorEnvelope);
    if !failures.is_empty() {
        return Err(AppError::Internal(format!(
            "TS 导出失败类型 {} 个：{}",
            failures.len(),
            failures.join("; ")
        )));
    }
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
