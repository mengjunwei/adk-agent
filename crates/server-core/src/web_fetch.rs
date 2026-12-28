//! web_fetch 桥（服务端域，ZCode WebFetch 逆向规格移植）：URL 校验 → SSRF
//! 三层门（本地名/IP 字面量 → DNS 全解析逐 IP 黑名单（Fake-IP 池放行口见
//! egress_gate 注）→ 每跳重定向门检）→
//! 手动重定向 GET（同 host 自动跟随 ≤10 跳、跨 host 返回重调文案）→ 正则
//! HTML→markdown → 100K 截断 → 小模型按 prompt 回答（双锚三级解析：会话自绑
//! 优先、租户默认兜底——item178 前恒传空会话锚，租户未设默认模型的部署必挂）
//! → 15 分钟缓存。
//!
//! 服务端进程直连出网（不进沙箱）；reqwest rustls 纯 Rust TLS——Windows
//! 沙箱受限令牌的 Schannel 凭据缺陷与本路径无关。出口 UA 默认描述性自报
//!（adk-agent/<版本> (+repo)，[`default_user_agent`]）；UA 嗅探 WAF 部署经
//! `[web_fetch] user_agent` 配置覆盖（[`BROWSER_USER_AGENT`]）。
//!
//! 错误分界（规格口径）：校验/SSRF 类 → Err（fail-closed）；HTTP 状态/跨域
//! 重定向 → Ok 模型可读文案（模型可据此自纠重调）。非 2xx 按 status 分面给
//! 指引（429 限流 / 403 反爬 / 401 认证 / 5xx 服务端错误），Retry-After 头
//! 如实透出等待秒数——不再笼统「抓取失败」。
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use adk_core::{Content, FinishReason, Llm, LlmRequest, Part};
use futures::StreamExt;
use regex::Regex;
use reqwest::header::{ACCEPT, LOCATION};
use url::Url;
use util::{AppError, AppResult};

use tools::builtin::{RedirectHop, WebFetchOutput, WebFetcher};

/// 仓库 URL（描述性 UA 注记用；远程 origin 的字面——Cargo.toml 无 repository 字段）。
const REPO_URL: &str = "https://github.com/mengjunwei/adk-agent";

/// 默认出口 UA：描述性自报（诚实身份——`adk-agent/<包版本> (+仓库)`，站点方可
/// 据此识别/联系/放行）。注：真机回归曾发现 UA 嗅探 WAF 对自报 UA 降级出空壳
///（百度对 "adk-agent-WebFetch/0.1" 回 227 字节 JS 降级页），此类部署不走默认，
/// 经 `[web_fetch] user_agent` 配置覆盖为浏览器形态（[`BROWSER_USER_AGENT`]）。
pub fn default_user_agent() -> String {
    format!("adk-agent/{} (+{REPO_URL})", env!("CARGO_PKG_VERSION"))
}

/// 浏览器形态 UA（`[web_fetch] user_agent` 覆盖档推荐值——UA 嗅探 WAF 站点的
/// 可用性退路；抓取工具普遍采用浏览器 UA 兼容此类站点）。
pub const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
(KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";
/// 单次抓取总超时（ZCode timeoutMs 6e4）。
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
/// 响应体字节上限（ZCode maxResponseBytes 10MiB）。
const MAX_RESPONSE_BYTES: usize = 10 * 1024 * 1024;
/// 送入小模型前的内容字符截断档（ZCode truncateContentForModel 100K）。
const MODEL_CONTENT_CHARS: usize = 100_000;
/// 重定向跳数上限（ZCode maxRedirects 10）。
const MAX_REDIRECTS: usize = 10;
/// 缓存 TTL（ZCode 15 分钟/URL）。
const CACHE_TTL: Duration = Duration::from_secs(15 * 60);
/// 缓存条目容量档（ZCode 总量 50MB/条 50MB——条目化近似：128 条 URL）。
const CACHE_CAPACITY: u64 = 128;
/// 小模型输出 token 上限（ZCode min(4096, max)；显式下发避开 Anthropic 4096 兜底歧义）。
const PROCESSING_MAX_OUTPUT_TOKENS: i32 = 4096;

/// 非预审批 URL 的小模型收尾护栏（ZCode `pXa` 尾注原文）。
const GUARDRAILS: &str = "Provide a concise response based only on the content above. In your response:\n\
 - Enforce a strict 125-character maximum for quotes from any source document. Open Source Software is ok as long as we respect the license.\n\
 - Use quotation marks for exact language from articles; any language outside of the quotation should never be word-for-word the same.\n\
 - You are not a lawyer and never comment on the legality of your own prompts and responses.\n\
 - Never produce or reproduce exact song lyrics.";
/// 预审批 URL 的收尾语（ZCode 同位替换原文——文档域放开细节摘录）。
const PREAPPROVED_TAIL: &str = "Provide a concise response based on the content above. Include relevant details, code examples, and documentation excerpts as needed.";
/// 小模型空结果兜底文案（ZCode 同款）。
const EMPTY_MODEL_TEXT: &str = "WebFetch completed, but the extraction model returned no text.";

/// 带 webfetch_* 错误码前缀的校验/门检错误（fail-closed；消息进工具错误面）。
fn fetch_err(code: &str, msg: impl Into<String>) -> AppError {
    AppError::Invalid(format!("[{code}] {}", msg.into()))
}

/// 底层错误全链渲染（item178 可见性腿）：reqwest 错误 Display 只有
/// "error sending request for url (...)"，真实原因（连接拒绝/超时/TLS）在
/// source 链里——逐层拼接，保证 Err 消息自解释（生产排障与模型自纠共用面）。
fn error_chain(e: &reqwest::Error) -> String {
    let mut text = e.to_string();
    let mut src = std::error::Error::source(e);
    while let Some(err) = src {
        text.push_str(": ");
        text.push_str(&err.to_string());
        src = err.source();
    }
    text
}

/// 单跳 GET（门检全过的 URL 才进来；UA/ACCEPT 随 client 恒带头——UA 由
/// `WebFetchBridge` 构造面决定）。自由函数是测试缝：本地 mock 直驱（SSRF 门
/// 按产品口径拒环回，不设测试旁路）。
async fn send_get(client: &reqwest::Client, url: &Url) -> AppResult<reqwest::Response> {
    client
        .get(url.clone())
        .header(ACCEPT, "text/markdown, text/html, */*")
        .send()
        .await
        .map_err(|e| {
            fetch_err(
                "webfetch_fetch_failed",
                format!("{} 请求失败：{}", url.as_str(), error_chain(&e)),
            )
        })
}

/// Retry-After 头透出（如实语义）：纯数字 = 秒数直读；HTTP-date（RFC 7231
/// IMF-fixdate）= 折算距现在的等待秒数；限令时刻已过 = 提示立即重试；非标准
/// 值 = 原样透传。无头 = 空串（拼进文案末尾）。
fn retry_after_note(raw: Option<&str>) -> String {
    let Some(raw) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return String::new();
    };
    if raw.chars().all(|c| c.is_ascii_digit()) {
        return format!("\n站点建议等待 {raw} 秒后重试（Retry-After）。");
    }
    if let Ok(at) = chrono::DateTime::parse_from_rfc2822(raw) {
        let secs = (at.timestamp() - chrono::Utc::now().timestamp()).max(0);
        return if secs == 0 {
            format!("\n站点限令时刻已过（Retry-After: {raw}），可立即重试。")
        } else {
            format!("\n站点建议等待 {secs} 秒后重试（Retry-After: {raw}）。")
        };
    }
    format!("\n站点返回 Retry-After: {raw}（非标准格式，请自行判断等待时长）。")
}

/// 非 2xx 的模型可读指引（status 分面：429 限流 / 403 反爬 / 401 认证 / 5xx
/// 服务端错误 / 其余兜底——不再笼统「抓取失败」，每面给「下一步」指引；
/// Retry-After 如实透出等待秒数）。
fn non_2xx_guidance(status: u16, reason: &str, retry_after: Option<&str>) -> String {
    let retry = retry_after_note(retry_after);
    match status {
        429 => format!(
            "站点限流 status=429（{reason}）：请求频率超限。建议：等待后重试，或更换数据源。{retry}"
        ),
        403 => format!(
            "站点拒绝自动抓取 status=403（{reason}）：疑似反爬或访问控制拦截（可能针对非浏览器 \
             UA 或数据中心出口 IP）。建议：更换数据源，或改用 browser_navigate 真浏览器渲染；\
             若该 URL 需要登录认证，请改用带认证的工具（如 GitHub 用 gh、或带认证的 MCP fetch 工具）。"
        ),
        401 => format!(
            "该 URL 需要认证 status=401（{reason}）。建议：改用带认证的工具（如 GitHub 用 gh、\
             或带认证的 MCP fetch 工具）。{retry}"
        ),
        500..=599 => format!(
            "站点服务端错误 status={status}（{reason}）。建议：稍后重试，或更换数据源。{retry}"
        ),
        _ => format!(
            "HTTP {status}（{reason}）：站点未返回可用内容。建议：确认 URL 正确或更换数据源；\
             若该 URL 需要认证，请改用带认证的工具（如 GitHub 用 gh）。{retry}"
        ),
    }
}

/// 非 2xx 响应 → Ok(WebFetchOutput)（模型可读指引文案，跳记录随行；失败态不进
/// 缓存）。自由函数是测试缝：mock 响应直驱（真实响应头读取 + 指引拼装全链）。
fn non_2xx_output(
    url: &str,
    final_url: &Url,
    resp: &reqwest::Response,
    hops: Vec<RedirectHop>,
) -> WebFetchOutput {
    let status = resp.status();
    let retry_after = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    WebFetchOutput {
        url: url.to_string(),
        final_url: final_url.to_string(),
        status: status.as_u16(),
        result: non_2xx_guidance(
            status.as_u16(),
            status.canonical_reason().unwrap_or("Unknown"),
            retry_after.as_deref(),
        ),
        cache_hit: false,
        redirects: hops,
        truncated: false,
    }
}

/// 文档域名预审批（ZCode `v3a` 全域表 + `b3a` 路径限定表移植；编码绕过路径
/// 不予预审批）。命中 + markdown 直返捷径（`dXa`）与护栏放宽（`pXa`）联动；
/// 审批包装层（lib.rs ApprovalWebFetchTool）也消费——预审批免人工卡不免安全检查。
pub fn is_preapproved_web_fetch_url(raw: &str) -> bool {
    let Ok(u) = Url::parse(raw) else {
        return false;
    };
    if u.scheme() != "https" {
        return false;
    }
    let Some(host) = u.host_str() else {
        return false;
    };
    let path = u.path().to_ascii_lowercase();
    // 编码绕过（ZCode：路径含 %2f/%5c/%2e 拒绝预审批）——url crate 解析时会把
    // %2e 归一成 `.`，故原始串与解析后路径双侧检查，另拒 `.`/`..` 路径段
    let raw_lower = raw.to_ascii_lowercase();
    let encoded_bypass = |s: &str| s.contains("%2f") || s.contains("%5c") || s.contains("%2e");
    let dot_segments = u
        .path_segments()
        .map(|mut segs| segs.any(|s| s == "." || s == ".."))
        .unwrap_or(false);
    if encoded_bypass(&path) || encoded_bypass(&raw_lower) || dot_segments {
        return false;
    }
    /// 路径限定表（精确路径或 `path/` 前缀；ZCode `b3a`）。
    const PATH_LIMITED: &[(&str, &str)] = &[
        ("wordpress.org", "/documentation"),
        ("huggingface.co", "/docs"),
        ("www.kaggle.com", "/docs"),
        ("vercel.com", "/docs"),
    ];
    for (domain, prefix) in PATH_LIMITED {
        if host.eq_ignore_ascii_case(domain) {
            return path == *prefix || path.starts_with(&format!("{prefix}/"));
        }
    }
    /// 全域表（ZCode `v3a` 移植）。
    const GLOBAL: &[&str] = &[
        "modelcontextprotocol.io",
        "agentskills.io",
        "docs.python.org",
        "en.cppreference.com",
        "docs.oracle.com",
        "learn.microsoft.com",
        "developer.mozilla.org",
        "go.dev",
        "pkg.go.dev",
        "www.php.net",
        "docs.swift.org",
        "kotlinlang.org",
        "ruby-doc.org",
        "doc.rust-lang.org",
        "www.typescriptlang.org",
        "react.dev",
        "angular.io",
        "vuejs.org",
        "nextjs.org",
        "expressjs.com",
        "nodejs.org",
        "bun.sh",
        "jquery.com",
        "getbootstrap.com",
        "tailwindcss.com",
        "d3js.org",
        "threejs.org",
        "redux.js.org",
        "webpack.js.org",
        "jestjs.io",
        "reactrouter.com",
        "docs.djangoproject.com",
        "flask.palletsprojects.com",
        "fastapi.tiangolo.com",
        "pandas.pydata.org",
        "numpy.org",
        "www.tensorflow.org",
        "pytorch.org",
        "scikit-learn.org",
        "matplotlib.org",
        "requests.readthedocs.io",
        "jupyter.org",
        "laravel.com",
        "symfony.com",
        "docs.spring.io",
        "hibernate.org",
        "tomcat.apache.org",
        "gradle.org",
        "maven.apache.org",
        "asp.net",
        "dotnet.microsoft.com",
        "blazor.net",
        "reactnative.dev",
        "docs.flutter.dev",
        "developer.apple.com",
        "developer.android.com",
        "keras.io",
        "spark.apache.org",
        "www.mongodb.com",
        "redis.io",
        "www.postgresql.org",
        "dev.mysql.com",
        "www.sqlite.org",
        "graphql.org",
        "prisma.io",
        "docs.getdbt.com",
        "docs.aws.amazon.com",
        "cloud.google.com",
        "kubernetes.io",
        "www.docker.com",
        "www.terraform.io",
        "www.ansible.com",
        "docs.stripe.com",
        "docs.netlify.com",
        "devcenter.heroku.com",
        "cypress.io",
        "selenium.dev",
        "docs.unity.com",
        "docs.unrealengine.com",
        "git-scm.com",
        "nginx.org",
        "httpd.apache.org",
    ];
    GLOBAL.iter().any(|d| host.eq_ignore_ascii_case(d))
}

/// URL 预校验（ZCode `Hqo`+`Kqo`）：长度/协议/凭据/HTTPS 升级/本地名/单标签/
/// IP 字面量公网。返回强制 https 后的 URL。
fn normalize_url(raw: &str) -> Result<Url, AppError> {
    if raw.len() > 2_000 {
        return Err(fetch_err("webfetch_invalid_url", "URL 超过 2000 字符上限"));
    }
    let mut u =
        Url::parse(raw.trim()).map_err(|_| fetch_err("webfetch_invalid_url", "URL 无法解析"))?;
    match u.scheme() {
        "http" => {
            // HTTP 强制升级 HTTPS（ZCode 同款；url crate 对 https 的 set_scheme 合法）
            u.set_scheme("https")
                .map_err(|_| fetch_err("webfetch_invalid_url", "协议升级失败"))?;
        }
        "https" => {}
        _ => {
            return Err(fetch_err(
                "webfetch_unsupported_protocol",
                format!("仅支持 http/https，收到 {}:", u.scheme()),
            ));
        }
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(fetch_err(
            "webfetch_credentials_in_url",
            "URL 内嵌凭据拒绝（用带认证的 MCP 工具代替）",
        ));
    }
    match u.host() {
        None => {
            return Err(fetch_err("webfetch_invalid_url", "URL 缺少主机名"));
        }
        Some(url::Host::Domain(domain)) => {
            let lower = domain.to_ascii_lowercase();
            // 本地名/无点单标签拒绝（IP 字面量走 host() 的 Ipv4/Ipv6 分支）
            if lower == "localhost"
                || lower.ends_with(".localhost")
                || lower.ends_with(".local")
                || !lower.contains('.')
            {
                return Err(fetch_err(
                    "webfetch_invalid_url",
                    format!("非公网主机名拒绝：{domain}（本地服务请走沙箱 curl）"),
                ));
            }
        }
        Some(url::Host::Ipv4(ip)) => {
            if !util::egress::ip_is_public(IpAddr::V4(ip)) {
                return Err(fetch_err(
                    "webfetch_egress_blocked",
                    format!("非公网 IP 字面量拒绝：{ip}"),
                ));
            }
        }
        Some(url::Host::Ipv6(ip)) => {
            if !util::egress::ip_is_public(IpAddr::V6(ip)) {
                return Err(fetch_err(
                    "webfetch_egress_blocked",
                    format!("非公网 IP 字面量拒绝：{ip}"),
                ));
            }
        }
    }
    Ok(u)
}

/// 同 host 重定向判据（ZCode `Jqo`）：协议一致 + 有效端口一致 + 主机名剥
/// www. 归一后相同。
fn same_host_permitted(a: &Url, b: &Url) -> bool {
    let host_of = |u: &Url| -> String {
        u.host_str()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .strip_prefix("www.")
            .unwrap_or(u.host_str().unwrap_or_default())
            .to_ascii_lowercase()
    };
    a.scheme() == b.scheme()
        && a.port_or_known_default() == b.port_or_known_default()
        && host_of(a) == host_of(b)
        && !host_of(a).is_empty()
}

/// 重定向集合（ZCode `Xqo`）。
fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// 缓存页（转换后正文；命中仍走小模型——prompt 每次可能不同）。
#[derive(Debug, Clone)]
struct CachedPage {
    final_url: String,
    status: u16,
    content: String,
    truncated: bool,
}

/// 小模型处理入参（参数收口——防 clippy too_many_arguments 再犯）。
struct ProcessInput<'a> {
    original_url: &'a str,
    final_url: String,
    status: u16,
    content_type: &'a str,
    content: &'a str,
    truncated: bool,
    prompt: &'a str,
    cache_hit: bool,
    redirects: Vec<RedirectHop>,
}

/// web_fetch 桥：[`tools::builtin::WebFetcher`] 的服务端实现。
pub struct WebFetchBridge {
    resolver: Arc<llm::ModelResolver>,
    client: reqwest::Client,
    /// 生效的出口 UA（自报面——UA 断言与排障可见性用；[`Self::new`] = 描述性
    /// 自报，[`Self::with_user_agent`] = 配置覆盖）。
    user_agent: String,
    cache: moka::sync::Cache<String, CachedPage>,
}

impl WebFetchBridge {
    /// 构造（同步：只持有句柄与建 client/缓存；模型按调用惰性解析——租户自
    /// fetch 入参，组织基座 Task 3.3 去固化字段）。默认出口 UA = 描述性自报
    ///（[`default_user_agent`]）。
    pub fn new(resolver: Arc<llm::ModelResolver>) -> AppResult<Self> {
        Self::with_user_agent(resolver, "")
    }

    /// UA 覆盖构造（`[web_fetch] user_agent` 配置直通）：空白/空 = 默认描述性
    /// 自报 UA；UA 嗅探 WAF 部署传浏览器形态（[`BROWSER_USER_AGENT`]）。
    pub fn with_user_agent(resolver: Arc<llm::ModelResolver>, user_agent: &str) -> AppResult<Self> {
        let trimmed = user_agent.trim();
        let ua = if trimmed.is_empty() {
            default_user_agent()
        } else {
            trimmed.to_string()
        };
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(ua.clone())
            .timeout(FETCH_TIMEOUT)
            .build()
            .map_err(|e| AppError::Invalid(format!("web_fetch HTTP 客户端构造失败：{e}")))?;
        Ok(Self {
            resolver,
            client,
            user_agent: ua,
            cache: moka::sync::Cache::builder()
                .time_to_live(CACHE_TTL)
                .max_capacity(CACHE_CAPACITY)
                .build(),
        })
    }

    /// 生效的出口 UA（自报面只读出口——能力上报/排障可见性；默认 = 描述性
    /// 自报，配置覆盖后 = 覆盖值）。
    pub fn user_agent(&self) -> &str {
        &self.user_agent
    }

    /// DNS 全解析逐 IP 门检（复用 util::egress；阻塞解析入 blocking 线程）。
    /// Fake-IP 放行口（item178 真因修复）：全解析落 198.18/15+2001:2::/48 =
    /// TUN 透明代理 artifact（实录：部署宿主 Clash Fake-IP 把 wikipedia/baidu/
    /// open-meteo 全答成 198.18.0.112 类地址，严格口径 fail-closed 联网全灭，
    /// 生产 07:45:45Z tool.web_fetch.failed 即此）——放行直连，连接语义仍经宿主
    /// 代理到该域名的真实公网站点。字面量私网/保留段与真实私网解析仍照拒
    ///（`is_public_egress` 语义不动，provider 探活/MCP 等消费方不受影响）。
    async fn egress_gate(&self, u: &Url) -> AppResult<()> {
        let Some(host) = u.host_str().map(str::to_string) else {
            return Err(fetch_err("webfetch_invalid_url", "重定向目标缺主机名"));
        };
        tokio::task::spawn_blocking(move || {
            if util::egress::is_public_egress(&host) {
                Ok(())
            } else if util::egress::is_fake_ip_proxy_artifact(&host) {
                tracing::info!(
                    host = %host,
                    "DNS 全解析落 Fake-IP 池（198.18/15）——宿主 TUN 透明代理 artifact，放行直连（经代理到真实站点）"
                );
                Ok(())
            } else {
                Err(fetch_err(
                    "webfetch_egress_blocked",
                    format!("{host} DNS 解析失败或解析到非公网地址，出站拦截（SSRF 防线；断网/DNS 污染同拦）"),
                ))
            }
        })
        .await
        .map_err(|e| AppError::Invalid(format!("web_fetch 门检任务失败：{e}")))?
    }

    /// 无会话取模型 → 双锚三级解析（item178 修复：会话锚接通——会话自绑供应商/
    /// 模型优先，租户默认兜底。恒传空锚时租户未设默认模型的部署 web_fetch 必挂，
    /// 而会话本身必有可用模型；子代理会话经 session_model 实时归父现绑定，同语义）。
    async fn resolve_model(&self, tenant_id: &str, session_id: &str) -> AppResult<Arc<dyn Llm>> {
        let tenant = uuid::Uuid::parse_str(tenant_id).map_err(|e| {
            AppError::Invalid(format!(
                "[webfetch_processing_failed] web_fetch 租户身份非法（app_name 应为租户 UUID）：{e}"
            ))
        })?;
        let session = uuid::Uuid::parse_str(session_id).map_err(|e| {
            AppError::Invalid(format!(
                "[webfetch_processing_failed] web_fetch 会话身份非法（session_id 应为 UUID）：{e}"
            ))
        })?;
        let resolved = self
            .resolver
            .resolve(tenant, None, session)
            .await
            .map_err(|e| {
                AppError::Invalid(format!(
                    "[webfetch_processing_failed] web_fetch 模型解析失败（会话/租户默认三级均缺）：{e}"
                ))
            })?;
        llm::ProviderFactory::build(&resolved).map_err(|e| {
            AppError::Invalid(format!(
                "[webfetch_processing_failed] 模型 provider 构造失败：{e}"
            ))
        })
    }

    /// 小模型处理（ZCode `n9o`+`pXa`）：单条 user 消息 = 内容 + 用户 prompt +
    /// 护栏尾注；预审批 markdown 捷径直返。
    async fn process_content(
        &self,
        tenant_id: &str,
        session_id: &str,
        input: ProcessInput<'_>,
    ) -> AppResult<WebFetchOutput> {
        let ProcessInput {
            original_url,
            final_url,
            status,
            content_type,
            content,
            mut truncated,
            prompt,
            cache_hit,
            redirects,
        } = input;
        let preapproved = is_preapproved_web_fetch_url(original_url);
        let mut content = content.to_string();
        // 字符口径截断（ZCode 100K；超限追加提示并置 truncated）
        if content.chars().count() > MODEL_CONTENT_CHARS {
            content = content.chars().take(MODEL_CONTENT_CHARS).collect();
            content.push_str("\n\n[WebFetch content truncated before prompt processing]");
            truncated = true;
        }
        // 空内容护栏（真机回归）：转换后无可读文本（JS 壳/反爬降级页/空响应体）
        // ——直接给模型可读结论，不空烧小模型对着空白作答（实录：百度 JS 降级页
        // 让小模型回复"内容是空白的"并瞎猜原因）
        if content.trim().is_empty() {
            return Ok(WebFetchOutput {
                url: original_url.to_string(),
                final_url,
                status,
                result: "The page returned no extractable text — likely a JavaScript \
shell, an anti-bot page, or an empty body. The fetch itself succeeded. Retry with \
`browser_navigate` and the `browser_extract_*` tools, which render pages in a real \
browser."
                    .to_string(),
                cache_hit,
                redirects,
                truncated: false,
            });
        }
        // 捷径：预审批 + markdown + 未截断 → 直返原文（ZCode `dXa`）
        let result = if preapproved && content_type.contains("markdown") && !truncated {
            content
        } else {
            let tail = if preapproved {
                PREAPPROVED_TAIL
            } else {
                GUARDRAILS
            };
            let model_prompt =
                format!("Web page content:\n---\n{content}\n---\n\n{prompt}\n\n{tail}");
            let model = self.resolve_model(tenant_id, session_id).await?;
            let req = LlmRequest::new(
                model.name(),
                vec![Content::new("user").with_text(model_prompt)],
            )
            .with_config(adk_core::GenerateContentConfig {
                max_output_tokens: Some(PROCESSING_MAX_OUTPUT_TOKENS),
                ..Default::default()
            });
            let text = complete_text(model.as_ref(), req).await?;
            if text.trim().is_empty() {
                EMPTY_MODEL_TEXT.to_string()
            } else {
                text
            }
        };
        Ok(WebFetchOutput {
            url: original_url.to_string(),
            final_url,
            status,
            result,
            cache_hit,
            redirects,
            truncated,
        })
    }
}

#[async_trait::async_trait]
impl WebFetcher for WebFetchBridge {
    async fn fetch(
        &self,
        tenant_id: &str,
        session_id: &str,
        url: &str,
        prompt: &str,
    ) -> AppResult<WebFetchOutput> {
        let normalized = normalize_url(url)?;
        // 缓存命中（按原始 URL；跳过网络但仍走小模型——prompt 每次可不同）
        if let Some(page) = self.cache.get(&normalized.to_string()) {
            return self
                .process_content(
                    tenant_id,
                    session_id,
                    ProcessInput {
                        original_url: url,
                        final_url: page.final_url,
                        status: page.status,
                        content_type: "text/markdown",
                        content: &page.content,
                        truncated: page.truncated,
                        prompt,
                        cache_hit: true,
                        redirects: Vec::new(),
                    },
                )
                .await;
        }
        // 手动重定向循环（ZCode `Qqo`）：每跳先过 egress 门；同 host 归一跟随，
        // 跨 host/协议变化返回 REDIRECT DETECTED 文案交模型重调
        let mut current = normalized.clone();
        let mut hops: Vec<RedirectHop> = Vec::new();
        let response = loop {
            self.egress_gate(&current).await?;
            let resp = send_get(&self.client, &current).await?;
            let status = resp.status().as_u16();
            if !is_redirect_status(status) {
                break resp;
            }
            let Some(loc) = resp
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
            else {
                return Err(fetch_err(
                    "webfetch_missing_redirect_location",
                    format!("HTTP {status} 重定向缺少 Location 头"),
                ));
            };
            let next = current.join(&loc).map_err(|_| {
                fetch_err("webfetch_invalid_url", format!("重定向目标无法解析：{loc}"))
            })?;
            if hops.len() >= MAX_REDIRECTS {
                return Err(fetch_err(
                    "webfetch_too_many_redirects",
                    format!("重定向超过安全上限 {MAX_REDIRECTS} 跳"),
                ));
            }
            if same_host_permitted(&current, &next) {
                hops.push(RedirectHop {
                    url: next.to_string(),
                    status,
                });
                current = next;
                continue;
            }
            // 跨 host / 协议变化：返回文案交模型带新 URL 重调（ZCode `_Xa` 格式）
            return Ok(WebFetchOutput {
                url: url.to_string(),
                final_url: next.to_string(),
                status,
                result: format!(
                    "REDIRECT DETECTED: The URL redirects to a different host or scheme.\n\n\
                     Original URL: {url}\nRedirect URL: {}\nStatus: {status}\n\n\
                     To complete your request, I need to fetch content from the redirected URL. \
                     Please use web_fetch again with these parameters:\n- url: \"{}\"\n- prompt: \"{prompt}\"",
                    next.as_str(),
                    next.as_str()
                ),
                cache_hit: false,
                redirects: hops,
                truncated: false,
            });
        };
        let status = response.status();
        // 非 2xx（且非重定向）：status 分面指引（429 限流/403 反爬/401 认证/5xx
        // 服务端错误各自透出「下一步」；Retry-After 如实透出等待秒数），不进缓存
        if !status.is_success() {
            return Ok(non_2xx_output(url, &current, &response, hops));
        }
        // 响应体读取（10MB 上限：Content-Length 预检 + 流式计数双保险）
        if response
            .content_length()
            .is_some_and(|len| len as usize > MAX_RESPONSE_BYTES)
        {
            return Err(fetch_err(
                "webfetch_response_too_large",
                format!("响应体超上限 {MAX_RESPONSE_BYTES} 字节（Content-Length 预检）"),
            ));
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| {
                fetch_err(
                    "webfetch_fetch_failed",
                    format!("响应读取中断：{}", error_chain(&e)),
                )
            })?;
            if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(fetch_err(
                    "webfetch_response_too_large",
                    format!("响应体超上限 {MAX_RESPONSE_BYTES} 字节"),
                ));
            }
            body.extend_from_slice(&chunk);
        }
        let body = String::from_utf8_lossy(&body).into_owned();
        // Content-Type 分派（ZCode `FYa`）：html → markdown；文本类 → 原样；其余拒绝
        let is_html_like = content_type.contains("html");
        let is_text_like = content_type.starts_with("text/")
            || content_type.contains("json")
            || content_type.contains("xml")
            || content_type.contains("javascript");
        if !is_html_like && !is_text_like {
            return Err(fetch_err(
                "webfetch_fetch_failed",
                format!("Unsupported webfetch content type: {content_type}"),
            ));
        }
        let content = if is_html_like {
            html_to_markdown(&body)
        } else {
            body.trim().to_string()
        };
        let truncated = content.chars().count() > MODEL_CONTENT_CHARS;
        self.cache.insert(
            normalized.to_string(),
            CachedPage {
                final_url: current.to_string(),
                status: status.as_u16(),
                content: content.clone(),
                truncated,
            },
        );
        self.process_content(
            tenant_id,
            session_id,
            ProcessInput {
                original_url: url,
                final_url: current.to_string(),
                status: status.as_u16(),
                content_type: &content_type,
                content: &content,
                truncated,
                prompt,
                cache_hit: false,
                redirects: hops,
            },
        )
        .await
    }
}

/// 单次补全（仿 history_compactor 流消费守则）：drain 到尾、跳 partial、
/// finish_reason 非 Stop 视为不可靠。经 `generate_metered`——工具执行期有
/// ModelCallScope 时自动计入本轮预算。
async fn complete_text(model: &dyn Llm, req: LlmRequest) -> AppResult<String> {
    let mut stream = adk_core::generate_metered(model, req, false)
        .await
        .map_err(|e| {
            AppError::Invalid(format!("[webfetch_processing_failed] 模型调用失败：{e}"))
        })?;
    let mut final_text: Option<String> = None;
    while let Some(item) = stream.next().await {
        match item {
            Ok(resp) => {
                if resp.partial {
                    continue;
                }
                if matches!(resp.finish_reason, Some(f) if f != FinishReason::Stop) {
                    return Err(AppError::Invalid(
                        "[webfetch_processing_failed] 模型非正常结束（finish_reason != Stop）"
                            .into(),
                    ));
                }
                let text = resp.content.as_ref().and_then(|c| {
                    c.parts.iter().find_map(|p| match p {
                        Part::Text { text } => Some(text.clone()),
                        _ => None,
                    })
                });
                if let Some(text) = text {
                    final_text = Some(text);
                }
            }
            Err(e) => {
                return Err(AppError::Invalid(format!(
                    "[webfetch_processing_failed] 模型流错误：{e}"
                )));
            }
        }
    }
    final_text
        .ok_or_else(|| AppError::Invalid("[webfetch_processing_failed] 模型未返回文本".into()))
}

/// HTML→markdown 正则管线（ZCode `NYa` 移植）：剥注释/script/style/noscript →
/// 标题/链接/列表/br/块级闭合转换 → 剥余标签 → 实体解码 → 空白压缩。
/// 编译失败理论不可能（字面量合法）；fail-open 退化为剥标签保底。
fn html_to_markdown(html: &str) -> String {
    static PIPELINE: std::sync::OnceLock<Option<MdPipeline>> = std::sync::OnceLock::new();
    let Some(p) = PIPELINE.get_or_init(|| MdPipeline::compile().ok()).as_ref() else {
        return strip_tags_fallback(html);
    };
    let s = p.comments.replace_all(html, "").into_owned();
    let s = p.script.replace_all(&s, "").into_owned();
    let s = p.style.replace_all(&s, "").into_owned();
    let s = p.noscript.replace_all(&s, "").into_owned();
    let s = p
        .heading
        .replace_all(&s, |c: &regex::Captures| {
            let level = c
                .get(1)
                .and_then(|m| m.as_str().parse::<usize>().ok())
                .unwrap_or(1);
            let text = c.get(2).map(|m| m.as_str()).unwrap_or_default();
            format!("\n\n{} {text}\n\n", "#".repeat(level.clamp(1, 6)))
        })
        .into_owned();
    let s = p.link.replace_all(&s, "[${2}](${1})").into_owned();
    let s = p.list_item.replace_all(&s, "\n- ").into_owned();
    let s = p.br.replace_all(&s, "\n").into_owned();
    let s = p.block_close.replace_all(&s, "\n\n").into_owned();
    let s = p.any_tag.replace_all(&s, "").into_owned();
    let s = decode_entities(&s, &p.entity_dec, &p.entity_hex);
    let s = p.multi_newline.replace_all(&s, "\n\n").into_owned();
    s.trim().to_string()
}

struct MdPipeline {
    comments: Regex,
    script: Regex,
    style: Regex,
    noscript: Regex,
    heading: Regex,
    link: Regex,
    list_item: Regex,
    br: Regex,
    block_close: Regex,
    any_tag: Regex,
    entity_dec: Regex,
    entity_hex: Regex,
    multi_newline: Regex,
}

impl MdPipeline {
    fn compile() -> Result<Self, regex::Error> {
        Ok(Self {
            comments: Regex::new(r"(?is)<!--.*?-->")?,
            script: Regex::new(r"(?is)<script\b.*?</script>")?,
            style: Regex::new(r"(?is)<style\b.*?</style>")?,
            noscript: Regex::new(r"(?is)<noscript\b.*?</noscript>")?,
            // 注：regex crate 不支持反向引用（\1）——闭合标签用任意 h[1-6] 宽匹配
            //（级别取自开标签捕获；错配风险与 ZCode 正则方案同级，文档页可接受）
            heading: Regex::new(r"(?is)<h([1-6])[^>]*>(.*?)</h\s*[1-6]>")?,
            link: Regex::new(r#"(?is)<a\s[^>]*href\s*=\s*["']([^"']+)["'][^>]*>(.*?)</a>"#)?,
            list_item: Regex::new(r"(?is)<li\b[^>]*>")?,
            br: Regex::new(r"(?i)<br\s*/?>")?,
            block_close: Regex::new(
                r"(?i)</(?:p|div|section|article|header|footer|nav|ul|ol|table|tr|blockquote|pre)>",
            )?,
            any_tag: Regex::new(r"(?s)<[^>]*>")?,
            entity_dec: Regex::new(r"&#(\d{1,6});")?,
            entity_hex: Regex::new(r"(?i)&#x([0-9a-f]{1,6});")?,
            multi_newline: Regex::new(r"\n{3,}")?,
        })
    }
}

/// 实体解码（ZCode `LYa` 口径）：命名集 + 十进制/十六进制数字实体。
fn decode_entities(s: &str, entity_dec: &Regex, entity_hex: &Regex) -> String {
    let named = [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&nbsp;", " "),
        ("&amp;", "&"), // 放最后：避免 &amp;lt; 二次解码成 <
    ];
    let mut out = s.to_string();
    for (from, to) in named {
        out = out.replace(from, to);
    }
    let dec = entity_dec.replace_all(&out, |c: &regex::Captures| {
        c.get(1)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .and_then(char::from_u32)
            .map(String::from)
            .unwrap_or_default()
    });
    entity_hex
        .replace_all(&dec, |c: &regex::Captures| {
            c.get(1)
                .and_then(|m| u32::from_str_radix(m.as_str(), 16).ok())
                .and_then(char::from_u32)
                .map(String::from)
                .unwrap_or_default()
        })
        .into_owned()
}

/// 管线不可用时的保底：只剥标签 + 压空白（内容仍可用，格式退化）。
fn strip_tags_fallback(html: &str) -> String {
    static FALLBACK: std::sync::OnceLock<Option<Regex>> = std::sync::OnceLock::new();
    let stripped = FALLBACK
        .get_or_init(|| Regex::new(r"(?s)<[^>]*>").ok())
        .as_ref()
        .map(|re| re.replace_all(html, "").into_owned())
        .unwrap_or_else(|| html.to_string());
    stripped
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::{
        BROWSER_USER_AGENT, WebFetchBridge, default_user_agent, html_to_markdown,
        is_preapproved_web_fetch_url, non_2xx_guidance, non_2xx_output, normalize_url,
        retry_after_note, same_host_permitted, send_get,
    };
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use url::Url;

    #[test]
    fn normalize_rejects_local_and_private() {
        for (raw, code) in [
            ("http://localhost:8080/api", "webfetch_invalid_url"),
            (
                "http://127.0.0.1:8080/api/health",
                "webfetch_egress_blocked",
            ),
            (
                "http://169.254.169.254/latest/meta-data",
                "webfetch_egress_blocked",
            ),
            ("http://10.0.0.1/x", "webfetch_egress_blocked"),
            ("https://192.168.3.172/x", "webfetch_egress_blocked"),
            (
                "https://user:pw@example.com/",
                "webfetch_credentials_in_url",
            ),
            ("ftp://example.com/", "webfetch_unsupported_protocol"),
            ("https://intranet/api", "webfetch_invalid_url"),
            ("https://my-server.local/", "webfetch_invalid_url"),
        ] {
            let Err(err) = normalize_url(raw) else {
                panic!("{raw} 应被拒绝");
            };
            assert!(
                err.to_string().contains(code),
                "{raw} → 应含 {code}，实际 {err}"
            );
        }
    }

    #[test]
    fn normalize_upgrades_http_and_keeps_https() {
        let Ok(u) = normalize_url("http://api.open-meteo.com/v1/forecast?x=1") else {
            panic!("合法 http 应通过");
        };
        assert_eq!(u.scheme(), "https", "http 必须强制升级 https");
        assert_eq!(u.host_str(), Some("api.open-meteo.com"));
        let Ok(u) = normalize_url("https://example.com/a") else {
            panic!("合法 https 应通过");
        };
        assert_eq!(u.as_str(), "https://example.com/a");
        let Err(err) = normalize_url(&format!("https://example.com/{}", "a".repeat(2100))) else {
            panic!("超长必须拒绝");
        };
        assert!(err.to_string().contains("webfetch_invalid_url"));
    }

    #[test]
    fn same_host_redirect_rules() {
        let parse = |u: &str| -> Url {
            match Url::parse(u) {
                Ok(u) => u,
                Err(e) => panic!("测试 URL 非法 {u}: {e}"),
            }
        };
        let ok = |a: &str, b: &str| same_host_permitted(&parse(a), &parse(b));
        assert!(ok("https://example.com/a", "https://example.com/b"));
        assert!(
            ok("https://www.example.com/", "https://example.com/"),
            "www 归一"
        );
        assert!(!ok("https://example.com/", "https://other.com/"), "跨 host");
        assert!(
            !ok("https://example.com/", "http://example.com/"),
            "协议降级不跟随"
        );
    }

    #[test]
    fn preapproved_domains() {
        assert!(is_preapproved_web_fetch_url(
            "https://doc.rust-lang.org/std/"
        ));
        assert!(is_preapproved_web_fetch_url(
            "https://learn.microsoft.com/en-us/dotnet/"
        ));
        assert!(is_preapproved_web_fetch_url(
            "https://wordpress.org/documentation/"
        ));
        assert!(is_preapproved_web_fetch_url(
            "https://wordpress.org/documentation/article/x/"
        ));
        assert!(
            !is_preapproved_web_fetch_url("https://wordpress.org/other/"),
            "路径限定"
        );
        assert!(
            !is_preapproved_web_fetch_url("https://api.open-meteo.com/v1"),
            "非白名单"
        );
        assert!(
            !is_preapproved_web_fetch_url("https://doc.rust-lang.org/%2e%2e/etc"),
            "编码绕过拒绝预审批"
        );
        assert!(
            !is_preapproved_web_fetch_url("http://doc.rust-lang.org/"),
            "非 https"
        );
    }

    #[test]
    fn html_markdown_pipeline() {
        let md = html_to_markdown(
            "<!-- c --><html><head><script>var x=1;</script><style>p{}</style></head>\
             <body><h1>Title</h1><p>see <a href=\"https://e.com\">link</a></p>\
             <ul><li>one</li><li>two</li></ul><br/><div>tail</div>&nbsp;&amp;&amp;lt;</body></html>",
        );
        assert!(md.contains("# Title"), "标题转换：{md}");
        assert!(md.contains("[link](https://e.com)"), "链接转换：{md}");
        assert!(md.contains("\n- one"), "列表转换：{md}");
        assert!(md.contains("tail"), "正文保留：{md}");
        assert!(
            md.contains(" &&lt;"),
            "实体解码（&nbsp;&amp;&amp;lt; → \" &&lt;\"，&amp;lt; 单次解码为字面量）：{md}"
        );
        assert!(!md.contains("<script"), "脚本剥离：{md}");
        assert!(!md.contains("<!--"), "注释剥离：{md}");
    }

    // ---------------- UA 与非 2xx 语义（UA+限流透出单） ----------------

    /// 空模型源（UA/状态语义测试不触模型段——resolve_model 永不被调）。
    struct NoopModelSource;

    #[async_trait::async_trait]
    impl llm::ModelSource for NoopModelSource {
        async fn session_model(
            &self,
            _tenant_id: uuid::Uuid,
            _session_id: uuid::Uuid,
        ) -> util::AppResult<Option<uuid::Uuid>> {
            Ok(None)
        }
        async fn global_default(
            &self,
            _tenant_id: uuid::Uuid,
        ) -> util::AppResult<Option<uuid::Uuid>> {
            Ok(None)
        }
        async fn binding(
            &self,
            _tenant_id: uuid::Uuid,
            _model_id: uuid::Uuid,
        ) -> util::AppResult<llm::ResolvedModel> {
            Err(util::AppError::Invalid(
                "noop：UA/状态语义测试不触模型段".into(),
            ))
        }
    }

    fn noop_resolver() -> Arc<llm::ModelResolver> {
        Arc::new(llm::ModelResolver::new(Arc::new(NoopModelSource)))
    }

    /// 单请求 mock HTTP/1.1（gating_chain_tests HttpCapture 同款手写路数）：
    /// 捕获请求头（小写名），回给定状态行/附加头/体。返回（地址, 捕获任务）。
    async fn spawn_mock(
        status_line: &'static str,
        extra_headers: Vec<(&'static str, &'static str)>,
        body: &'static str,
    ) -> (
        std::net::SocketAddr,
        tokio::task::JoinHandle<Vec<(String, String)>>,
    ) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|e| panic!("bind 回环失败: {e}"));
        let addr = listener
            .local_addr()
            .unwrap_or_else(|e| panic!("local_addr: {e}"));
        let join = tokio::spawn(async move {
            let (mut sock, _) = listener
                .accept()
                .await
                .unwrap_or_else(|e| panic!("accept 失败: {e}"));
            let mut buf = Vec::new();
            let mut tmp = [0u8; 2048];
            let header_end = loop {
                match sock.read(&mut tmp).await {
                    Ok(0) | Err(_) => panic!("mock 请求头读取中断"),
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                }
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos;
                }
                if buf.len() > 64 * 1024 {
                    panic!("mock 请求头超限");
                }
            };
            let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
            let headers: Vec<(String, String)> = head
                .lines()
                .skip(1) // 请求行
                .filter_map(|l| l.split_once(':'))
                .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                .collect();
            let mut resp = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n",
                body.len()
            );
            for (k, v) in extra_headers {
                resp.push_str(&format!("{k}: {v}\r\n"));
            }
            resp.push_str("\r\n");
            resp.push_str(body);
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
            headers
        });
        (addr, join)
    }

    fn captured_ua(headers: &[(String, String)]) -> String {
        headers
            .iter()
            .find(|(k, _)| k == "user-agent")
            .map(|(_, v)| v.clone())
            .unwrap_or_default()
    }

    /// UA 默认面：描述性自报（产品名 + 包版本 + 仓库地址）。
    #[test]
    fn default_user_agent_is_descriptive() {
        let ua = default_user_agent();
        assert!(ua.starts_with("adk-agent/"), "UA 必须自报产品身份：{ua}");
        assert!(
            ua.contains(env!("CARGO_PKG_VERSION")),
            "UA 必须带编译期包版本：{ua}"
        );
        assert!(
            ua.contains("(+https://github.com/mengjunwei/adk-agent)"),
            "UA 必须带仓库地址注记：{ua}"
        );
    }

    /// 桥构造面：默认 = 描述性 UA；覆盖 = 原样生效（trim）；空白覆盖 = 回默认
    ///（[web_fetch] user_agent 缺省空串直通语义）。
    #[test]
    fn bridge_user_agent_default_and_override() {
        let bridge =
            WebFetchBridge::new(noop_resolver()).unwrap_or_else(|e| panic!("默认构造失败：{e}"));
        assert_eq!(
            bridge.user_agent,
            default_user_agent(),
            "默认构造 = 描述性自报 UA"
        );
        let bridge = WebFetchBridge::with_user_agent(noop_resolver(), "  TestBot/2.0 (; probe) ")
            .unwrap_or_else(|e| panic!("覆盖构造失败：{e}"));
        assert_eq!(
            bridge.user_agent, "TestBot/2.0 (; probe)",
            "覆盖 UA trim 后原样生效"
        );
        let bridge = WebFetchBridge::with_user_agent(noop_resolver(), "   ")
            .unwrap_or_else(|e| panic!("空覆盖构造失败：{e}"));
        assert_eq!(bridge.user_agent, default_user_agent(), "空白覆盖 = 回默认");
    }

    /// mock 服务器收到的请求头断言（任务验收面①）：桥内默认 client 发出的
    /// user-agent = 描述性自报；覆盖构造的 client 原样发出覆盖值（浏览器形态
    /// 退路）。
    #[tokio::test]
    async fn mock_receives_descriptive_and_override_ua() {
        // ① 默认：描述性 UA 随请求发出
        let (addr, capture) = spawn_mock("200 OK", vec![], "ok").await;
        let bridge =
            WebFetchBridge::new(noop_resolver()).unwrap_or_else(|e| panic!("默认构造失败：{e}"));
        let url = Url::parse(&format!("http://{addr}/probe"))
            .unwrap_or_else(|e| panic!("mock URL 非法: {e}"));
        let resp = send_get(&bridge.client, &url)
            .await
            .unwrap_or_else(|e| panic!("mock 请求失败：{e}"));
        assert_eq!(resp.status(), 200);
        let headers = capture
            .await
            .unwrap_or_else(|e| panic!("mock 任务失败：{e}"));
        assert_eq!(
            captured_ua(&headers),
            default_user_agent(),
            "mock 必须收到描述性自报 UA"
        );
        // ② 覆盖：浏览器形态 UA 原样随请求发出
        let (addr, capture) = spawn_mock("200 OK", vec![], "ok").await;
        let bridge = WebFetchBridge::with_user_agent(noop_resolver(), BROWSER_USER_AGENT)
            .unwrap_or_else(|e| panic!("覆盖构造失败：{e}"));
        let url = Url::parse(&format!("http://{addr}/probe"))
            .unwrap_or_else(|e| panic!("mock URL 非法: {e}"));
        let resp = send_get(&bridge.client, &url)
            .await
            .unwrap_or_else(|e| panic!("mock 请求失败：{e}"));
        assert_eq!(resp.status(), 200);
        let headers = capture
            .await
            .unwrap_or_else(|e| panic!("mock 任务失败：{e}"));
        assert_eq!(
            captured_ua(&headers),
            BROWSER_USER_AGENT,
            "覆盖 UA 必须原样随请求发出（UA 嗅探 WAF 部署的退路）"
        );
    }

    /// mock 回 429 + Retry-After: 30（任务验收面②）：模型面文案含限流指引与
    /// 等待秒数（真实响应头读取 → 指引拼装全链）。
    #[tokio::test]
    async fn mock_429_exposes_rate_limit_guidance_with_retry_after() {
        let (addr, _capture) = spawn_mock(
            "429 Too Many Requests",
            vec![("Retry-After", "30")],
            "rate limited",
        )
        .await;
        let bridge =
            WebFetchBridge::new(noop_resolver()).unwrap_or_else(|e| panic!("构造失败：{e}"));
        let url = Url::parse(&format!("http://{addr}/probe"))
            .unwrap_or_else(|e| panic!("mock URL 非法: {e}"));
        let resp = send_get(&bridge.client, &url)
            .await
            .unwrap_or_else(|e| panic!("mock 请求失败：{e}"));
        let out = non_2xx_output("https://original.example/x", &url, &resp, Vec::new());
        assert_eq!(out.status, 429);
        assert!(
            out.result.contains("站点限流 status=429"),
            "限流指引必须在场：{}",
            out.result
        );
        assert!(
            out.result.contains("等待"),
            "等待建议必须在场：{}",
            out.result
        );
        assert!(
            out.result.contains("更换数据源"),
            "更换数据源建议必须在场：{}",
            out.result
        );
        assert!(
            out.result.contains("30 秒后重试"),
            "Retry-After 等待秒数必须透出：{}",
            out.result
        );
        assert!(!out.cache_hit, "失败态不进缓存");
        assert_eq!(out.url, "https://original.example/x");
    }

    /// mock 回 403（任务验收面②）：模型面文案含「站点拒绝自动抓取」反爬指引
    /// 与升级通道（browser_navigate）。
    #[tokio::test]
    async fn mock_403_exposes_anti_crawl_guidance() {
        let (addr, _capture) = spawn_mock("403 Forbidden", vec![], "denied").await;
        let bridge =
            WebFetchBridge::new(noop_resolver()).unwrap_or_else(|e| panic!("构造失败：{e}"));
        let url = Url::parse(&format!("http://{addr}/probe"))
            .unwrap_or_else(|e| panic!("mock URL 非法: {e}"));
        let resp = send_get(&bridge.client, &url)
            .await
            .unwrap_or_else(|e| panic!("mock 请求失败：{e}"));
        let out = non_2xx_output("https://original.example/x", &url, &resp, Vec::new());
        assert_eq!(out.status, 403);
        assert!(
            out.result.contains("站点拒绝自动抓取 status=403"),
            "反爬指引必须在场：{}",
            out.result
        );
        assert!(
            out.result.contains("browser_navigate"),
            "真浏览器升级通道指引必须在场：{}",
            out.result
        );
    }

    /// 指引分面矩阵：429/403/401/5xx/兜底各有「下一步」指引（不再笼统）；
    /// 无 Retry-After 头时不得出现 Retry-After 字样。
    #[test]
    fn guidance_matrix_covers_status_faces() {
        let t = non_2xx_guidance(429, "Too Many Requests", None);
        assert!(
            t.contains("站点限流 status=429") && t.contains("更换数据源"),
            "429 指引：{t}"
        );
        assert!(!t.contains("Retry-After"), "无头不得出现 Retry-After：{t}");
        let t = non_2xx_guidance(403, "Forbidden", None);
        assert!(
            t.contains("站点拒绝自动抓取 status=403") && t.contains("browser_navigate"),
            "403 指引：{t}"
        );
        let t = non_2xx_guidance(401, "Unauthorized", None);
        assert!(t.contains("认证") && t.contains("gh"), "401 指引：{t}");
        let t = non_2xx_guidance(503, "Service Unavailable", Some("60"));
        assert!(
            t.contains("status=503") && t.contains("60 秒后重试"),
            "5xx 指引 + Retry-After：{t}"
        );
        let t = non_2xx_guidance(404, "Not Found", None);
        assert!(
            t.contains("HTTP 404") && t.contains("更换数据源"),
            "兜底指引：{t}"
        );
    }

    /// Retry-After 三形态解析：纯数字直读；HTTP-date 折算秒数；过期 = 立即重试；
    /// 非标准值原样透传；空白/缺省 = 空串。
    #[test]
    fn retry_after_parses_digits_dates_and_garbage() {
        assert_eq!(retry_after_note(None), "", "无头 = 空串");
        assert_eq!(retry_after_note(Some("  ")), "", "空白 = 空串");
        assert!(
            retry_after_note(Some("30")).contains("30 秒后重试"),
            "数字形态直读秒数"
        );
        // 未来 HTTP-date → 折算秒数（±容差：测试机时钟抖动）
        let future = (chrono::Utc::now() + chrono::Duration::seconds(90))
            .format("%a, %d %b %Y %H:%M:%S GMT")
            .to_string();
        let note = retry_after_note(Some(&future));
        let secs: i64 = note
            .split("等待 ")
            .nth(1)
            .and_then(|s| s.split(' ').next())
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| panic!("date 形态应折算秒数：{note}"));
        assert!(
            (60..=120).contains(&secs),
            "折算秒数应近 90，实际 {secs}：{note}"
        );
        // 过期 HTTP-date → 立即重试
        let note = retry_after_note(Some("Wed, 21 Oct 2015 07:28:00 GMT"));
        assert!(
            note.contains("已过") && note.contains("立即重试"),
            "过期限令提示立即重试：{note}"
        );
        // 非标准值原样透传
        let note = retry_after_note(Some("soon-ish"));
        assert!(
            note.contains("soon-ish") && note.contains("非标准"),
            "非标准值原样透传：{note}"
        );
    }
}
