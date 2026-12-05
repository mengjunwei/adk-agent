//! ModelSource 的 DB 实现：llm_models / llm_providers / sessions 三表解析。
use std::sync::Arc;

use sea_orm::entity::prelude::*;
use util::{AppError, AppResult};
use util_crypto::KeyProvider;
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
        // 防御性租户过滤：会话不存在/不属于本租户/已归档一律按"无覆盖"处理（归属校验主责在 session 域）。
        Ok(row
            .filter(|s| s.tenant_id == tenant_id && s.archived_at.is_none())
            .and_then(|s| s.model_id))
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
        let plain = util_crypto::envelope::open(
            &master,
            &sealed,
            &api_key_aad(model.tenant_id, provider.id),
        )?;
        let api_key = String::from_utf8(plain)
            .map_err(|_| AppError::Invalid("api_key 解密后不是 UTF-8".into()))?;
        let caps = model.capabilities.clone().unwrap_or_default();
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
            thinking: caps
                .get("thinking")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            vision: caps
                .get("vision")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            max_output: caps.get("max_output").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
        })
    }
}
