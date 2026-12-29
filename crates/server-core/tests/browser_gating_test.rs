//! browser 工具集端点探活门控测试（item178 三连败②）——零真实 WebDriver：
//! 死端点（127.0.0.1:1 连接即拒）与环回 stub（手工 HTTP 应答 W3C /status 形态）
//! 两形态闭环：未就绪不挂载（模型不再白选 browser_* 空壳）、就绪全档挂载、
//! kill switch 直接缺席。真机导航回归在 browser_real_machine_test.rs（需真驱动）。
use std::sync::Arc;

use server_core::mount_browser_toolset;
use util::{AppError, AppResult};

fn section(enabled: bool, webdriver_url: &str) -> config::BrowserSection {
    config::BrowserSection {
        enabled,
        browser_type: "chrome".into(),
        headless: true,
        webdriver_url: webdriver_url.into(),
        user_agent: None,
    }
}

/// 环回 WebDriver stub：任意请求一律回 200 + W3C /status JSON（探活只看 2xx）。
async fn stub_webdriver() -> AppResult<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| AppError::Internal(format!("stub 绑定失败：{e}")))?;
    let addr = listener
        .local_addr()
        .map_err(|e| AppError::Internal(format!("stub 地址读取失败：{e}")))?;
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            // 先读后答（GET /status 单段即达；读零字节=客户端先关，跳过应答）
            let mut buf = [0u8; 2048];
            let n = match sock.read(&mut buf).await {
                Ok(n) => n,
                Err(_) => continue,
            };
            if n == 0 {
                continue;
            }
            let body = r#"{"value":{"ready":true,"message":"stub"}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    Ok(format!("http://{addr}"))
}

/// 只读上下文桩（工具枚举最小形态，tools tests CaptureCtx 同款）。
struct ProbeCtx {
    content: adk_core::Content,
}

impl ProbeCtx {
    fn new() -> Self {
        Self {
            content: adk_core::Content::new("user"),
        }
    }
}

#[async_trait::async_trait]
impl adk_core::ReadonlyContext for ProbeCtx {
    fn invocation_id(&self) -> &str {
        "inv"
    }
    fn agent_name(&self) -> &str {
        "root"
    }
    fn user_id(&self) -> &str {
        "u"
    }
    fn app_name(&self) -> &str {
        "t"
    }
    fn session_id(&self) -> &str {
        "s"
    }
    fn branch(&self) -> &str {
        ""
    }
    fn user_content(&self) -> &adk_core::Content {
        &self.content
    }
}

/// kill switch 直接缺席（零探活零装配——既有口径不变）。
#[tokio::test]
async fn disabled_section_mounts_nothing() -> AppResult<()> {
    let stub = stub_webdriver().await?;
    let ts = mount_browser_toolset(&section(false, &stub), None).await;
    assert!(ts.is_none(), "enabled=false 必须零挂载（即使端点就绪）");
    Ok(())
}

/// 端点不可达 → 不挂载（item178 门控主断言：旧口径 fail-open 挂空壳，模型
/// 白选 browser_* 吃 tool.internal (tool.legacy) 浪费轮次——实录 07:45:45Z）。
#[tokio::test]
async fn unreachable_webdriver_gates_toolset_off() -> AppResult<()> {
    let ts = mount_browser_toolset(&section(true, "http://127.0.0.1:1"), None).await;
    assert!(ts.is_none(), "WebDriver 端点死 → 工具集必须缺席");
    Ok(())
}

/// 端点就绪 → 全档挂载且 browser_navigate 在册（工具面与部署事实一致）。
#[tokio::test]
async fn ready_webdriver_mounts_full_toolset() -> AppResult<()> {
    let stub = stub_webdriver().await?;
    let ts = mount_browser_toolset(&section(true, &stub), None)
        .await
        .ok_or_else(|| AppError::Internal("WebDriver stub 就绪却拒绝挂载".into()))?;
    let tools = adk_core::Toolset::tools(ts.as_ref(), Arc::new(ProbeCtx::new()))
        .await
        .map_err(|e| AppError::Internal(format!("工具枚举失败：{e}")))?;
    let names: std::collections::HashSet<&str> = tools.iter().map(|t| t.name()).collect();
    assert!(
        names.contains("browser_navigate"),
        "就绪形态 browser_navigate 必须在册，实际 {names:?}"
    );
    assert!(
        names.contains("browser_screenshot"),
        "全档工具面必须在册，实际 {names:?}"
    );
    assert!(
        !names.contains("browser_evaluate_js") && !names.contains("browser_file_upload"),
        "危险面永不挂载（上游结构锁死口径不因门控松动），实际 {names:?}"
    );
    Ok(())
}
