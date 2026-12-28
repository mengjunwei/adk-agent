//! ModelSource 的 DB 实现：llm_models / llm_providers / sessions 三表解析。
use std::sync::Arc;

use sea_orm::QueryOrder;
use sea_orm::entity::prelude::*;
use util::crypto::KeyProvider;
use util::{AppError, AppResult};
use uuid::Uuid;

use crate::source::{ModelSource, ProviderProtocol, ResolvedModel};

/// AAD 约定（与 admin-cli 写入侧一致）：`llm_providers:{tenant_id}:{provider_id}`。
pub fn api_key_aad(tenant_id: Uuid, provider_id: Uuid) -> Vec<u8> {
    format!("llm_providers:{tenant_id}:{provider_id}").into_bytes()
}

pub struct DbModelSource {
    db: db_core::Database,
    key: Arc<dyn KeyProvider>,
}

impl DbModelSource {
    pub fn new(db: db_core::Database, key: Arc<dyn KeyProvider>) -> Self {
        Self { db, key }
    }
}

fn db_err(e: DbErr) -> AppError {
    AppError::Database(e.to_string())
}

#[async_trait::async_trait]
impl ModelSource for DbModelSource {
    async fn session_model(&self, tenant_id: Uuid, session_id: Uuid) -> AppResult<Option<Uuid>> {
        let row = db_entities::sessions::Entity::find_by_id(session_id)
            .one(self.db.read_conn())
            .await
            .map_err(db_err)?;
        // 防御性租户过滤：会话不存在/不属于本租户一律按"无覆盖"处理（归属校验主责在 session 域；
        // 软删机制已退役——行存在即在用）。
        let Some(session) = row.filter(|s| s.tenant_id == tenant_id) else {
            return Ok(None);
        };
        // 供应商绑定档（P2 批4a 决策①）：settings.providerId 有值时启用——
        // ① 一致性守卫：settings.modelId（前端写 JSON 键）或列 model_id 的模型行
        //    provider_id == 绑定供应商才采用（悬挂/跨供应商 modelId 斩断——「切供应商
        //    未换模型」用错 api_key 的温床）；
        // ② 供应商默认模型 = 该 provider 下 created_at 升序首行（per-provider 锚；
        //    default_chat_model_id 是全租户唯一锚不动）；
        // ③ provider 不存在/停用/零模型 → Warn + 降级现状链（返回列 model_id 或 None，
        //    可用性优先——QA R-c 定稿；停用态 UI 警示在 4b 前端面）。
        // 写侧校验（404 防探测）在 http-api sessions 路由；此处是运行时解析防御层。
        // QA-DEF-P2-13①（owner 裁定终版：子代理永远用**父会话当前**的供应商）：
        // subagent 子会话（ctx_origin=subagent 且 settings 携带 parent_session_id
        // 指针）的绑定事实源 = **父会话现 settings.providerId**（执行时实时读——
        // 新派/队列老条目/复用重跑三条路径全归父现绑定，无「旧绑定残留」类 bug）。
        // 指针缺失/父行缺失 → legacy 快照 adk:state.adk:provider_id 兜底 → 顶层
        // providerId（attended 正常会话主形态）。列 provider_id 不作绑定源（批4a
        // settings JSON 单一事实源定稿）。父绑定悬空 → 父 settings 无有效
        // providerId → 走 legacy/顶层读法或落 None（列 model_id）——悬空场景由
        // spawn 指针路径显式报错点名重选。
        let ctx_origin = session
            .settings
            .as_ref()
            .and_then(|v| v.get("ctx_origin"))
            .and_then(|v| v.as_str());
        let parent_session_id = session
            .settings
            .as_ref()
            .and_then(|v| v.get("parent_session_id"))
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok());
        let bound_provider = if ctx_origin == Some("subagent") {
            // 子代理实时父绑定（owner 裁定语义）：父行现 settings.providerId；
            // 父行缺失/悬空未绑 → None（走列 model_id 兜底——子会话行自身列值
            // 为 spawn 快照，仅展示面）
            let parent_bound = match parent_session_id {
                Some(parent_uuid) => db_entities::sessions::Entity::find_by_id(parent_uuid)
                    .one(self.db.read_conn())
                    .await
                    .map_err(db_err)?
                    .and_then(|parent| {
                        parent
                            .settings
                            .as_ref()
                            .and_then(|v| v.get("providerId"))
                            .and_then(|v| v.as_str())
                            .and_then(|s| Uuid::parse_str(s).ok())
                    }),
                None => None,
            };
            // 父行缺失/父未绑（遗留形态）：legacy 快照兜底（存量子会话无指针）
            parent_bound.or_else(|| {
                session
                    .settings
                    .as_ref()
                    .and_then(|v| v.get("adk:state").and_then(|st| st.get("adk:provider_id")))
                    .and_then(|v| v.as_str())
                    .and_then(|s| Uuid::parse_str(s).ok())
            })
        } else {
            // attended 正常会话：顶层 providerId 主形态
            session
                .settings
                .as_ref()
                .and_then(|v| v.get("providerId"))
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok())
        };
        let Some(provider_id) = bound_provider else {
            return Ok(session.model_id);
        };
        let provider = db_entities::llm_providers::Entity::find_by_id(provider_id)
            .one(self.db.read_conn())
            .await
            .map_err(db_err)?;
        let Some(provider) = provider.filter(|p| p.tenant_id == tenant_id) else {
            // 4301 归位（QA-DEF-P2-14：模型解析域错误不再走 1001 参数段）——
            // ModelUnavailable 经映射层产出「模型不可用：{点名文案}」直达用户面
            return Err(AppError::ModelUnavailable(format!(
                "绑定供应商不存在或已删除（providerId 悬挂）：{provider_id}——请在输入框下方模型选择器中重选"
            )));
        };
        if !provider.enabled {
            // 4301 归位（同上：run 时解析阻断=模型不可用域）
            return Err(AppError::ModelUnavailable(format!(
                "供应商 \"{}\" 已停用——请联系管理员启用，或在输入框下方模型选择器中重选",
                provider.name
            )));
        }
        // ① 一致性守卫：候选 modelId = settings.modelId 优先，缺省列 model_id
        let settings_model = session
            .settings
            .as_ref()
            .and_then(|v| v.get("modelId"))
            .and_then(|v| v.as_str())
            .and_then(|s| Uuid::parse_str(s).ok());
        let candidate = settings_model.or(session.model_id);
        if let Some(mid) = candidate {
            let model_row = db_entities::llm_models::Entity::find_by_id(mid)
                .one(self.db.read_conn())
                .await
                .map_err(db_err)?;
            if let Some(m) = model_row.filter(|m| m.provider_id == provider_id) {
                return Ok(Some(m.id));
            }
            tracing::warn!(
                session_id = %session_id,
                provider_id = %provider_id,
                model_id = %mid,
                "modelId 与绑定供应商不一致（悬挂/跨供应商）：跳过降级供应商默认模型"
            );
        }
        // ①.5 能力自动路由（批4a-v2 owner 决策：taskType → 同名词 tag 直映射；
        //    无匹配 → 1001 拒绝，fallback=A 终裁——防「选了任务类型却跑了别的模型」
        //    的静默漂移）。general/缺省 = 不路由走供应商默认锚。
        let task_type = session
            .settings
            .as_ref()
            .and_then(|v| v.get("taskType"))
            .and_then(|v| v.as_str())
            .unwrap_or("general");
        if task_type != "general" {
            let tagged = db_entities::llm_models::Entity::find()
                .filter(db_entities::llm_models::Column::ProviderId.eq(provider_id))
                .filter(db_entities::llm_models::Column::TenantId.eq(tenant_id))
                // task_type 是受控词表值（http-api 入口校验五值），无注入面；
                // tags JSON 数组元素带引号，LIKE '%\"tag\"%' 精确匹配元素。
                // 方言分支收口 db-core::dialect（返工对照 WSL 发现 #5——模型路由
                // json_extract 在 PG 5002）
                .filter(db_core::dialect::json_text_like(
                    sea_orm::ConnectionTrait::get_database_backend(self.db.read_conn()),
                    "capabilities",
                    "$.tags",
                    task_type,
                ))
                .order_by_asc(db_entities::llm_models::Column::ModelKey)
                .one(self.db.read_conn())
                .await
                .map_err(db_err)?;
            let Some(tagged_model) = tagged else {
                return Err(AppError::Invalid(format!(
                    "供应商 \"{}\" 无 {} 能力模型：请更换供应商或为模型添加 {} 标签",
                    provider.name, task_type, task_type
                )));
            };
            return Ok(Some(tagged_model.id));
        }
        // ② 供应商默认模型：created_at 升序首行
        let first = db_entities::llm_models::Entity::find()
            .filter(db_entities::llm_models::Column::ProviderId.eq(provider_id))
            .filter(db_entities::llm_models::Column::TenantId.eq(tenant_id))
            // llm_models 无 created_at 列——锚定用 model_key 字典序（稳定且确定性）
            .order_by_asc(db_entities::llm_models::Column::ModelKey)
            .one(self.db.read_conn())
            .await
            .map_err(db_err)?;
        let Some(default_model) = first else {
            // P3 文案统一批：域归位（模型解析域错误不再走 1001 参数段——QA-DEF-P2-14
            // 同款漏网收口）+ 句式与 composer 空态引导统一（管理动作指路供应商管理）
            return Err(AppError::ModelUnavailable(format!(
                "供应商 \"{}\" 无可用模型——请在供应商管理为团队添加模型",
                provider.name
            )));
        };
        Ok(Some(default_model.id))
    }

    async fn global_default(&self, tenant_id: Uuid) -> AppResult<Option<Uuid>> {
        // 租户内"至多一个生效行"：default_chat_model_id 自引用列非 NULL 即默认行（规范 12），
        // 过滤 tenant_id 防多租户下行不确定导致串租。
        let row = db_entities::llm_models::Entity::find()
            .filter(db_entities::llm_models::Column::TenantId.eq(tenant_id))
            .filter(db_entities::llm_models::Column::DefaultChatModelId.is_not_null())
            .one(self.db.read_conn())
            .await
            .map_err(db_err)?;
        Ok(row.map(|m| m.id))
    }

    async fn binding(&self, tenant_id: Uuid, model_id: Uuid) -> AppResult<ResolvedModel> {
        let model = db_entities::llm_models::Entity::find_by_id(model_id)
            .one(self.db.read_conn())
            .await
            .map_err(db_err)?
            .filter(|m| m.tenant_id == tenant_id)
            .ok_or(AppError::NotFound)?;
        let provider = db_entities::llm_providers::Entity::find_by_id(model.provider_id)
            .one(self.db.read_conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        let master = self.key.master_key()?;
        let sealed = provider
            .api_key_enc
            .ok_or_else(|| AppError::Invalid("provider 未配置 api_key".into()))?;
        let plain = util::crypto::envelope::open(
            &master,
            &sealed,
            &api_key_aad(model.tenant_id, provider.id),
        )?;
        let api_key = String::from_utf8(plain)
            .map_err(|_| AppError::Invalid("api_key 解密后不是 UTF-8".into()))?;
        let caps = model.capabilities.clone().unwrap_or_default();
        // item 110 低项 2：缺「thinking」键不再静默折叠为 false——三态显式记录
        //（Unknown 保守语义不变：effort/thinking 计划仍降级 Default，但 warn 落日志，
        // 「建档明确 false」与「建档没标」在解析面可区分，便于建档侧补标记）
        let thinking = crate::source::ThinkingCapability::from_caps_json(Some(&caps));
        if thinking == crate::source::ThinkingCapability::Unknown {
            tracing::warn!(
                model_id = %model.id,
                model_key = %model.model_key,
                "llm_models.capabilities 缺 thinking 键（建档未显式标记）：effort/thinking 保守按不可下发降级，请为该模型补 capabilities 标记"
            );
        }
        // item 186 期A：vision 位与 thinking 同构三态化——缺键 warn（保守不可视觉：
        // 带图 run 入口硬拒），「建档明确 false」与「建档没标」可区分。视觉只走远程
        // provider（零本地推理约束），本位仅是建档声明面。
        let vision = crate::source::VisionCapability::from_caps_json(Some(&caps));
        if vision == crate::source::VisionCapability::Unknown {
            tracing::warn!(
                model_id = %model.id,
                model_key = %model.model_key,
                "llm_models.capabilities 缺 vision 键（建档未显式标记）：带图 run 保守按不可视觉拒绝，请为该模型补 capabilities 标记"
            );
        }
        Ok(ResolvedModel {
            model_id: model.id,
            model_key: model.model_key,
            protocol: ProviderProtocol::from_i16(provider.protocol)?,
            base_url: provider.base_url,
            api_key,
            context_window: caps
                .get("context_window")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            thinking,
            vision,
            max_output: caps.get("max_output").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
        })
    }
}
