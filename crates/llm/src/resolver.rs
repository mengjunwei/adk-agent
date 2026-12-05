//! 三级解析编排：请求 model_id → 会话设置 → 全局默认（设计 §1.2）。
use std::sync::Arc;

use util::{AppError, AppResult};
use uuid::Uuid;

use crate::source::{ModelSource, ResolvedModel};

pub struct ModelResolver {
    source: Arc<dyn ModelSource>,
}

impl ModelResolver {
    pub fn new(source: Arc<dyn ModelSource>) -> Self {
        Self { source }
    }

    /// 三级解析；全部缺失返回 1001（`ErrorCode::INVALID_PARAM`）。
    pub async fn resolve(
        &self,
        tenant_id: Uuid,
        request_model: Option<Uuid>,
        session_id: Uuid,
    ) -> AppResult<ResolvedModel> {
        let picked = match request_model {
            Some(m) => Some(m),
            None => match self.source.session_model(tenant_id, session_id).await? {
                Some(m) => Some(m),
                None => self.source.global_default(tenant_id).await?,
            },
        };
        let model_id = picked
            .ok_or_else(|| AppError::Invalid("无可用模型：请求/会话/全局三级均未指定".into()))?;
        self.source.binding(tenant_id, model_id).await
    }
}
