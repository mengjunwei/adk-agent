//! 黑盒冒烟测试层（真进程）——服务生命期 + 路由面 + 鉴权面的最小真机防线。
//!
//! 与 `serve_test`（进程内装配）互补：本文件启动**编译产物 server.exe 真进程**，
//! 覆盖进程内测试永远踩不到的死亡类——main 入口 / 配置装载 / 信号面 / 长时存活
//! （30 秒强退死亡类，历史 4da479c 同类防线）。
//!
//! ============ 运行手册 ============
//!
//! ```text
//! cargo build -p server -j 2
//! # 注意：测试进程 cwd 是 crates/server-core（非仓库根），相对路径会解析失败——
//! # bash 用 $PWD 展开仓库根绝对路径
//! ADK_SMOKE_BIN=$PWD/target/debug/server.exe cargo test -p server-core --test blackbox_boot_test -j 2 -- --ignored
//! ```
//!
//! - 二进制路径经 `ADK_SMOKE_BIN` 环境变量注入（跨 crate `CARGO_BIN_EXE_` 不可用，
//!   相对 target 路径硬编码不可靠——显式注入是唯一可靠面；`--ignored` 必须经 `--`
//!   透传给测试框架，直接跟在 cargo test 后会被 cargo 拒收）；
//! - 未设变量时本测试 skip（eprintln 提示 + return Ok），保证
//!   `cargo test --workspace` 全绿不受影响；
//! - 断言面不含 LLM 轮（外部依赖）：health 能力清单 / 45s 后再探活 /
//!   auth 链（不存在用户 401 + 2003 信封）/ 鉴权面（无 token 401）。
//
// 局部豁免说明：skip 提示与通过回执必须直达测试控制台（集成测试无全局 tracing
// subscriber，println/eprintln 是唯一出口——任务钦定的 skip 提示形态）；expect 的
// 恐慌即测试失败，与 panic! 断言同语义（项目测试局部 allow 先例）。
#![allow(clippy::print_stdout, clippy::print_stderr, clippy::expect_used)]
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// 手写 HTTP/1.1 客户端（单请求短连接——不引 reqwest 重依赖，serve_test 同款先例）。
async fn http_request(
    addr: &std::net::SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .unwrap_or_else(|e| panic!("连接 {addr} 失败：{e}"));
    let body_bytes = body.unwrap_or("");
    let req = format!(
        "{method} {path} HTTP/1.1\r\nhost: {addr}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body_bytes}",
        body_bytes.len()
    );
    stream.write_all(req.as_bytes()).await.expect("写请求失败");
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.expect("读响应失败");
    let text = String::from_utf8_lossy(&buf).to_string();
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    (status, text)
}

/// 轮询探活直到 health 200 或超时（返回最后一次响应供失败诊断）。
async fn wait_health(
    addr: &std::net::SocketAddr,
    deadline: Duration,
) -> Result<(u16, String), String> {
    let started = std::time::Instant::now();
    let mut last = String::new();
    while started.elapsed() < deadline {
        match tokio::net::TcpStream::connect(addr).await {
            Ok(_) => {
                let (status, body) = http_request(addr, "GET", "/api/health", None).await;
                if status == 200 {
                    return Ok((status, body));
                }
                last = format!("status={status} body={body}");
            }
            Err(e) => last = format!("connect 失败：{e}"),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    Err(format!("health 轮询超时（{deadline:?}），最后状态：{last}"))
}

/// 探测一个空闲 TCP 端口（bind :0 取号后释放——写进配置给子进程用；存在极小
/// 竞态窗口，被抢时 health 轮询会超时并给出诊断）。
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind :0 失败")
        .local_addr()
        .expect("local_addr 失败")
        .port()
}

/// 黑盒冒烟主链：启动 → health → 45s 存活（30s 强退死亡类防线）→ auth 401 信封 →
/// 鉴权面 401 → kill 断言退出。`#[ignore]`：显式 `cargo test --ignored` 运行
/// （见文件头运行手册），常规 workspace 全量测试不跑（45s 等待 + 依赖编译产物）。
#[tokio::test]
#[ignore = "黑盒冒烟需先编译产物：cargo build -p server 后经 ADK_SMOKE_BIN 注入路径（见文件头运行手册）"]
async fn blackbox_boot_health_auth_lifecycle() {
    // —— 二进制路径注入（缺变量 skip，不失败）——
    let Ok(bin) = std::env::var("ADK_SMOKE_BIN") else {
        eprintln!(
            "SKIP：未设 ADK_SMOKE_BIN。运行方式：cargo build -p server && \
             ADK_SMOKE_BIN=$PWD/target/debug/server.exe cargo test -p server-core \
             --test blackbox_boot_test -- --ignored"
        );
        return;
    };
    let bin = std::path::PathBuf::from(&bin);
    assert!(
        bin.exists(),
        "ADK_SMOKE_BIN 指定的二进制不存在：{}（先 cargo build -p server）",
        bin.display()
    );

    // —— 临时环境：目录 / 端口 / 配置 ——
    let dir = tempfile::tempdir().expect("临时目录创建失败");
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).expect("data 目录创建失败");
    let port = free_port();
    // Windows 反斜杠破坏 sqlite URL 解析，统一正斜杠（db-core 同款口径）
    let dsn = format!(
        "sqlite:///{}/data.db?mode=rwc",
        data_dir.display().to_string().replace('\\', "/")
    );
    let config_path = dir.path().join("smoke.toml");
    std::fs::write(
        &config_path,
        format!(
            "[server]\nlisten = \"127.0.0.1:{port}\"\n\n[database]\nbackend = \"sqlite\"\ndsn = \"{dsn}\"\n"
        ),
    )
    .expect("临时配置写入失败");
    let addr: std::net::SocketAddr = format!("127.0.0.1:{port}")
        .parse()
        .expect("监听地址解析失败");

    // —— 启动真进程（独立 env 注入，不污染测试进程；piped 捕获输出供诊断）——
    let mut child: Child = Command::new(&bin)
        .arg("--config")
        .arg(&config_path)
        .current_dir(dir.path())
        .env("ADK_MASTER_KEY", "0102".repeat(16)) // hex 32B 主密钥（hex 32 字节）
        .env("ADK_DATA_DIR", data_dir.display().to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("server 进程启动失败（{}）：{e}", bin.display()));

    // 进程存活守卫：任何断言失败路径都必须 kill 子进程（防孤儿进程占端口）
    let result = run_smoke_assertions(&mut child, addr).await;

    // —— 关停：kill（Windows TerminateProcess）+ 断言退出 ——
    let exit = child.kill().and_then(|_| child.wait());
    // 输出读出（wait 后管道已关，read_to_string 拿全量）供失败诊断
    let mut stderr_text = String::new();
    if let Some(mut out) = child.stderr.take() {
        let _ = out.read_to_string(&mut stderr_text);
    }
    match (result, exit) {
        (Ok(()), Ok(status)) => {
            // kill 后 wait 拿到终止状态即"可关停"断言（强退死亡类的补面：
            // 进程退出码不可控——kill 语义下非 0 属预期，只断言已退出）
            let _ = status.code();
            println!("黑盒冒烟通过：45s 存活 + 路由/鉴权面 + 关停正常");
        }
        (Err(msg), exit_res) => {
            panic!(
                "黑盒冒烟失败：{msg}\n=== server stderr ===\n{stderr_text}\n=== exit ===\n{exit_res:?}"
            );
        }
        (Ok(()), Err(e)) => {
            panic!("黑盒冒烟断言通过但进程收尾异常：{e}\n=== server stderr ===\n{stderr_text}");
        }
    }
}

/// 断言链主体（独立函数：失败时外层仍能 kill 子进程收尾）。
async fn run_smoke_assertions(child: &mut Child, addr: std::net::SocketAddr) -> Result<(), String> {
    // 1) 启动轮询：health 200 + 能力清单（上限 30s——首启含迁移）
    let (_, body) = wait_health(&addr, Duration::from_secs(30))
        .await
        .map_err(|e| format!("阶段1 启动探活失败：{e}"))?;
    if !body.contains("\"capabilities\"") {
        return Err(format!("health 响应缺能力清单：{body}"));
    }
    if !(body.contains("\"agent\"") && body.contains("\"auth\"")) {
        return Err(format!("agent/auth 恒开能力缺失：{body}"));
    }
    // 阶段间存活检查（进程早死即失败，给出明确诊断）
    if let Ok(Some(_)) = child.try_wait() {
        return Err("阶段1 后进程已退出（30s 强退死亡类回归——启动即死）".into());
    }

    // 2) 45 秒存活等待：覆盖"30 秒左右静默死亡"历史类（4da479c 同类防线）
    tokio::time::sleep(Duration::from_secs(45)).await;
    if let Ok(Some(status)) = child.try_wait() {
        return Err(format!("45s 窗口内进程死亡（强退死亡类回归）：{status:?}"));
    }
    let (status, body) = http_request(&addr, "GET", "/api/health", None).await;
    if status != 200 {
        return Err(format!("45s 后 health 失活：status={status} body={body}"));
    }

    // 3) auth 链活：不存在用户登录 → 401 + 2003 BAD_CREDENTIAL 信封（防探测统一文案）
    let (status, body) = http_request(
        &addr,
        "POST",
        "/api/auth/login",
        Some(r#"{"username":"nosuch-smoke-user","password":"wrong"}"#),
    )
    .await;
    if status != 401 {
        return Err(format!("login 应 401（不存在用户），实际 {status}：{body}"));
    }
    if !body.contains("2003") || !body.contains("用户名或密码错误") {
        return Err(format!("login 401 信封应为 2003 防探测文案：{body}"));
    }

    // 4) 鉴权面：无 token 访问受保护资源 → 401 + 2001 UNAUTHENTICATED
    //（组织基座起列表在团队域下——单查子路径同样 Auth 先行）
    let (status, body) = http_request(
        &addr,
        "GET",
        "/api/sessions/00000000-0000-0000-0000-000000000000",
        None,
    )
    .await;
    if status != 401 {
        return Err(format!("无 token sessions 应 401，实际 {status}：{body}"));
    }
    if !body.contains("2001") {
        return Err(format!("sessions 401 信封应为 2001：{body}"));
    }
    Ok(())
}
