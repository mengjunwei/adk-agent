//! item 186 期B B3 steer 多模态测试：运行中 steer 携带图片附件 → 桥投递 Content
//! 含归一化图片 part → 模型请求可见。 Returned/滞留转 follow-up 路径的附件随
//! RunInput 走完整 run 链。全离线假模型（chunk_delay 制造活跃窗口）。

#![cfg(feature = "native-kernel")]

#[path = "native_kernel_harness/mod.rs"]
mod harness;

use std::sync::Arc;
use std::time::Duration;

use adk_core::{Llm, OnConflict, Part, RunFilter, RunState};
use agent::native_kernel::NativeModelProvider;
use llm::test_support::MockLlm;
use uuid::Uuid;

use harness::*;

fn png_bytes() -> Vec<u8> {
    b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0aIDATx\x9cc\x00\x01\x00\x00\x05\x00\x01\r\n-\xb4\x00\x00\x00\x00IEND\xaeB`\x82".to_vec()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_with_image_attachment_reaches_model_midrun() {
    // 首轮流式 chunk 间隔 120ms 留足窗口投 steer；第二轮（同 run steer 注入后的
    // 下一次模型调用）输出确认答复。
    let mock = Arc::new(
        MockLlm::new(
            "steer-mm-llm",
            vec![
                vec![text_resp("first-round-answer")],
                vec![text_resp("second-round-sees-image")],
            ],
        )
        .with_chunk_delay(Duration::from_millis(120)),
    );
    let models: Arc<dyn NativeModelProvider> =
        Arc::new(MapModelProvider::with_default(mock.clone() as Arc<dyn Llm>));
    let toolset = build_registry(Vec::new());
    let fx = ClusterFixture::new(toolset).await;
    let (tenant, team, owner) = fx.add_tenant().await;
    let session = fx.session(tenant, owner).await;
    let cfg = simple_cfg();
    let stores_a = fx.stores().await;
    let node_a = fx.spawn_node(&cfg, stores_a.clone(), models, true, None);
    let control = fx.node_control(&cfg, fx.stores().await);

    control
        .submit(
            tenant,
            team,
            owner,
            session,
            &run_input("steer-mm", "首轮问题"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    // 等首轮进入 Running（steer 需活跃 run）
    let queue = cfg_queue(&cfg);
    wait_until("run Running", Duration::from_secs(10), || {
        let runs = stores_a.inner_runs.clone();
        let s = session;
        let q = queue.clone();
        async move {
            matches!(
                runs
                    .list(
                        RunFilter::default()
                            .queue(q)
                            .session_id(s.to_string())
                            .states([RunState::Running])
                            .limit(1),
                    )
                    .await,
                Ok(v) if !v.is_empty()
            )
        }
    })
    .await;

    let att = attachments::AttachmentInput {
        id: Uuid::now_v7(),
        filename: "steer-shot.png".into(),
        mime_type: "image/png".into(),
        bytes: png_bytes(),
    };
    control
        .steer(tenant, owner, session, "看这张补充图".into(), vec![att])
        .await
        .unwrap_or_else(|e| panic!("steer: {e}"));

    // steer 投递后同 run 内的第二次模型调用应含图片 InlineData
    wait_until(
        "第二次模型调用到达",
        Duration::from_secs(15),
        || {
            let m = mock.clone();
            async move { m.recorded().len() >= 2 }
        },
    )
    .await;
    let reqs = mock.recorded();
    let second_has_image = reqs[1].contents.iter().any(|c| {
        c.parts.iter().any(
            |p| matches!(p, Part::InlineData { mime_type, .. } if mime_type.starts_with("image/")),
        )
    });
    assert!(
        second_has_image,
        "steer 图片经归一化注入投递 Content 并进入模型请求"
    );

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}

/// 单条最终文本响应（MockLlm 脚本元素——final_text 语义：turn_complete）。
fn text_resp(t: &str) -> adk_core::LlmResponse {
    let mut r = adk_core::LlmResponse::new(adk_core::Content::new("model").with_text(t));
    r.turn_complete = true;
    r
}

/// 读 cfg.queue（harness simple_cfg 的队列名——wait_until 闭包内借用辅助）。
fn cfg_queue(cfg: &agent::native_kernel::NativeKernelConfig) -> String {
    cfg.queue.clone()
}
