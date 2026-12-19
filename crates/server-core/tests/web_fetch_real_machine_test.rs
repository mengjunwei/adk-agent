//! web_fetch 真机流程测试（#[ignore]——触真实外网，CI 不跑）：
//! `cargo test -p server-core --features sandbox --test web_fetch_real_machine_test -- --ignored --test-threads=1 --nocapture`
//!
//! **必须 --test-threads=1**：llm test-support 的 mock 是进程级全局注册，
//! 并发跑会互踩脚本（实测 3 用例并行必挂、串行全过）。
//! 网络段全真（DNS 解析/HTTPS 抓取/rustls 握手），模型段走 llm test-support
//! mock（真机网络验证不消耗 provider 配额）。与 sandbox feature 无关，本文件
//! 按全功能装配口径带 sandbox。
use std::sync::Arc;

use builtin_tools::WebFetcher;
use sea_orm::ActiveModelTrait;
use server_core::web_fetch::WebFetchBridge;
use util::{AppError, AppResult};

/// 日志截断助手（tracing 结构化字段不吃超长正文）。
fn trunc_for_log(s: &str) -> String {
    s.chars().take(200).collect()
}

/// 固定探针密钥（与 seed 信封加密同钥——不依赖环境变量；lib.rs 测试同款惯例）。
struct FixedProbeKey;

impl util_crypto::KeyProvider for FixedProbeKey {
    fn master_key(&self) -> AppResult<[u8; 32]> {
        Ok([7u8; 32])
    }
}

/// seed 错误统一 panic（夹具失败即测试失败；lib.rs 测试同款）。
fn seed_panic<T>(r: Result<T, sea_orm::DbErr>) -> T {
    r.unwrap_or_else(|e| panic!("seed 失败：{e}"))
}

/// 种库夹具：迁移 + 租户 + 可解析的默认模型行（模型本体由 test-support mock 承担）。
async fn seeded_db() -> AppResult<(db_core::Database, uuid::Uuid)> {
    let db = db_core::Database::test_sqlite()
        .await
        .map_err(|e| AppError::Internal(format!("SQLite 夹具失败：{e}")))?;
    db_migration::migrate(&db)
        .await
        .map_err(|e| AppError::Internal(format!("迁移失败：{e}")))?;
    let tenant = uuid::Uuid::now_v7();
    seed_panic(
        db_entities::tenants::ActiveModel {
            id: sea_orm::Set(tenant),
            created_by: sea_orm::Set(None),
            name: sea_orm::Set("webfetch-真机租户".into()),
            brand_ref: sea_orm::Set(None),
            created_at: sea_orm::Set(chrono::Utc::now()),

            status: sea_orm::Set(1),

            archived_at: sea_orm::Set(None),
        }
        .insert(db.conn())
        .await,
    );
    let provider_id = uuid::Uuid::now_v7();
    let model_id = uuid::Uuid::now_v7();
    // 供应商行自组织基座迁移起挂团队（team_id/owner_user_id NOT NULL FK）——
    // 先补 users / teams 父行，可见性团队共享。
    let owner = uuid::Uuid::now_v7();
    seed_panic(
        db_entities::users::ActiveModel {
            id: sea_orm::Set(owner),
            username: sea_orm::Set(Some(format!("webfetch-u-{owner}"))),
            deleted_username: sea_orm::Set(None),
            password_hash: sea_orm::Set("x".into()),
            display_name: sea_orm::Set("webfetch-owner".into()),
            is_platform_admin: sea_orm::Set(false),
            created_at: sea_orm::Set(chrono::Utc::now()),
            deleted_at: sea_orm::Set(None),
            disabled_at: sea_orm::Set(None),
        }
        .insert(db.conn())
        .await,
    );
    let team = uuid::Uuid::now_v7();
    seed_panic(
        db_entities::teams::ActiveModel {
            id: sea_orm::Set(team),
            tenant_id: sea_orm::Set(tenant),
            name: sea_orm::Set("默认团队".into()),
            created_by: sea_orm::Set(owner),
            created_at: sea_orm::Set(chrono::Utc::now()),
            archived_at: sea_orm::Set(None),
        }
        .insert(db.conn())
        .await,
    );
    let sealed = util_crypto::envelope::seal(
        &[7u8; 32],
        b"sk-real-machine-probe",
        &llm::api_key_aad(tenant, provider_id),
    )
    .map_err(|e| AppError::Internal(format!("api_key 信封加密失败：{e}")))?;
    seed_panic(
        db_entities::llm_providers::ActiveModel {
            id: sea_orm::Set(provider_id),
            tenant_id: sea_orm::Set(tenant),
            name: sea_orm::Set("probe-provider".into()),
            protocol: sea_orm::Set(1),
            base_url: sea_orm::Set("http://127.0.0.1:1".into()),
            api_key_enc: sea_orm::Set(Some(sealed)),
            key_suffix: sea_orm::Set(None),
            enabled: sea_orm::Set(true),
            team_id: sea_orm::Set(team),
            visibility: sea_orm::Set(db_entities::sessions::VISIBILITY_TEAM),
            owner_user_id: sea_orm::Set(owner),
        }
        .insert(db.conn())
        .await,
    );
    seed_panic(
        db_entities::llm_models::ActiveModel {
            id: sea_orm::Set(model_id),
            tenant_id: sea_orm::Set(tenant),
            provider_id: sea_orm::Set(provider_id),
            model_key: sea_orm::Set("probe-model".into()),
            display_name: sea_orm::Set("真机探针模型".into()),
            capabilities: sea_orm::Set(Some(serde_json::json!({
                "context_window": 128_000u64,
                "thinking": false,
                "vision": false,
                "max_output": 4096u64,
            }))),
            default_chat_model_id: sea_orm::Set(Some(model_id)),
        }
        .insert(db.conn())
        .await,
    );
    Ok((db, tenant))
}

fn probe_resolver(db: db_core::Database) -> Arc<llm::ModelResolver> {
    Arc::new(llm::ModelResolver::new(Arc::new(llm::DbModelSource::new(
        db,
        Arc::new(FixedProbeKey),
    ))))
}

/// 全真网络抓取：open-meteo 公网 HTTPS（http 强制升级 + rustls 握手 + DNS 全
/// 解析门检），内容为 JSON（text-like 原样透传），小模型段由 mock 应答。
#[tokio::test]
#[ignore = "真机流程：触真实外网，手动 --ignored 运行"]
async fn real_fetch_open_meteo() -> AppResult<()> {
    llm::test_support::install_default(Arc::new(llm::test_support::MockLlm::new(
        "webfetch-probe",
        vec![
            vec![adk_core::LlmResponse {
                content: Some(adk_core::Content::new("model").with_text("-4.3°C 左右")),
                finish_reason: Some(adk_core::FinishReason::Stop),
                ..adk_core::LlmResponse::default()
            }],
            vec![adk_core::LlmResponse {
                content: Some(adk_core::Content::new("model").with_text("缓存命中再答")),
                finish_reason: Some(adk_core::FinishReason::Stop),
                ..adk_core::LlmResponse::default()
            }],
        ],
    )));
    let (db, tenant) = seeded_db().await?;
    let bridge = WebFetchBridge::new(probe_resolver(db))?;
    let out = bridge
        .fetch(
            &tenant.to_string(),
            "http://api.open-meteo.com/v1/forecast?latitude=39.9&longitude=116.4&current=temperature_2m",
            "当前气温是多少？",
        )
        .await?;
    tracing::info!(
        status = out.status,
        final_url = %out.final_url,
        cache_hit = out.cache_hit,
        result = %trunc_for_log(&out.result),
        "真机抓取成功"
    );
    assert_eq!(out.status, 200, "open-meteo 公网可达");
    assert_eq!(out.result, "-4.3°C 左右", "mock 应答透传");
    // 二次调用命中缓存（15 分钟 TTL 内 cacheHit=true，内容不变、mock 第二段应答）
    let again = bridge
        .fetch(
            &tenant.to_string(),
            "http://api.open-meteo.com/v1/forecast?latitude=39.9&longitude=116.4&current=temperature_2m",
            "再答一次",
        )
        .await?;
    assert!(again.cache_hit, "同 URL 15 分钟内应命中缓存");
    assert_eq!(again.result, "缓存命中再答");
    Ok(())
}

/// 私网字面量在 normalize 即拒绝（SSRF 第一层；元数据端点同段拦截）。
#[tokio::test]
#[ignore = "真机流程：与外网无关但归本文件统一 --ignored 手动跑"]
async fn real_fetch_private_ip_rejected() -> AppResult<()> {
    let (db, tenant) = seeded_db().await?;
    let bridge = WebFetchBridge::new(probe_resolver(db))?;
    for url in [
        "http://127.0.0.1:8080/api/health",
        "http://169.254.169.254/latest/meta-data/",
        "http://192.168.3.172/admin",
    ] {
        let Err(err) = bridge.fetch(&tenant.to_string(), url, "p").await else {
            panic!("{url} 必须被 SSRF 门拦截");
        };
        tracing::info!(url, error = %err, "私网出站拦截");
        assert!(err.to_string().contains("webfetch_egress_blocked"));
    }
    Ok(())
}

/// UA 反爬回归锁（真机）：百度对自报 UA 只回 JS 降级壳（227 字节，提取为空），
/// 浏览器 UA 回完整页——断言页面标题文本流进小模型 prompt（提取管线全真验证）。
#[tokio::test]
#[ignore = "真机流程：触真实外网，手动 --ignored 运行"]
async fn real_fetch_baidu_html_extraction() -> AppResult<()> {
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "webfetch-probe",
        vec![vec![adk_core::LlmResponse {
            content: Some(adk_core::Content::new("model").with_text("百度首页")),
            finish_reason: Some(adk_core::FinishReason::Stop),
            ..adk_core::LlmResponse::default()
        }]],
    ));
    llm::test_support::install_default(mock.clone());
    let (db, tenant) = seeded_db().await?;
    let bridge = WebFetchBridge::new(probe_resolver(db))?;
    let out = bridge
        .fetch(
            &tenant.to_string(),
            "https://www.baidu.com/",
            "页面标题是什么？",
        )
        .await?;
    assert_eq!(out.status, 200, "百度可达");
    assert_eq!(out.result, "百度首页", "mock 应答回填");
    // 提取内容经小模型 prompt——标题文本必须在场（空壳页则缺失 → UA 回归失败）
    let prompt_text: String = mock
        .recorded()
        .iter()
        .flat_map(|req| req.contents.iter())
        .flat_map(|c| c.parts.iter())
        .map(|p| match p {
            adk_core::Part::Text { text } => text.as_str(),
            _ => "",
        })
        .collect();
    assert!(
        prompt_text.contains("百度一下"),
        "页面标题文本必须进入小模型 prompt（UA 反爬回归锁），实际 prompt 前 300 字：{}",
        &prompt_text[..prompt_text.len().min(300)]
    );
    Ok(())
}
