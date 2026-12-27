//! 认证与组织权限合一 crate（原 authn/authz 双 crate 并列合并，item 160 期 7——
//! 对标上游 adk-auth 单 crate 形态；item 170 期 3 起 audit 协议面+实现面并入，
//! 上游 adk-auth 内嵌审计精确同形，唯一 L 层逆向边 audit→http-api 消灭）：
//! - authn：认证——argon2id 口令哈希 + JWT 签发校验 + API Token（OIDC SSO 接口
//!   经 feature "oidc" 预留，实现方由 L4 装配注入）；
//! - authz：组织权限——GrantsBook 判定 + TenantTeamService 写面 + 保护规则
//!   （权限码字面源 auth::authz::perms::CATALOG）；
//! - audit：审计协议面（AuditRecorder/AuditQueryProvider，http-api 经 re-export
//!   shim 消费）+ 实现（写 audit_logs 分区表 + 治理审计桥，feature "audit" 门控，
//!   server-core/audit 透传开启——kill-switch 语义等价平移）。
//!
//! authn/authz 无相互依赖、纯并列合并；kv-core 随 authz 判定缓存带入。

pub mod audit;
pub mod authn;
pub mod authz;
