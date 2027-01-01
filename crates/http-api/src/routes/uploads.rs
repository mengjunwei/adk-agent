//! 上传（multipart ≤20MB）与文件代理读（归属校验，§4.1 上传行）。
use axum::extract::{Multipart, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use sea_orm::EntityTrait;
use uuid::Uuid;

use crate::context::TeamCtx;
use crate::envelope::ok_json;
use crate::error_map::{error_response, new_trace_id, upload_error_response};
use crate::state::{AppState, Auth};

/// 会话可读判定 Future（G6 协作者读）：`load_session_ctx(...).can_read()` 单源
/// 判定的返回形态（类型别名避免闭包返回类型展开）。
pub(crate) type SessionReadFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = util::AppResult<bool>> + Send>>;

/// 会话可读判定闭包工厂（item 316 G7 B-5 抽公共）：`get_file`（G6 协作者读）、
/// S1 附件库协作臂 Arm C 与 S2 会话附件候选过滤共用——判定单源
/// `load_session_ctx(...).can_read()`（与会话读端点完全同权，不复制权限规则、
/// 不弱化为「同团队成员」近似）。请求内 `HashMap` 缓存同一会话 id 的判定结果
/// （Arm C 多候选行常问同一会话，省重复 DB 往返；只缓存成功结果，错误继续上抛）；
/// 缓存仅活于本闭包/单次请求，撤销/租户停用下一次请求即生效。
pub(crate) fn session_read_check(
    state: &AppState,
    principal: &auth::authn::AuthPrincipal,
) -> impl Fn(Uuid) -> SessionReadFuture + Send + Sync + 'static {
    let state = state.clone();
    let principal = principal.clone();
    let cache: std::sync::Arc<std::sync::Mutex<std::collections::HashMap<Uuid, bool>>> =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::new()));
    move |sid: Uuid| -> SessionReadFuture {
        // 同步快路径：命中请求内缓存直接返回（不让锁 guard 跨 await）
        let cached = cache.lock().ok().and_then(|m| m.get(&sid).copied());
        if let Some(v) = cached {
            return Box::pin(async move { Ok(v) });
        }
        let state = state.clone();
        let principal = principal.clone();
        let cache = std::sync::Arc::clone(&cache);
        Box::pin(async move {
            let result = match crate::context::load_session_ctx(&state, &principal, sid).await {
                Ok(sctx) => Ok(sctx.can_read()),
                // 归属会话行已删/租户终态/团队不可达：按不可读处理（外层统一
                // 403 收口，不借归属解析泄露会话存在性）。
                Err(util::AppError::NotFound) => Ok(false),
                Err(e) => Err(e),
            };
            if let Ok(v) = result
                && let Ok(mut m) = cache.lock()
            {
                m.insert(sid, v);
            }
            result
        })
    }
}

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
            .store_with_origin(
                attachments::artifact::ORIGIN_UPLOAD,
                Some(ctx.team_id),
                ctx.tenant_id,
                ctx.principal.user_id,
                None,
                &filename,
                data,
            )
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
    // item 282 G6 协作者读：属主/平台管理员直读（内部零额外判定）；其余请求者
    // 仅当其为「附件归属会话的可读者」放行——归属会话解析在 attachments 域
    //（session_id 直取 ∨ session_events codec 行可信锚反查），可读判定走既有
    // 会话读权限单源 load_session_ctx(...).can_read()（与会话读端点同权，不在
    // 本路由复制/弱化任何权限规则）。闭包工厂与 S1/S2 列表共用（single source）。
    let session_read_check = session_read_check(&state, &p);
    match artifacts
        .read_with_filename_for_session_reader(
            p.user_id,
            p.is_platform_admin,
            id,
            &session_read_check,
        )
        .await
    {
        Ok((bytes, mime, filename)) => {
            let mut resp = (StatusCode::OK, bytes).into_response();
            if let Ok(v) = mime.parse() {
                resp.headers_mut().insert("content-type", v);
            }
            // G5 下载提示（RFC 6266/5987）：attachment + filename*（UTF-8
            // percent-encoding——store-sanitize 保留的中日韩名）+ ASCII 兜底
            // filename=（旧客户端）。行无文件名列，对象 key 末段即展示名。
            if let Ok(v) = content_disposition_value(&filename).parse() {
                resp.headers_mut().insert("content-disposition", v);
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

/// Content-Disposition 值（RFC 6266 attachment + RFC 5987 filename*）：
/// filename* 走 UTF-8 percent-encoding（保留集 = RFC 3986 unreserved：字母
/// 数字与 `-._~`，其余逐字节 %XX）；filename= 为 ASCII 兜底（非 ASCII 字符
/// 折 '_'——store-sanitize 已除引号/控制字符，引号包裹安全）。
fn content_disposition_value(filename: &str) -> String {
    let mut encoded = String::with_capacity(filename.len() * 3);
    for b in filename.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(b as char);
            }
            _ => encoded.push_str(&format!("%{b:02X}")),
        }
    }
    let ascii_fallback: String = filename
        .chars()
        .map(|c| if c.is_ascii() { c } else { '_' })
        .collect();
    format!("attachment; filename=\"{ascii_fallback}\"; filename*=UTF-8''{encoded}")
}

/// 删除附件（QA 两轮窄回归披露面收口：uploads 此前无 DELETE——附件一经上传
/// 无法经 API 清除）。硬删纪律：attachments 行 + 对象存储文件同删（先删行后删
/// 对象；对象删失败不回滚不让请求失败——行是删除事实源，孤儿由 GC 兜底，口径
/// 见 attachments::artifact::delete 文档）。权限与读路径（get_file →
/// artifacts.read）同款边界：属主 ∨ 平台管理员，非属主 403、不存在/已删 404
/// （防探测）。被会话引用的附件允许删除（FK SET NULL + 会话侧卡面静默降级，
/// 理由见 delete_checked 文档）。写请求经审计中间件自动落行（DELETE → delete；
/// 作用域写入见下方审计直写注释——6eccf1c「自动落行」声明以本直写为前提）。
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
    // 审计作用域直写（QA 真机窄回归实证缺口：本路由族无 TeamCtx/SessionCtx 类
    // 提取器 → AuditScopeCell 无人写入 → tenant=None 被 audit 域 Validation 拒行
    // → DELETE 面审计覆盖为零——audit_mw 模块注释「返工对照发现 #9」同根因链，
    // 修复=参照 load_session_ctx 漏斗的 set_audit_scope 直写）。行存在即写：
    // 200/403 拒绝路径同覆盖（先设作用域后判权限，与会话域同型）；幽灵 id
    // （404）无从解析租户不落行，与会话域 404 同型。团队=None：attachments 行
    // 用户全局寻址、无 team 列（租户级资源 TenantCtx set_tenant 单参形态同形，
    // E 件归属标注 ② teamId=None 语义）。行读失败静默（作用域 best-effort——
    // 真实 DB 故障由紧随的 delete_checked 以统一错误面暴露）。
    if let Ok(Some(row)) = db_entities::attachments::Entity::find_by_id(id)
        .one(state.db.conn())
        .await
    {
        crate::middleware::audit_mw::set_audit_scope(row.tenant_id, None);
    }
    match artifacts
        .delete_checked(p.user_id, p.is_platform_admin, id)
        .await
    {
        Ok(()) => ok_json(serde_json::json!({})),
        Err(e) => error_response(e, &new_trace_id()),
    }
}
