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

    let att_id = Uuid::now_v7();
    let att = attachments::AttachmentInput {
        id: att_id,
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
    // item 316 G2：steer 图片首次获得与 run 同款锚（apply_attachment_anchor 单源）
    let mut anchored = false;
    for c in &reqs[1].contents {
        for part in &c.parts {
            if let Part::InlineData {
                mime_type,
                uri,
                annotations,
                ..
            } = part
                && mime_type.starts_with("image/")
            {
                anchored = true;
                assert_eq!(
                    uri.as_deref(),
                    Some(format!("adk-attachment://{att_id}").as_str()),
                    "steer 图片 uri 锚"
                );
                let ann = annotations
                    .as_ref()
                    .unwrap_or_else(|| panic!("steer 图片应注锚"));
                assert_eq!(ann["fileId"], att_id.to_string());
                assert!(
                    ann.get("adkVision").is_some(),
                    "image 带 adkVision 键：{ann}"
                );
            }
        }
    }
    assert!(anchored, "steer 图片 InlineData 应带锚");

    // G2 落库面：steer 投递内容由 native 内核落为 USER 行（实测 kind=MESSAGE；G6 扫描面
    // `ANCHOR_SCAN_KINDS = MESSAGE ∪ STEER` 覆盖）——text 含标记行 ∧ meta.parts 带
    // InlineData 锚（session_ids_of_row 的 text 预筛 + meta 锚精确命中两条件同时满足）。
    let rows = fx
        .transcript_reader()
        .read(session, 0, 200)
        .await
        .unwrap_or_else(|e| panic!("transcript read: {e}"));
    let marker = format!("[附件 file {att_id}: image/png]");
    let anchored_user_row = rows.iter().find(|r| {
        (r.kind == transcript::EventKind::MESSAGE || r.kind == transcript::EventKind::STEER)
            && r.role == Some(transcript::EventRole::USER)
            && r.text.as_deref().is_some_and(|t| t.contains(&marker))
            && r.meta
                .as_ref()
                .and_then(|m| m.get("parts"))
                .and_then(|p| p.as_array())
                .is_some_and(|parts| {
                    parts.iter().any(|p| {
                        p.get("mime_type").is_some()
                            && p.get("data").is_some()
                            && p.get("annotations")
                                .and_then(|a| a.get("fileId"))
                                .and_then(|v| v.as_str())
                                == Some(att_id.to_string().as_str())
                    })
                })
    });
    assert!(
        anchored_user_row.is_some(),
        "steer 附件应落「USER 行（MESSAGE|STEER）∧ text 含标记行 ∧ meta.parts 带 InlineData 锚」——G6 session_ids_of_row 可命中：{rows:?}"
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

/// item 316 G2：steer 携带非图附件（PDF）→ 投递 Content 的非图 InlineData 带
/// annotations{fileId,mime,size,digest} 且 **uri=None**（红线）、无 adkVision。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn steer_with_pdf_attachment_gets_anchor_without_uri() {
    let mock = Arc::new(
        MockLlm::new(
            "steer-pdf-llm",
            vec![
                vec![text_resp("first-round-answer")],
                vec![text_resp("second-round-sees-pdf")],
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
            &run_input("steer-pdf", "首轮问题"),
            OnConflict::Reject,
        )
        .await
        .unwrap_or_else(|e| panic!("submit: {e}"));
    let queue = cfg_queue(&cfg);
    wait_until("run Running", Duration::from_secs(10), || {
        let runs = stores_a.inner_runs.clone();
        let s = session;
        let q = queue.clone();
        async move {
            matches!(
                runs.list(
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

    let pdf = b"%PDF-1.7\nsteer-pdf-bytes\n%%EOF\n".to_vec();
    let att_id = Uuid::now_v7();
    let att = attachments::AttachmentInput {
        id: att_id,
        filename: "steer-doc.pdf".into(),
        mime_type: "application/pdf".into(),
        bytes: pdf.clone(),
    };
    control
        .steer(tenant, owner, session, "看这份补充 PDF".into(), vec![att])
        .await
        .unwrap_or_else(|e| panic!("steer: {e}"));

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
    let mut found = false;
    for c in &reqs[1].contents {
        for part in &c.parts {
            if let Part::InlineData {
                mime_type,
                uri,
                annotations,
                data,
            } = part
                && mime_type == "application/pdf"
            {
                found = true;
                assert!(
                    uri.is_none(),
                    "G2 红线：steer 非图 InlineData 不得设 uri：{uri:?}"
                );
                assert_eq!(data.len(), pdf.len());
                let ann = annotations
                    .as_ref()
                    .unwrap_or_else(|| panic!("steer PDF 应注锚"));
                assert_eq!(ann["fileId"], att_id.to_string());
                assert_eq!(ann["mime"], "application/pdf");
                assert_eq!(ann["size"], pdf.len());
                assert_eq!(ann["digest"].as_str().unwrap_or_default().len(), 64);
                assert!(ann.get("adkVision").is_none(), "非图无 adkVision：{ann}");
            }
        }
    }
    assert!(found, "steer PDF 应作为 InlineData 进入第二次模型请求");

    if let Some(w) = node_a.worker.as_ref() {
        w.abort();
    }
    fx.cleanup().await;
}
