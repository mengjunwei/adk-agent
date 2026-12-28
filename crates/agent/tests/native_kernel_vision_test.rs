//! item 186 期A 视觉门控测试：vision 位消费链（入口硬拒 / 放行 / 非图附件不受影响）。
//! 全离线假模型（ScriptedLlm / 本文件本地 provider），零外部 LLM 调用。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::time::Duration;

use adk_core::{Llm, OnConflict, Part, RunState};
use adk_model::{ScriptedLlm, ScriptedResponse};
use agent::native_kernel::{NativeModelProvider, NativeModelSpec};
use uuid::Uuid;

use harness::*;

/// 视觉位可配置的本地 provider（harness MapModelProvider 恒 vision:true，本文件
/// 需要在同一夹具上构造 vision=false 形态——验入口门拒绝与防线装配）。
struct VisionModelProvider {
    model: Arc<dyn Llm>,
    vision: bool,
}

impl std::fmt::Debug for VisionModelProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VisionModelProvider")
            .field("vision", &self.vision)
            .finish()
    }
}

#[async_trait::async_trait]
impl NativeModelProvider for VisionModelProvider {
    async fn resolve_model(
        &self,
        _t: Uuid,
        _s: Uuid,
        _o: Option<Uuid>,
    ) -> util::AppResult<NativeModelSpec> {
        let digest = format!("vision-model-{}", self.vision);
        Ok(NativeModelSpec {
            model: self.model.clone(),
            model_id: Uuid::nil(),
            context_window: 128_000,
            thinking_effort: None,
            vision: self.vision,
            pre_model_guard: None,
            provider_digest: digest,
        })
    }
}

fn png_bytes() -> Vec<u8> {
    // 1×1 PNG（magic + IHDR/IDAT/IEND 完整最小图，agent 夹具的 attachments 走
    // 无 image feature 的直通路径——字节原样进 InlineData，这里只验门控不验解码）
    b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0aIDATx\x9cc\x00\x01\x00\x00\x05\x00\x01\r\n-\xb4\x00\x00\x00\x00IEND\xaeB`\x82".to_vec()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vision_gate_rejects_image_attachment_for_non_vision_model() {
    let mock = Arc::new(ScriptedLlm::new(
        "no-vision-llm",
        vec![ScriptedResponse::text("never")],
    ));
    let models: Arc<dyn NativeModelProvider> = Arc::new(VisionModelProvider {
        model: mock.clone() as Arc<dyn Llm>,
        vision: false,
    });
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores_a.clone(), models, true, None);

    let mut input = run_input("vision-d1", "看图");
    input.attachments.push(attachments::AttachmentInput {
        id: Uuid::now_v7(),
        filename: "shot.png".into(),
        mime_type: "image/png".into(),
        bytes: png_bytes(),
    });
    let sub = control_submit(&fx, &cfg, tenant, team, owner, session, &input).await;
    // 入口门拒绝：run Failed 终态 + 错误文案指路换视觉模型；模型零调用
    wait_until(
        "vision=false 带图 run Failed",
        Duration::from_secs(10),
        || {
            let runs = stores_a.inner_runs.clone();
            let id = sub.durable_run_id.clone();
            async move {
                matches!(
                    runs.get(&id).await,
                    Ok(Some(r)) if r.state == RunState::Failed
                )
            }
        },
    )
    .await;
    let rec = stores_a
        .inner_runs
        .get(&sub.durable_run_id)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| panic!("run record missing"));
    let err = rec.error.as_deref().unwrap_or("");
    assert!(err.contains("不支持图片输入"), "错误文案指路：{err}");
    assert_eq!(
        mock.requests().len(),
        0,
        "入口门在模型调用前拒绝，零 provider 流量"
    );

    // 对照：同一非视觉模型 + 纯文本附件 → 正常通过（门只对 image/* 生效）
    let llm = mock.clone();
    let session2 = fx.session(tenant, owner).await;
    let mut text_input = run_input("vision-d1-text", "读文本附件");
    text_input.attachments.push(attachments::AttachmentInput {
        id: Uuid::now_v7(),
        filename: "note.txt".into(),
        mime_type: "text/plain".into(),
        bytes: b"TEXT-BODY-OK".to_vec(),
    });
    let sub2 = control_submit(&fx, &cfg, tenant, team, owner, session2, &text_input).await;
    wait_until(
        "非图附件 run Completed",
        Duration::from_secs(10),
        || {
            let runs = stores_a.inner_runs.clone();
            let id = sub2.durable_run_id.clone();
            async move {
                matches!(
                    runs.get(&id).await,
                    Ok(Some(r)) if r.state == RunState::Completed
                )
            }
        },
    )
    .await;
    let all_text: String = llm
        .requests()
        .into_iter()
        .flat_map(|r| r.contents)
        .flat_map(|c| c.parts)
        .filter_map(|p| match p {
            Part::Text { text } => Some(text),
            _ => None,
        })
        .collect();
    assert!(
        all_text.contains("TEXT-BODY-OK"),
        "文本附件照常归一化：{all_text}"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vision_model_with_image_attachment_reaches_model() {
    let mock = Arc::new(ScriptedLlm::new(
        "vision-llm",
        vec![ScriptedResponse::text("图里是 1×1 像素")],
    ));
    let models: Arc<dyn NativeModelProvider> = Arc::new(VisionModelProvider {
        model: mock.clone() as Arc<dyn Llm>,
        vision: true,
    });
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores_a.clone(), models, true, None);

    let mut input = run_input("vision-ok", "看图");
    input.attachments.push(attachments::AttachmentInput {
        id: Uuid::now_v7(),
        filename: "shot.png".into(),
        mime_type: "image/png".into(),
        bytes: png_bytes(),
    });
    let sub = control_submit(&fx, &cfg, tenant, team, owner, session, &input).await;
    wait_until(
        "vision=true 带图 run Completed",
        Duration::from_secs(10),
        || {
            let runs = stores_a.inner_runs.clone();
            let id = sub.durable_run_id.clone();
            async move {
                matches!(
                    runs.get(&id).await,
                    Ok(Some(r)) if r.state == RunState::Completed
                )
            }
        },
    )
    .await;
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 1, "带图 run 恰一次模型调用");
    let image_parts = reqs[0]
        .contents
        .iter()
        .flat_map(|c| c.parts.iter())
        .filter(|p| matches!(p, Part::InlineData { .. }))
        .count();
    assert!(image_parts >= 1, "图片 InlineData 进入模型请求上下文");

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

/// submit 收口（ClusterFixture.node_control + submit 的样板包装——三个用例共用）。
async fn control_submit(
    fx: &ClusterFixture,
    cfg: &agent::native_kernel::NativeKernelConfig,
    tenant: Uuid,
    team: Uuid,
    owner: Uuid,
    session: Uuid,
    input: &agent::RunInput,
) -> agent::native_kernel::SubmittedNativeRun {
    let control = fx.node_control(cfg, fx.stores().await);
    control
        .submit(tenant, team, owner, session, input, OnConflict::Reject)
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"))
}
