//! 健康轮询纯逻辑测试：不依赖 server-core（probe 用本地 TcpListener 假冒 HTTP 200）。
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

use adk_desktop_lib::startup::{probe_health, wait_for_ready};

fn spawn_http_ok() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("绑定失败: {e}"));
    let addr = listener
        .local_addr()
        .unwrap_or_else(|e| panic!("读取端口失败: {e}"));
    std::thread::spawn(move || {
        if let Ok((mut conn, _)) = listener.accept() {
            let mut buf = [0u8; 256];
            let _ = conn.read(&mut buf); // 读完请求头即可
            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
            let _ = conn.write_all(resp.as_bytes());
        }
    });
    addr
}

#[tokio::test]
async fn probe_health_true_against_local_listener() {
    let addr = spawn_http_ok();
    assert!(probe_health(addr).await, "本地 200 响应必须探测为健康");
}

#[tokio::test]
async fn probe_health_false_without_listener() {
    // 端口 1 保留且无监听：连接被拒绝
    let addr = "127.0.0.1:1"
        .parse()
        .unwrap_or_else(|e| panic!("地址解析失败: {e}"));
    assert!(!probe_health(addr).await);
}

#[tokio::test]
async fn wait_for_ready_times_out_on_dead_port() {
    let addr = "127.0.0.1:1"
        .parse()
        .unwrap_or_else(|e| panic!("地址解析失败: {e}"));
    let ok = wait_for_ready(addr, Duration::from_millis(400)).await;
    assert!(!ok, "无服务端口必须在超时窗口内返回 false");
}

#[tokio::test]
async fn wait_for_ready_succeeds_on_live_service() {
    let addr = spawn_http_ok();
    let ok = wait_for_ready(addr, Duration::from_secs(2)).await;
    assert!(ok, "存活服务必须在窗口内就绪");
}
