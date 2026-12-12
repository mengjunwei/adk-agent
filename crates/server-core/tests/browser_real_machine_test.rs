//! adk-browser 真机流程测试（#[ignore]——要 WebDriver 端点，CI 不跑）：
//! 先启动驱动（本机 msedgedriver 或 chromedriver）：`--port=4444`，
//! 再 `cargo test -p server-core --features sandbox --test browser_real_machine_test -- --ignored --test-threads=1 --nocapture`
//! 引擎经 `ADK_TEST_BROWSER`（chrome|edge|firefox，默认 chrome）选取。
//!
//! 与 web_fetch 对照的反爬回归：真浏览器 UA/指纹对百度直接拿完整页
//!（JS 壳在 web_fetch 是死路，在浏览器里只是正常跳转）。
use std::sync::Arc;

use util::{AppError, AppResult};

fn map_err(e: impl std::fmt::Display) -> AppError {
    AppError::Internal(format!("browser 真机调用失败：{e}"))
}

#[tokio::test]
#[ignore = "真机流程：要 WebDriver 端点（msedgedriver/chromedriver --port=4444），手动 --ignored 运行"]
async fn browser_navigates_baidu_and_reads_title() -> AppResult<()> {
    let engine = match std::env::var("ADK_TEST_BROWSER")
        .unwrap_or_default()
        .as_str()
    {
        "edge" => adk_browser::BrowserType::Edge,
        "firefox" => adk_browser::BrowserType::Firefox,
        _ => adk_browser::BrowserType::Chrome,
    };
    let cfg = adk_browser::BrowserConfig::new()
        .browser(engine)
        .headless(true);
    let session = Arc::new(adk_browser::BrowserSession::new(cfg));
    session.start().await.map_err(map_err)?;
    session
        .navigate("https://www.baidu.com/")
        .await
        .map_err(map_err)?;
    let title = session.title().await.map_err(map_err)?;
    let url = session.current_url().await.map_err(map_err)?;
    tracing::info!(%title, %url, "真浏览器导航完成");
    let _ = session.stop().await;
    assert!(
        title.contains("百度一下"),
        "真浏览器应拿到完整页标题（反爬回归锁），实际 title={title}"
    );
    Ok(())
}
