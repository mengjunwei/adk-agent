//! ProviderFactory 思考计划经真实 adk-model client 序列化到 HTTP 请求体的回环实证：
//! - OpenAI 协议（`/chat/completions`）：default（不带参）/ off（`reasoning_effort:"none"`）/
//!   low/medium/high（`reasoning_effort` 对应值）五档 body 真实差异，并覆盖白名单内
//!   `gpt-5-*` 与白名单外 `glm-*` model_key 两形态；
//! - Anthropic 协议：default（无 thinking/effort）/ off（`thinking:{type:disabled}`）/
//!   low/medium/high（`output_config.effort`）各档差异。

use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_core::{Content, LlmRequest};
use futures::StreamExt;
use llm::{ProviderFactory, ProviderProtocol, ResolvedModel, ThinkingPlan};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct LoopServer {
    base_url: String,
    bodies: Arc<Mutex<Vec<Value>>>,
    join: tokio::task::JoinHandle<()>,
}

impl Drop for LoopServer {
    fn drop(&mut self) {
        self.join.abort();
    }
}

async fn handle_conn(sock: &mut TcpStream, bodies: &Arc<Mutex<Vec<Value>>>) {
    let mut buf = Vec::with_capacity(8192);
    let mut tmp = [0u8; 8192];
    let header_end = loop {
        let n = match tokio::time::timeout(Duration::from_secs(10), sock.read(&mut tmp)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return,
            Ok(Ok(n)) => n,
        };
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
    };
    let header_txt = String::from_utf8_lossy(&buf[..header_end]).into_owned();
    let mut content_len = 0usize;
    for line in header_txt.lines() {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse::<usize>().unwrap_or(0);
        }
    }
    let total = header_end + 4 + content_len;
    while buf.len() < total {
        let n = match tokio::time::timeout(Duration::from_secs(10), sock.read(&mut tmp)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return,
            Ok(Ok(n)) => n,
        };
        buf.extend_from_slice(&tmp[..n]);
    }
    let body_val: Value = match serde_json::from_slice(&buf[header_end + 4..total]) {
        Ok(v) => v,
        Err(_) => return,
    };
    let is_anthropic = header_txt
        .lines()
        .next()
        .map(|l| l.contains("messages"))
        .unwrap_or(false);
    bodies
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .push(body_val);
    let resp_body = if is_anthropic {
        json!({
            "id": "msg_1", "type": "message", "role": "assistant",
            "content": [{"type": "text", "text": "ok"}],
            "stop_reason": "end_turn", "model": "mock-claude",
            "usage": {"input_tokens": 5, "output_tokens": 2}
        })
        .to_string()
    } else {
        json!({
            "id": "c1", "object": "chat.completion", "created": 1700000000_i64,
            "model": "m",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 5, "completion_tokens": 2, "total_tokens": 7}
        })
        .to_string()
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        resp_body.len()
    );
    let _ = sock.write_all(head.as_bytes()).await;
    let _ = sock.write_all(resp_body.as_bytes()).await;
    let _ = sock.flush().await;
}

async fn spawn_loop_server() -> LoopServer {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("bind 回环监听失败: {e}"));
    let addr = listener.local_addr().unwrap_or_else(|e| panic!("{e}"));
    let bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let bodies_bg = bodies.clone();
    let join = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                continue;
            };
            handle_conn(&mut sock, &bodies_bg).await;
        }
    });
    LoopServer {
        base_url: format!("http://{addr}"),
        bodies,
        join,
    }
}

fn resolved(protocol: ProviderProtocol, model_key: &str, base_url: &str) -> ResolvedModel {
    resolved_with_thinking(protocol, model_key, base_url, true)
}

fn resolved_with_thinking(
    protocol: ProviderProtocol,
    model_key: &str,
    base_url: &str,
    thinking: bool,
) -> ResolvedModel {
    ResolvedModel {
        model_id: uuid::Uuid::now_v7(),
        model_key: model_key.into(),
        protocol,
        base_url: base_url.into(),
        api_key: "sk-loopback-test".into(),
        context_window: 128_000,
        thinking: if thinking {
            llm::ThinkingCapability::Enabled
        } else {
            llm::ThinkingCapability::Disabled
        },
        vision: llm::VisionCapability::Disabled,
        max_output: 8192,
    }
}

async fn send_plan(m: &ResolvedModel, plan: ThinkingPlan, server: &LoopServer) -> Value {
    let before = server
        .bodies
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .len();
    let client = ProviderFactory::build_with_thinking_plan(m, plan)
        .unwrap_or_else(|e| panic!("provider 构造失败: {e}"));
    let mut req = LlmRequest::new(&m.model_key, vec![Content::new("user").with_text("hi")]);
    // 与 agent before_model_callback 同源：Level 写 typed config.effort，Default/Off 不写
    if let Some(e) = plan.request_effort() {
        let mut cfg = req.config.clone().unwrap_or_default();
        cfg.effort = Some(e);
        req.config = Some(cfg);
    }
    let mut stream = client
        .generate_content(req, false)
        .await
        .unwrap_or_else(|e| panic!("generate 失败: {e}"));
    while let Some(next) = stream.next().await {
        next.unwrap_or_else(|e| panic!("流错误: {e}"));
    }
    let bodies = server.bodies.lock().unwrap_or_else(|p| p.into_inner());
    assert!(bodies.len() > before, "回环 mock 应抓到新 HTTP 请求");
    bodies[before].clone()
}

fn non_msg_keys(body: &Value) -> Value {
    let mut o = body.as_object().cloned().unwrap_or_default();
    o.remove("messages");
    o.remove("model");
    o.remove("max_tokens");
    o.remove("max_completion_tokens");
    Value::Object(o)
}

#[tokio::test]
async fn openai_compatible_thinking_bodies_distinct_and_bypass_nonallowlist_gate() {
    let server = spawn_loop_server().await;
    let base = format!("{}/v1", server.base_url);

    // ① 白名单内模型名 gpt-5-* 与 ② 白名单外主流型号 glm-4.6 双测（后者证明 configured 闸放行）
    for model_key in ["gpt-5-mock-qa234", "glm-4.6"] {
        let m = resolved(ProviderProtocol::OpenAiCompatible, model_key, &base);
        let cases = [
            ("default", ThinkingPlan::Default),
            ("off", ThinkingPlan::Off),
            ("low", ThinkingPlan::Level(adk_core::Effort::Low)),
            ("medium", ThinkingPlan::Level(adk_core::Effort::Medium)),
            ("high", ThinkingPlan::Level(adk_core::Effort::High)),
        ];
        let mut shapes = Vec::new();
        for (label, plan) in cases {
            let body = send_plan(&m, plan, &server).await;
            let shape = non_msg_keys(&body);
            match label {
                "default" => {
                    assert!(
                        body.get("reasoning_effort").is_none()
                            && body.get("thinking").is_none()
                            && body.get("reasoning").is_none(),
                        "{model_key} default 必须模型默认不带参: {body}"
                    );
                }
                "off" => {
                    assert_eq!(
                        body["reasoning_effort"],
                        json!("none"),
                        "{model_key} off 必须下发 reasoning_effort=none: {body}"
                    );
                }
                "low" | "medium" | "high" => {
                    assert_eq!(
                        body["reasoning_effort"],
                        json!(label),
                        "{model_key} {label} 必须下发对应 reasoning_effort: {body}"
                    );
                }
                _ => {}
            }
            shapes.push((label, shape));
        }
        for i in 0..shapes.len() {
            for j in (i + 1)..shapes.len() {
                assert_ne!(
                    shapes[i].1, shapes[j].1,
                    "{model_key} 档位 {} 与 {} 请求体形状必须不同",
                    shapes[i].0, shapes[j].0
                );
            }
        }
    }
}

#[tokio::test]
async fn anthropic_thinking_bodies_distinct_off_disabled_and_levels_effort() {
    let server = spawn_loop_server().await;
    let m = resolved(
        ProviderProtocol::Anthropic,
        "claude-sonnet-4-6",
        &server.base_url,
    );
    let cases = [
        ("default", ThinkingPlan::Default),
        ("off", ThinkingPlan::Off),
        ("low", ThinkingPlan::Level(adk_core::Effort::Low)),
        ("medium", ThinkingPlan::Level(adk_core::Effort::Medium)),
        ("high", ThinkingPlan::Level(adk_core::Effort::High)),
    ];
    let mut shapes = Vec::new();
    for (label, plan) in cases {
        let body = send_plan(&m, plan, &server).await;
        let shape = non_msg_keys(&body);
        match label {
            "default" => {
                assert!(
                    body.get("thinking").is_none() && body.get("output_config").is_none(),
                    "Anthropic default 不带 thinking/output_config: {body}"
                );
            }
            "off" => {
                assert_eq!(
                    body["thinking"],
                    json!({"type": "disabled"}),
                    "Anthropic off 关闭 thinking 块: {body}"
                );
                assert!(
                    body.get("output_config").is_none(),
                    "Anthropic off 不附 effort（避免触发 adaptive）: {body}"
                );
            }
            "low" | "medium" | "high" => {
                assert_eq!(
                    body["output_config"]["effort"],
                    json!(label),
                    "Anthropic {label} 下发 output_config.effort: {body}"
                );
            }
            _ => {}
        }
        shapes.push((label, shape));
    }
    for i in 0..shapes.len() {
        for j in (i + 1)..shapes.len() {
            assert_ne!(
                shapes[i].1, shapes[j].1,
                "Anthropic 档位 {} 与 {} 请求体形状必须不同",
                shapes[i].0, shapes[j].0
            );
        }
    }
}

/// 评审 ③b ① 返工面回归锁：不支持 effort/thinking 的型号（`claude-sonnet-4-5-*`、
/// `claude-3-5-*` 目录 Unsupported；`gpt-4o` capabilities.thinking=false）在
/// low/medium/high/off 任意档位下 HTTP body 都不得出现 `output_config`/`reasoning_effort`/
/// `thinking`；目录外 Unknown（glm-4.6）与支持型号（gpt-5-*）仍按档位正常带参；
/// Default 档对所有型号均干净不带参。
#[tokio::test]
async fn unsupported_and_nonthinking_models_never_receive_effort_params() {
    let server = spawn_loop_server().await;
    let levels = [
        ("default", ThinkingPlan::Default),
        ("off", ThinkingPlan::Off),
        ("low", ThinkingPlan::Level(adk_core::Effort::Low)),
        ("medium", ThinkingPlan::Level(adk_core::Effort::Medium)),
        ("high", ThinkingPlan::Level(adk_core::Effort::High)),
    ];

    // ① Anthropic 目录 Unsupported 型号：任何档位不得带 output_config.effort / thinking
    for model_key in ["claude-sonnet-4-5-20250929", "claude-3-5-sonnet-20241022"] {
        let m = resolved(ProviderProtocol::Anthropic, model_key, &server.base_url);
        for (label, plan) in levels {
            let body = send_plan(&m, plan, &server).await;
            assert!(
                body.get("output_config").is_none(),
                "Anthropic {model_key} {label} 不得下发 output_config.effort: {body}"
            );
            assert!(
                body.get("thinking").is_none(),
                "Anthropic {model_key} {label} 不得下发 thinking 控制参数: {body}"
            );
        }
    }

    // ② OpenAI 非思考型号（capabilities.thinking=false）：任何档位不得带 reasoning_effort
    let gpt4o = resolved_with_thinking(
        ProviderProtocol::OpenAiCompatible,
        "gpt-4o",
        &format!("{}/v1", server.base_url),
        false,
    );
    for (label, plan) in levels {
        let body = send_plan(&gpt4o, plan, &server).await;
        assert!(
            body.get("reasoning_effort").is_none() && body.get("thinking").is_none(),
            "OpenAI gpt-4o(thinking:false) {label} 不得下发 reasoning_effort/thinking: {body}"
        );
    }

    // ③ 支持面保持不变：目录外 Unknown（glm-4.6）与支持型号（gpt-5-*）仍按档位带参
    for model_key in ["glm-4.6", "gpt-5-mock-qa234"] {
        let m = resolved(
            ProviderProtocol::OpenAiCompatible,
            model_key,
            &format!("{}/v1", server.base_url),
        );
        for (label, plan) in levels {
            let body = send_plan(&m, plan, &server).await;
            match label {
                "default" => assert!(
                    body.get("reasoning_effort").is_none(),
                    "{model_key} default 保持干净不带参: {body}"
                ),
                "off" => assert_eq!(body["reasoning_effort"], json!("none"), "{model_key} off"),
                "low" | "medium" | "high" => assert_eq!(
                    body["reasoning_effort"],
                    json!(label),
                    "{model_key} {label} 目录外 Unknown/支持型号仍须按档位下发"
                ),
                _ => {}
            }
        }
    }
}
