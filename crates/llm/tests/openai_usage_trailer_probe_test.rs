//! P2-A3 复现探针（集群批次 2 设计 §A-3「复现探针」步）：provider 流尾 usage
//! 尾帧（`choices: []`）是否在 adk-model 3.1.0 `OpenAICompatible::generate_content`
//! 流式路径产生**第二条**非 partial 终态 LlmResponse。
//!
//! 后续定位结论（DF-5 收口）：transcript 双行与 usage 尾帧无关——是 Runner codec 行
//! （`session-store::store::codec::event_to_row`）与 translate 泵业务行对**同一**终态
//! 事件的二次落库（任何终态模型输出均双行；P1 无尾帧 mock 证据已见双行）。本探针
//! 继续锁定上游单终态 + `with_terminal_usage` 吸收闸语义；translate 侧已停止为模型
//! 输出事件产重复业务行（`crates/agent/src/translate.rs` 头注）。
//!
//! 回放序列 = WSL `p1_mock_llm.py` P5 起 mock usage 尾帧补丁的精确形态（与
//! `.bak-p5qa` diff 实证）：文本增量 → finish 帧（`usage:null`）→
//! `choices:[]` + usage 帧（{prompt_tokens:15, completion_tokens:5, total_tokens:20}）
//! → `[DONE]`。对照序列（P1–P4 无尾帧）与变体（usage 解析失败改道支路）同探。
//!
//! 静态先行结论（本探针钉死的位点面，file:line 见提交信息）：
//! - `openai_compatible.rs:1387-1405` choices 空分支产 `partial=true` usage 响应；
//! - `usage_tracking.rs:21-70` `with_terminal_usage` 把「无 usage 的终态」持为
//!   pending、尾帧到达即合并 yield 一次并 return（吸收闸）；
//! - `llm_agent.rs:5461` 流式循环首个 `turn_complete=true` 即 break，:5466-5519
//!   closing 块仅 last_chunk 为 partial 才补发终态。
//!
//! 探针实测见三用例断言（终态事件数 + 终态是否携带合并 usage）。
use std::io::{Read as _, Write as _};
use std::net::TcpListener;

use adk_core::{Content, Llm, LlmRequest};
use adk_model::openai_compatible::{OpenAICompatible, OpenAICompatibleConfig};
use futures::StreamExt;

/// 单请求 SSE 伪源：accept 一条连接、丢弃请求体、回 canned SSE（connection:
/// close 语义，body 至 EOF）后关闭。127.0.0.1:0 随机端口，零外部依赖。
fn spawn_sse_server(sse_body: String) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("bind: {e}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("addr: {e}"));
    std::thread::spawn(move || {
        let Ok((mut sock, _)) = listener.accept() else {
            return;
        };
        let mut buf = [0u8; 8192];
        let _ = sock.read(&mut buf);
        let resp = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{sse_body}"
        );
        let _ = sock.write_all(resp.as_bytes());
        let _ = sock.flush();
    });
    format!("http://{addr}")
}

/// 文本增量 + finish 帧（`usage:null`）——P1–P4 基线与 P5 形态的公共前缀。
fn sse_prefix() -> String {
    [
        r#"data: {"id":"chatcmpl-probe","object":"chat.completion.chunk","model":"glm-5.3-flash","choices":[{"index":0,"delta":{"role":"assistant","content":"你好"},"finish_reason":null}]}"#,
        r#"data: {"id":"chatcmpl-probe","object":"chat.completion.chunk","model":"glm-5.3-flash","choices":[{"index":0,"delta":{"content":"，世界"},"finish_reason":null}]}"#,
        r#"data: {"id":"chatcmpl-probe","object":"chat.completion.chunk","model":"glm-5.3-flash","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":null}"#,
    ]
    .join("\n\n")
}

/// 回放一条 SSE 序列过 `OpenAICompatible::generate_content(stream=true)`，
/// 返回 (非 partial 终态事件数, 终态 prompt_token_count Option)。
async fn replay(sse_body: &str) -> (usize, Option<i32>) {
    let base = spawn_sse_server(sse_body.to_string());
    let client = OpenAICompatible::new(
        OpenAICompatibleConfig::new("probe-key", "glm-5.3-flash")
            .with_provider_name("qa-mock")
            .with_base_url(base),
    )
    .unwrap_or_else(|e| panic!("client 构造失败: {e}"));
    let request = LlmRequest::new(
        "glm-5.3-flash",
        vec![Content::new("user").with_text("你好，世界")],
    );
    let mut stream = client
        .generate_content(request, true)
        .await
        .unwrap_or_else(|e| panic!("generate_content 失败: {e}"));
    let mut terminals = 0usize;
    let mut terminal_prompt = None;
    while let Some(item) = stream.next().await {
        let response = item.unwrap_or_else(|e| panic!("流内错误: {e}"));
        if !response.partial {
            terminals += 1;
            terminal_prompt = response
                .usage_metadata
                .as_ref()
                .map(|u| u.prompt_token_count);
        }
    }
    (terminals, terminal_prompt)
}

/// 对照（P1–P4 基线，无尾帧）：恰 1 枚非 partial 终态，且不带 usage。
#[tokio::test]
async fn baseline_without_usage_trailer_yields_single_terminal() {
    let body = format!("{}\n\ndata: [DONE]\n\n", sse_prefix());
    let (terminals, prompt) = replay(&body).await;
    assert_eq!(
        terminals, 1,
        "无尾帧基线必须恰 1 枚终态事件（对照锚）：{terminals}"
    );
    assert_eq!(
        prompt, None,
        "基线终态不携带 usage（finish 帧 usage:null）：{prompt:?}"
    );
}

/// P5 形态（QA mock 精确序列，choices=[] usage 尾帧在 finish 后、[DONE] 前）：
/// 断言终态事件数仍为 1 且终态携带合并 usage——`with_terminal_usage` 吸收闸在位
/// （尾帧被合并进持为 pending 的终态后单次 yield；若本断言红，即在上游
/// generate_content 层复现双终态 = QA 双行位点钉死）。
#[tokio::test]
async fn usage_only_trailer_after_finish_still_yields_single_merged_terminal() {
    let body = format!(
        "{}\n\ndata: {{\"id\":\"chatcmpl-probe\",\"object\":\"chat.completion.chunk\",\"choices\":[],\"usage\":{{\"prompt_tokens\":15,\"completion_tokens\":5,\"total_tokens\":20}}}}\n\ndata: [DONE]\n\n",
        sse_prefix()
    );
    let (terminals, prompt) = replay(&body).await;
    assert_eq!(
        terminals, 1,
        "P5 形态（usage 尾帧）在 adk-model 3.1.0 流式路径必须仍恰 1 枚终态事件；>1 = QA 双行位点复现"
    );
    assert_eq!(
        prompt,
        Some(15),
        "终态必须携带尾帧合并的 usage（吸收闸生效证据；None = 尾帧被丢弃改道）：{prompt:?}"
    );
}

/// usage 解析失败改道支路（设计 §A-3 诚实登记嫌疑①）：尾帧 usage 不可解析时
/// choices 空分支直接 continue（openai_compatible.rs:1389-1404 usage None 不
/// yield），流内零额外事件，持为 pending 的终态在 EOF 冲刷——仍恰 1 枚终态。
#[tokio::test]
async fn unparseable_usage_trailer_branch_still_yields_single_terminal() {
    let body = format!(
        "{}\n\ndata: {{\"id\":\"chatcmpl-probe\",\"object\":\"chat.completion.chunk\",\"choices\":[],\"usage\":\"corrupt\"}}\n\ndata: [DONE]\n\n",
        sse_prefix()
    );
    let (terminals, prompt) = replay(&body).await;
    assert_eq!(
        terminals, 1,
        "usage 解析失败支路必须仍恰 1 枚终态事件：{terminals}"
    );
    assert_eq!(prompt, None, "解析失败的尾帧不携带 usage：{prompt:?}");
}
