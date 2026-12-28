use std::sync::Arc;

use llm::{ModelResolver, ModelSource, ProviderProtocol, ResolvedModel};
use uuid::Uuid;

/// 脚本化 ModelSource：无 DB，验证三级解析次序。
struct FakeSource {
    session: Option<Uuid>,
    global: Option<Uuid>,
}

#[async_trait::async_trait]
impl ModelSource for FakeSource {
    async fn session_model(
        &self,
        _tenant_id: Uuid,
        _session_id: Uuid,
    ) -> util::AppResult<Option<Uuid>> {
        Ok(self.session)
    }
    async fn global_default(&self, _tenant_id: Uuid) -> util::AppResult<Option<Uuid>> {
        Ok(self.global)
    }
    async fn binding(&self, _tenant_id: Uuid, model_id: Uuid) -> util::AppResult<ResolvedModel> {
        Ok(ResolvedModel {
            model_id,
            model_key: "test-model".into(),
            protocol: ProviderProtocol::OpenAiCompatible,
            base_url: "https://example.invalid/v1".into(),
            api_key: "sk-test".into(),
            context_window: 128_000,
            thinking: llm::ThinkingCapability::Disabled,
            vision: llm::VisionCapability::Disabled,
            max_output: 8192,
        })
    }
}

fn stub() -> ResolvedModel {
    ResolvedModel {
        model_id: Uuid::nil(),
        model_key: String::new(),
        protocol: ProviderProtocol::OpenAiCompatible,
        base_url: String::new(),
        api_key: String::new(),
        context_window: 0,
        thinking: llm::ThinkingCapability::Disabled,
        vision: llm::VisionCapability::Unknown,
        max_output: 0,
    }
}

#[tokio::test]
async fn request_beats_session_beats_global() {
    let tenant = Uuid::new_v4();
    let (req_id, sess_id, glob_id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let r = ModelResolver::new(Arc::new(FakeSource {
        session: Some(sess_id),
        global: Some(glob_id),
    }));
    let got = r
        .resolve(tenant, Some(req_id), sess_id)
        .await
        .unwrap_or_else(|_| stub());
    assert_eq!(got.model_id, req_id, "请求级优先");
    let got = r
        .resolve(tenant, None, sess_id)
        .await
        .unwrap_or_else(|_| stub());
    assert_eq!(got.model_id, sess_id, "无请求级回落会话级");
    let r2 = ModelResolver::new(Arc::new(FakeSource {
        session: None,
        global: Some(glob_id),
    }));
    let got = r2
        .resolve(tenant, None, Uuid::new_v4())
        .await
        .unwrap_or_else(|_| stub());
    assert_eq!(got.model_id, glob_id, "会话级缺失回落全局默认");
}

#[tokio::test]
async fn all_levels_missing_is_invalid_param() {
    let r = ModelResolver::new(Arc::new(FakeSource {
        session: None,
        global: None,
    }));
    let err = r
        .resolve(Uuid::new_v4(), None, Uuid::new_v4())
        .await
        .map(|_| ())
        .err();
    let env: util::ErrorEnvelope = match err {
        Some(e) => e.into(),
        None => util::ErrorEnvelope {
            code: -1,
            message: String::new(),
            detail: None,
            trace_id: String::new(),
        },
    };
    assert_eq!(env.code, util::ErrorCode::INVALID_PARAM);
}

#[test]
fn protocol_matches_db_column_values() {
    assert_eq!(ProviderProtocol::OpenAiCompatible as i32, 1);
    assert_eq!(ProviderProtocol::Anthropic as i32, 2);
    assert!(ProviderProtocol::from_i16(2).is_ok());
    assert!(ProviderProtocol::from_i16(9).is_err());
}
