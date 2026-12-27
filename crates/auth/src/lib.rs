//! 认证与组织权限合一 crate（原 authn/authz 双 crate 并列合并，item 160 期 7——
//! 对标上游 adk-auth 单 crate 形态）：
//! - authn：认证——argon2id 口令哈希 + JWT 签发校验 + API Token（OIDC SSO 接口
//!   经 feature "oidc" 预留，实现方由 L4 装配注入）；
//! - authz：组织权限——GrantsBook 判定 + TenantTeamService 写面 + 保护规则
//!   （权限码字面源 auth::authz::perms::CATALOG）。
//!
//! 两模块无相互依赖、纯并列合并；kv-core 随 authz 判定缓存带入。

pub mod authn;
pub mod authz;
