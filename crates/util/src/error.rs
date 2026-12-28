//! 错误码分段信封（全项目唯一错误出口）。
//! 分段：0 成功 | 1000 参数 | 2000 认证 | 3000 权限 | 4000 业务 | 5000 数据库 | 6000 网络与上游 | 9000 内部
use serde::{Deserialize, Serialize};

pub struct ErrorCode;
impl ErrorCode {
    pub const OK: i32 = 0;
    // 1000-1999 参数
    pub const INVALID_PARAM: i32 = 1001;
    pub const BODY_PARSE: i32 = 1002;
    // 2000-2999 认证
    pub const UNAUTHENTICATED: i32 = 2001;
    pub const TOKEN_EXPIRED: i32 = 2002;
    pub const BAD_CREDENTIAL: i32 = 2003;
    // 3000-3999 权限
    pub const PERMISSION_DENIED: i32 = 3001;
    pub const RESOURCE_NOT_FOUND: i32 = 3002;
    // 4000-4999 业务（子段：4001-4099 会话 | 4100-4199 run | 4200-4299 审批 | 4300-4399 模型 | 4400-4499 MCP | 4500-4599 artifact | 4600-4699 audit | 4700-4799 组织 | 4800-4899 压缩包安装；未列域按需追加并登记）
    pub const SESSION_NOT_FOUND: i32 = 4001;
    pub const SESSION_CONFLICT: i32 = 4002; // 单会话单活跃 run 冲突
    pub const RUN_NOT_ACTIVE: i32 = 4101;
    pub const APPROVAL_REJECTED: i32 = 4201;
    pub const MODEL_UNAVAILABLE: i32 = 4301;
    pub const MCP_UNREACHABLE: i32 = 4401;
    pub const ARTIFACT_TOO_LARGE: i32 = 4501;
    pub const AUDIT_WRITE_FAILED: i32 = 4601;
    // 4700-4799 组织域（租户 / 团队 / 成员 / 角色的保护规则；消息面向用户）
    pub const LAST_TENANT_ADMIN: i32 = 4701;
    pub const BUILTIN_ROLE_IMMUTABLE: i32 = 4702;
    pub const ROLE_IN_USE: i32 = 4703;
    pub const LAST_PLATFORM_ADMIN: i32 = 4704;
    pub const NOT_TENANT_MEMBER: i32 = 4705;
    /// 内置租户保护（批③ QA 格④收口 P1-E/P1-F）：内置 default 租户停用/删除显式拒绝
    pub const BUILTIN_TENANT_PROTECTED: i32 = 4706;
    /// 租户终态拒绝（批③ QA 格②③收口 P1-A/P2-B/P3-D 连带）：已停用/已软删租户的
    /// 成员登录与行修改显式拒绝（终态语义与迁移 17 一致：status 1 启用/0 停用、
    /// archived_at 非空=已删）
    pub const TENANT_INACTIVE: i32 = 4707;
    /// 租户名全局唯一（QA 补漏扫 D-2）：新建/改名撞占用即拒——同时封死「新建
    /// 第二台 default 抢保护锚」绕过面（BUILTIN_TENANT_NAME 名称锚闭环件）
    pub const TENANT_NAME_TAKEN: i32 = 4708;
    // 4800-4899 压缩包安装子段（技能/插件 zip、tar.gz 上传安装；纯 REST 域不涉 SSE）
    /// 压缩包超限（原始包超 max_archive_bytes 或解压后总字节超 max_unpacked_bytes / 文件数超限，防 zip bomb）——HTTP 413
    pub const ARCHIVE_TOO_LARGE: i32 = 4801;
    /// 压缩包格式/路径不安全（非 zip/gzip 伪装格式、.tar.xz、Zip Slip ../、绝对路径、盘符、符号链接/硬链接条目）——HTTP 400
    pub const ARCHIVE_UNSAFE: i32 = 4802;
    /// 包内容结构或清单无效（缺 SKILL.md、frontmatter 解析失败、缺 plugin.json 且无根技能、MCP 配置格式不兼容）——HTTP 400
    pub const ARCHIVE_INVALID: i32 = 4803;
    /// 同名冲突（团队内 slug / name 或 MCP slug 冲突且未开 replace=true）——HTTP 409
    pub const ARCHIVE_CONFLICT: i32 = 4804;
    // 5000-5999 数据库
    pub const DB_CONSTRAINT: i32 = 5001;
    pub const DB_UNAVAILABLE: i32 = 5002;
    pub const DB_MIGRATION_VERSION: i32 = 5003;
    // 6000-6999 网络与上游
    pub const UPSTREAM_NETWORK: i32 = 6001;
    pub const LLM_UPSTREAM: i32 = 6002;
    pub const UPSTREAM_TIMEOUT: i32 = 6003;
    // 9000-9999 内部
    pub const INTERNAL: i32 = 9001;
    pub const SANDBOX_FAILURE: i32 = 9101;
    pub const OBJECT_STORE_FAILURE: i32 = 9102;
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, rename_all = "camelCase")]
pub struct ErrorEnvelope {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
    pub trace_id: String,
}

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    Invalid(String),
    /// 模型不可用（解析不到可执行模型 / provider 构造失败）——业务子段 4301
    /// MODEL_UNAVAILABLE（L0 扩点：契约审查 I4-1 定稿，run 启动前的模型解析失败归此）。
    /// item 186 期A 增补归属：**模型能力不匹配的带图 run 入口硬拒**（非视觉模型
    /// 加图片附件的组合）同样归此变体——定夺依据：拒绝原因是「模型能力不匹配」
    /// 而非参数格式错误（附件本身合法），与绑定供应商悬挂/停用同类（模型域能力
    /// 解析失败，QA-DEF-P2-14 归位口径）；不走 1001 参数段。
    #[error("模型不可用：{0}")]
    ModelUnavailable(String),
    /// 会话无活跃 run（steer/cancel 落空）——业务子段 4101 RUN_NOT_ACTIVE
    /// （L0 扩点：契约审查 I4-2 定稿；cancel 幂等面仍以 Ok(false) 表达，此变体供 steer 等
    /// 需要显式报错的路径使用）。
    #[error("会话无活跃 run：{0}")]
    RunNotActive(String),
    #[error("未认证")]
    Unauthenticated,
    #[error("无权访问")]
    Forbidden,
    #[error("资源不存在")]
    NotFound,
    #[error("会话冲突：{0}")]
    Conflict(String),
    #[error("校验失败：{0}")]
    Validation(String),
    #[error("数据库错误")]
    Database(String),
    #[error("上游服务错误")]
    Upstream(String),
    #[error("上游超时")]
    Timeout,
    #[error("内部错误")]
    Internal(String),
    #[error("沙箱故障")]
    Sandbox(String),
    #[error("对象存储故障")]
    ObjectStore(String),
    /// 组织域业务错误——4700-4799 子段：码由调用方给出（语义名常量：`LAST_TENANT_ADMIN` 等，值 4701–4707 不变），
    /// 消息面向用户直接透出（如「不能移除最后一个租户管理员」）。
    #[error("{1}")]
    Org(i32, String),
}

pub type AppResult<T> = Result<T, AppError>;

/// 借用版映射（AppError 无 Clone；错误收尾需先转信封再返回原错误时使用，
/// 保证 code 分段映射逻辑单点）。Message 细节与消费版完全一致。
impl From<&AppError> for ErrorEnvelope {
    fn from(err: &AppError) -> Self {
        use AppError::*;
        let (code, message, detail) = match err {
            Invalid(m) => (ErrorCode::INVALID_PARAM, m.clone(), None),
            // 业务子段精确归位：模型解析失败 4301（QA-DEF-P2-14：内层点名文案
            // 透出——「供应商已删除，请重选」类引导必须到达用户面，不再吞成
            // 「模型不可用」天书）、无活跃 run 4101（细节不透出）
            ModelUnavailable(m) => (
                ErrorCode::MODEL_UNAVAILABLE,
                format!("模型不可用：{m}"),
                None,
            ),
            RunNotActive(_) => (ErrorCode::RUN_NOT_ACTIVE, "会话无活跃 run".into(), None),
            Unauthenticated => (ErrorCode::UNAUTHENTICATED, "未认证".into(), None),
            // Forbidden 与 NotFound 统一文案（防探测合并，设计 §2.5）
            Forbidden => (ErrorCode::PERMISSION_DENIED, "资源不存在".into(), None),
            NotFound => (ErrorCode::RESOURCE_NOT_FOUND, "资源不存在".into(), None),
            Conflict(m) => (ErrorCode::SESSION_CONFLICT, format!("会话冲突：{m}"), None),
            Validation(m) => (ErrorCode::INVALID_PARAM, format!("校验失败：{m}"), None),
            Database(_) => (ErrorCode::DB_UNAVAILABLE, "数据库错误".into(), None), // 细节不透出
            Upstream(_) => (ErrorCode::UPSTREAM_NETWORK, "上游服务错误".into(), None),
            Timeout => (ErrorCode::UPSTREAM_TIMEOUT, "上游超时".into(), None),
            Internal(_) => (ErrorCode::INTERNAL, "内部错误".into(), None), // 细节不透出
            Sandbox(_) => (ErrorCode::SANDBOX_FAILURE, "沙箱故障".into(), None),
            ObjectStore(_) => (ErrorCode::OBJECT_STORE_FAILURE, "对象存储故障".into(), None),
            Org(code, m) => (*code, m.clone(), None),
        };
        ErrorEnvelope {
            code,
            message,
            detail,
            trace_id: String::new(),
        }
    }
}

impl From<AppError> for ErrorEnvelope {
    fn from(err: AppError) -> Self {
        Self::from(&err)
    }
}
