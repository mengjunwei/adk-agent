//! web_fetch 真机流程测试（#[ignore]——触真实外网，CI 不跑）：
//! `cargo test -p server-core --features sandbox --test web_fetch_real_machine_test -- --ignored --test-threads=1 --nocapture`
//!
//! **必须 --test-threads=1**：llm test-support 的 mock 是进程级全局注册，
//! 并发跑会互踩脚本（实测 3 用例并行必挂、串行全过）。
//! 网络段全真（DNS 解析/HTTPS 抓取/rustls 握手），模型段走 llm test-support
//! mock（真机网络验证不消耗 provider 配额）。与 sandbox feature 无关，本文件
//! 按全功能装配口径带 sandbox。
use std::sync::Arc;

use sea_orm::{ActiveModelTrait, ColumnTrait, EntityTrait, QueryFilter};
use server_core::web_fetch::{BROWSER_USER_AGENT, WebFetchBridge};
use tools::builtin::WebFetcher;
use util::{AppError, AppResult};

/// 日志截断助手（tracing 结构化字段不吃超长正文）。
fn trunc_for_log(s: &str) -> String {
    s.chars().take(200).collect()
}

/// 固定探针密钥（与 seed 信封加密同钥——不依赖环境变量；lib.rs 测试同款惯例）。
struct FixedProbeKey;

impl util::crypto::KeyProvider for FixedProbeKey {
    fn master_key(&self) -> AppResult<[u8; 32]> {
        Ok([7u8; 32])
    }
}

/// seed 错误统一 panic（夹具失败即测试失败；lib.rs 测试同款）。
fn seed_panic<T>(r: Result<T, sea_orm::DbErr>) -> T {
    r.unwrap_or_else(|e| panic!("seed 失败：{e}"))
}

/// 种库夹具：迁移 + 租户 + 可解析的默认模型行（模型本体由 test-support mock 承担）。
/// `with_tenant_default=false` 变体（item178 会话锚回归锁）：模型行存在但不设
/// 租户默认锚——收尾小模型只能走会话自绑路径。返回四元组携带播种上下文
///（provider/model/team/owner）供会话行播种复用。
async fn seeded_db_opts(
    with_tenant_default: bool,
) -> AppResult<(
    db_core::Database,
    uuid::Uuid,
    uuid::Uuid,
    uuid::Uuid,
    uuid::Uuid,
    uuid::Uuid,
)> {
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
            password_hash: sea_orm::Set("x".into()),
            display_name: sea_orm::Set("webfetch-owner".into()),
            is_platform_admin: sea_orm::Set(false),
            created_at: sea_orm::Set(chrono::Utc::now()),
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
    let sealed = util::crypto::envelope::seal(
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
            default_chat_model_id: sea_orm::Set(if with_tenant_default {
                Some(model_id)
            } else {
                None
            }),
        }
        .insert(db.conn())
        .await,
    );
    Ok((db, tenant, provider_id, model_id, team, owner))
}

/// `seeded_db` 惯用形态：带租户默认模型锚的夹具。
async fn seeded_db() -> AppResult<(db_core::Database, uuid::Uuid)> {
    let (db, tenant, ..) = seeded_db_opts(true).await?;
    Ok((db, tenant))
}

/// 会话行播种（sessions.project_id 必选语义 → 查或建默认项目父行；settings 带
/// providerId+modelId 绑定——llm tests/db_source_binding_test.rs seed_session 同款）。
async fn seed_session_row(
    db: &db_core::Database,
    tenant: uuid::Uuid,
    owner: uuid::Uuid,
    team: uuid::Uuid,
    provider: uuid::Uuid,
    model: uuid::Uuid,
) -> AppResult<uuid::Uuid> {
    let existing = db_entities::projects::Entity::find()
        .filter(db_entities::projects::Column::TeamId.eq(team))
        .filter(db_entities::projects::Column::Name.eq("默认项目"))
        .one(db.conn())
        .await
        .map_err(|e| AppError::Internal(format!("查默认项目失败：{e}")))?;
    let project = match existing {
        Some(p) => p.id,
        None => {
            let pid = uuid::Uuid::now_v7();
            seed_panic(
                db_entities::projects::ActiveModel {
                    id: sea_orm::Set(pid),
                    tenant_id: sea_orm::Set(tenant),
                    team_id: sea_orm::Set(team),
                    name: sea_orm::Set("默认项目".into()),
                    description: sea_orm::Set(None),
                    created_by: sea_orm::Set(owner),
                    created_at: sea_orm::Set(chrono::Utc::now()),
                    updated_at: sea_orm::Set(chrono::Utc::now()),
                    workspace: sea_orm::Set(None), // 工作区 provision 元数据（item229 P1）
                }
                .insert(db.conn())
                .await,
            );
            pid
        }
    };
    let sid = uuid::Uuid::now_v7();
    seed_panic(
        db_entities::sessions::ActiveModel {
            id: sea_orm::Set(sid),
            tenant_id: sea_orm::Set(tenant),
            owner_user_id: sea_orm::Set(owner),
            team_id: sea_orm::Set(team),
            visibility: sea_orm::Set(db_entities::sessions::VISIBILITY_PRIVATE),
            project_id: sea_orm::Set(project),
            provider_id: sea_orm::Set(provider),
            title: sea_orm::Set(Some("webfetch-会话锚探针".into())),
            model_id: sea_orm::Set(Some(model)),
            settings: sea_orm::Set(Some(serde_json::json!({
                "providerId": provider.to_string(),
                "modelId": model.to_string(),
            }))),
            source: sea_orm::Set(1),
            fork_session_id: sea_orm::Set(None),
            fork_ordinal: sea_orm::Set(None),
            last_active_at: sea_orm::Set(chrono::Utc::now()),
            created_at: sea_orm::Set(chrono::Utc::now()),
            updated_at: sea_orm::Set(chrono::Utc::now()),
        }
        .insert(db.conn())
        .await,
    );
    Ok(sid)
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
            &uuid::Uuid::now_v7().to_string(),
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
            &uuid::Uuid::now_v7().to_string(),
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
        let Err(err) = bridge
            .fetch(
                &tenant.to_string(),
                &uuid::Uuid::now_v7().to_string(),
                url,
                "p",
            )
            .await
        else {
            panic!("{url} 必须被 SSRF 门拦截");
        };
        tracing::info!(url, error = %err, "私网出站拦截");
        assert!(err.to_string().contains("webfetch_egress_blocked"));
    }
    Ok(())
}

/// UA 反爬回归锁（真机）：百度对自报 UA 只回 JS 降级壳（227 字节，提取为空），
/// 浏览器 UA 回完整页。默认出口 UA 已改描述性自报（adk-agent/<版本>，UA+限流
/// 语义单），故本用例走 `[web_fetch] user_agent` 覆盖面构造（BROWSER_USER_AGENT）
/// 锁「覆盖生效」语义——UA 嗅探 WAF 部署按同款配置换浏览器形态。断言页面标题
/// 文本流进小模型 prompt（提取管线全真验证）。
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
    let bridge = WebFetchBridge::with_user_agent(probe_resolver(db), BROWSER_USER_AGENT)?;
    let out = bridge
        .fetch(
            &tenant.to_string(),
            &uuid::Uuid::now_v7().to_string(),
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

/// 生产三连败①真链复现（item178）：zh.wikipedia.org 全真抓取（normalize → DNS
/// 门 → rustls 握手 → HTML→markdown 管线），小模型段 mock 应答。生产实录
/// 07:45:45Z 的 tool.web_fetch.failed 因 record_payloads=false 只见占位符——
/// 本用例直调桥抓底层全链：网络段若失败，Err 消息携带 webfetch_* 码 + reqwest
/// 底层错误原文（可见性合同，见 real_fetch_error_chain_visibility）。
/// 探针基线：宿主直连该站 200/~3s（诊断期实测），60s 超时充裕（维基百科无
/// UA 嗅探，默认描述性 UA 直抓）。
#[tokio::test]
#[ignore = "真机流程：触真实外网，手动 --ignored 运行"]
async fn real_fetch_zh_wikipedia_full_chain() -> AppResult<()> {
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "webfetch-probe",
        vec![vec![adk_core::LlmResponse {
            content: Some(adk_core::Content::new("model").with_text("维基百科首页")),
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
            &uuid::Uuid::now_v7().to_string(),
            "https://zh.wikipedia.org/wiki/Wikipedia:首页",
            "这个页面的主题是什么？",
        )
        .await?;
    tracing::info!(
        status = out.status,
        final_url = %out.final_url,
        truncated = out.truncated,
        result_head = %trunc_for_log(&out.result),
        "zh.wikipedia.org 真链抓取成功"
    );
    assert_eq!(out.status, 200, "zh.wikipedia.org 公网可达");
    assert_eq!(out.result, "维基百科首页", "mock 应答透传");
    // 真页面文本必须流进小模型 prompt（网络段+转换管线全真验证；维基百科首页
    // 自由百科全文必含"维基百科"字样）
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
        prompt_text.contains("维基百科"),
        "zh.wikipedia.org 正文必须进入小模型 prompt，实际 prompt 前 300 字：{}",
        &prompt_text[..prompt_text.len().min(300)]
    );
    Ok(())
}

/// 事故同域名全链回归锁（2026-12-28 8080 栈溢出热修验收面）：www.bing.com 走
/// TUN Fake-IP 放行直连（198.18/15 + 2001:2::/48 全解析落池 → 放行）→ rustls
/// TLS → 207KB 级正文 → html→markdown 管线 → 收尾小模型（mock 应答）全链断言
/// 成功。事故真因是 debug 构建深链 pool acquire 巨帧撞 1MiB worker 栈（非本
/// 判定面递归——egress 门检直线代码，本用例兼作放行路径行为回归锁）；服务端
/// 运行时栈预算修在 bins/server runtime 构建面（WORKER_STACK_SIZE 合同测试
/// 锚定）。探针基线：本机 TUN 在位时 www.bing.com 必答 Fake-IP 池地址。
#[tokio::test]
#[ignore = "真机流程：触真实外网 + 本机 TUN Fake-IP 在位，手动 --ignored 运行"]
async fn real_fetch_bing_fakeip_passthrough_full_chain() -> AppResult<()> {
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "webfetch-probe",
        vec![vec![adk_core::LlmResponse {
            content: Some(adk_core::Content::new("model").with_text("必应主页")),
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
            &uuid::Uuid::now_v7().to_string(),
            "https://www.bing.com/",
            "这个页面的主题是什么？",
        )
        .await?;
    tracing::info!(
        status = out.status,
        final_url = %out.final_url,
        truncated = out.truncated,
        result_head = %trunc_for_log(&out.result),
        "www.bing.com Fake-IP 放行全链抓取成功"
    );
    assert_eq!(out.status, 200, "www.bing.com 经 Fake-IP 放行直连可达");
    assert_eq!(out.result, "必应主页", "mock 应答透传");
    // 真页面文本必须流进小模型 prompt（放行连接 + 转换管线全真验证；必应首页
    // 必含 Bing 字样——大小写不敏感断言以兼容区域化文案）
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
        prompt_text.to_ascii_lowercase().contains("bing"),
        "www.bing.com 正文必须进入小模型 prompt，实际 prompt 前 300 字：{}",
        &prompt_text[..prompt_text.len().min(300)]
    );
    Ok(())
}

/// 底层错误链可见性合同（item178 可见性腿的桥层断言）：DNS 死域必须 Err，且
/// 错误消息点名主机 + 带码段 + 带底层原因。两条环境路径都合法（探针基线：
/// 部署宿主走 TUN 透明代理 Fake-IP 解析，一切域名都有假应答）：
/// - 正常解析器：NXDOMAIN → 门检 fail-closed（webfetch_egress_blocked + 解析失败文案）；
/// - Fake-IP 宿主：门检放行、假地址连接失败（webfetch_fetch_failed + reqwest
///   全链原因——桥层 error_chain 逐层渲染 source）。
#[tokio::test]
#[ignore = "真机流程：DNS 解析触真实解析器，归本文件统一 --ignored 手动跑"]
async fn real_fetch_error_chain_visibility() -> AppResult<()> {
    let (db, tenant) = seeded_db().await?;
    let bridge = WebFetchBridge::new(probe_resolver(db))?;
    let dead = "https://no-such-host-webfetch-probe.invalid/";
    let Err(err) = bridge
        .fetch(
            &tenant.to_string(),
            &uuid::Uuid::now_v7().to_string(),
            dead,
            "p",
        )
        .await
    else {
        panic!("DNS 死域必须 Err（fail-closed）");
    };
    let msg = err.to_string();
    tracing::info!(error = %msg, "死域全链错误消息");
    assert!(
        msg.contains("no-such-host-webfetch-probe.invalid"),
        "错误必须点名主机：{msg}"
    );
    assert!(
        msg.contains("webfetch_egress_blocked") || msg.contains("webfetch_fetch_failed"),
        "码段必须在场（门检拦或放行后连接败）：{msg}"
    );
    assert!(
        msg.contains("DNS 解析失败") || msg.contains("请求失败"),
        "底层原因必须在场（门检语义文案或请求失败全链）：{msg}"
    );
    // fetch_failed 路径（Fake-IP 宿主）：必须带 reqwest 连接层原因（裸 Display
    // 只有 "error sending request for url"——source 链由桥层 error_chain 透出）
    if msg.contains("webfetch_fetch_failed") {
        assert!(
            msg.contains("error sending request"),
            "fetch_failed 路径必须带连接层底层原因：{msg}"
        );
    }
    Ok(())
}

/// 会话锚回归锁（item178 真因腿）：租户**无**全局默认模型（生产 07:45:45Z
/// 形态——会话必绑模型而旧桥恒传空会话锚，只认租户默认 → 每次必挂
/// [webfetch_processing_failed] 模型解析失败）。修复后收尾小模型走会话自绑
/// 供应商/模型（sessions.settings.providerId+modelId），本用例全真网络 + mock
/// 模型钉死该路径。
#[tokio::test]
#[ignore = "真机流程：触真实外网，手动 --ignored 运行"]
async fn real_fetch_session_model_without_tenant_default() -> AppResult<()> {
    let mock = Arc::new(llm::test_support::MockLlm::new(
        "webfetch-probe",
        vec![vec![adk_core::LlmResponse {
            content: Some(adk_core::Content::new("model").with_text("会话锚解析成功")),
            finish_reason: Some(adk_core::FinishReason::Stop),
            ..adk_core::LlmResponse::default()
        }]],
    ));
    llm::test_support::install_default(mock.clone());
    let (db, tenant, provider_id, model_id, team, owner) = seeded_db_opts(false).await?;
    let session = seed_session_row(&db, tenant, owner, team, provider_id, model_id).await?;
    let bridge = WebFetchBridge::new(probe_resolver(db))?;
    let out = bridge
        .fetch(
            &tenant.to_string(),
            &session.to_string(),
            "https://zh.wikipedia.org/wiki/Wikipedia:首页",
            "这个页面的主题是什么？",
        )
        .await?;
    tracing::info!(status = out.status, session = %session, "会话锚三级解析真链成功");
    assert_eq!(out.status, 200, "zh.wikipedia.org 公网可达");
    assert_eq!(out.result, "会话锚解析成功", "会话模型路径 mock 应答透传");
    Ok(())
}
