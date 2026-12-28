//! 上传（multipart ≤20MB）与文件代理读（归属校验，§4.1 上传行）。
use axum::extract::{Multipart, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use uuid::Uuid;

use crate::context::TeamCtx;
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id, upload_error_response};
use crate::state::{AppState, Auth};

/// 上传（组织基座 Task 4.4：路由 /api/teams/{team_id}/uploads）——归属租户自
/// 路径团队反查；门控 `session:create`（附件属会话流程）。
pub async fn upload(State(state): State<AppState>, ctx: TeamCtx, mut mp: Multipart) -> Response {
    if let Err(resp) = ctx.require(auth::authz::perms::SESSION_CREATE) {
        return resp;
    }
    let Some(artifacts) = state.artifacts.clone() else {
        return upload_error_response(util::AppError::Invalid(
            "本节点未装配 attachments 能力".into(),
        ));
    };
    while let Some(field) = mp.next_field().await.ok().flatten() {
        if field.name().unwrap_or_default() != "file" {
            continue;
        }
        let filename = field.file_name().unwrap_or("file").to_string();
        let data = match field.bytes().await {
            Ok(b) => b.to_vec(),
            Err(e) => {
                return upload_error_response(util::AppError::Invalid(format!(
                    "读取上传失败：{e}"
                )));
            }
        };
        return match artifacts
            .store(ctx.tenant_id, ctx.principal.user_id, None, &filename, data)
            .await
        {
            Ok(dto) => ok_json(dto),
            Err(e) => upload_error_response(e),
        };
    }
    upload_error_response(util::AppError::Invalid("缺少 file 字段".into()))
}

pub async fn get_file(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    let Some(artifacts) = state.artifacts.clone() else {
        return upload_error_response(util::AppError::Invalid(
            "本节点未装配 attachments 能力".into(),
        ));
    };
    match artifacts.read(p.user_id, p.is_platform_admin, id).await {
        Ok((bytes, mime)) => {
            let mut resp = (StatusCode::OK, bytes).into_response();
            if let Ok(v) = mime.parse() {
                resp.headers_mut().insert("content-type", v);
            }
            resp.headers_mut().insert(
                "cache-control",
                axum::http::HeaderValue::from_static("private, max-age=3600"),
            );
            resp
        }
        Err(e) => error_response(e, &new_trace_id()),
    }
}

/// 删除附件（QA 两轮窄回归披露面收口：uploads 此前无 DELETE——附件一经上传
/// 无法经 API 清除）。硬删纪律：attachments 行 + 对象存储文件同删（先删行后删
/// 对象；对象删失败不回滚不让请求失败——行是删除事实源，孤儿由 GC 兜底，口径
/// 见 attachments::artifact::delete 文档）。权限与读路径（get_file →
/// artifacts.read）同款边界：属主 ∨ 平台管理员，非属主 403、不存在/已删 404
/// （防探测）。被会话引用的附件允许删除（FK SET NULL + 会话侧卡面静默降级，
/// 理由见 delete_checked 文档）。写请求经审计中间件自动落行（DELETE → delete）。
pub async fn delete_file(
    State(state): State<AppState>,
    Auth(p): Auth,
    Path(id): Path<Uuid>,
) -> Response {
    let Some(artifacts) = state.artifacts.clone() else {
        return error_response(
            util::AppError::Invalid("本节点未装配 attachments 能力".into()),
            &new_trace_id(),
        );
    };
    match artifacts
        .delete_checked(p.user_id, p.is_platform_admin, id)
        .await
    {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}
