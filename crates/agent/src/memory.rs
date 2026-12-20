//! 长期记忆域装配（adk-memory 3.0 双后端：单机 SQLite / 集群 PG，`[memory]` 配置驱动）。
//!
//! 装配面（唯一入口 [`build_memory_service`]，server-core `build_domain_services`
//! 消费）：`enabled=false` → `None`（零构造零泄漏缺省）；`enabled=true` → 按
//! backend 构造 [`adk_memory::SqliteMemoryService`] / [`adk_memory::PostgresMemoryService`]
//! 并推送 schema（migrate）。V1 纯关键词：不接 EmbeddingProvider——SQLite 侧
//! FTS5、PG 侧检索走自带 tsvector 关键词回落；向量语义检索留后续批次。
//!
//! profile 交叉校验（[`validate_memory_config`]，装配处启动即拒）：cluster +
//! sqlite 记忆后端为配置错误（集群态须 PG——共享库多节点读写，SQLite 本地文件
//! 无法跨节点）；solo + postgres 合法（记忆后端选择与部署拓扑解耦）。
//!
//! 隔离映射（[`memory_identity`]，V1）：`MemoryServiceAdapter` 构造期绑定
//! app_name=tenant_id、user_id=owner_user_id、project_id=None——与
//! [`crate::identity::identity_of`]（会话 AdkIdentity）同源同形，记忆隔离边界
//! 与会话身份一致；team_id 入参为 team 作用域预留（V1 不消费——team 维度落
//! project 语义留后续批次）。
//!
//! pgvector 必要性（源码实据，adk-memory 3.0.0 postgres.rs）：`migrate()` 的
//! v1 建表 SQL **无条件**执行 `CREATE EXTENSION IF NOT EXISTS vector` 且带
//! `embedding vector(1536)` 列（无 provider 时默认 1536 维）——纯关键词用法
//! **仍要求 PG 服务器装有 pgvector 扩展**（检索路径不需要，建表路径需要）。
use std::sync::Arc;

use config::{MemoryBackend, MemorySection, Profile};
use util::{AppError, AppResult};
use uuid::Uuid;

/// 记忆身份映射产物（`MemoryServiceAdapter::new` 构造期绑定的三元组）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryIdentity {
    /// 租户隔离键（= 会话 AdkIdentity.app_name，tenant_id 字符串形式）。
    pub app_name: String,
    /// 属主隔离键（= 会话 AdkIdentity.user_id，owner_user_id 字符串形式）。
    pub user_id: String,
    /// 项目作用域（V1 恒 None=全局档；team 作用域落地后经此承载）。
    pub project_id: Option<String>,
}

/// 隔离映射（V1）：app_name=tenant_id、user_id=owner_user_id、project_id=None。
///
/// `team_id` 入参为 team 作用域预留位（V1 不消费）；返回值供
/// `adk_memory::MemoryServiceAdapter::new(svc, app_name, user_id)` 构造期绑定
/// ——每 run 装配段构造（service.rs assemble），共享后端、身份随 run。
pub fn memory_identity(
    tenant_id: Uuid,
    owner_user_id: Uuid,
    team_id: Option<Uuid>,
) -> MemoryIdentity {
    // V1 预留：team 作用域后续经 project 维度落地（project_id=Some(team 键)）
    let _ = team_id;
    MemoryIdentity {
        app_name: tenant_id.to_string(),
        user_id: owner_user_id.to_string(),
        project_id: None,
    }
}

/// 装配校验（profile × `[memory]` 交叉收口，构造前置）：
/// - cluster + sqlite：配置错误——集群态须 PG（本地文件无法跨节点共享）；
/// - postgres 后端 dsn 必填非空（enabled 时）；
/// - solo 任意后端合法（solo+postgres 为合法形态）；
/// - enabled=false 全放行（kill switch 关，不触碰其余字段）。
pub fn validate_memory_config(profile: Profile, section: &MemorySection) -> AppResult<()> {
    if !section.enabled {
        return Ok(());
    }
    if profile == Profile::Cluster && section.backend == MemoryBackend::Sqlite {
        return Err(AppError::Invalid(
            "[memory] 集群态须 PG——profile=cluster 禁用 sqlite 记忆后端（本地文件无法跨节点共享），请配置 backend = \"postgres\" 与 [memory.postgres] dsn".into(),
        ));
    }
    if section.backend == MemoryBackend::Postgres && section.postgres.dsn.trim().is_empty() {
        return Err(AppError::Invalid(
            "[memory] backend=postgres 必须配置非空 [memory.postgres] dsn".into(),
        ));
    }
    Ok(())
}

/// SQLite 文件路径 → 连接 DSN（`mode=rwc` 自动建文件；与业务库双池隔离裁决沿用）。
fn sqlite_dsn(path: &str) -> String {
    format!("sqlite://{path}?mode=rwc")
}

/// PG 离线构造面：`connect_lazy` 池 + 无 EmbeddingProvider（V1 纯关键词），
/// **不要求活库连接**（惰性池仅做 DSN 解析校验，首次 IO 才真正拨号）——构造
/// 成功面测试即此形态。schema 推送（`migrate()`，含 pgvector 扩展/建表）由
/// [`build_memory_service`] 在启动路径对具体类型显式执行（MemoryService trait
/// 不含 migrate）：失败即启动失败（连接不通/扩展缺失 fail-fast）。
pub fn postgres_service_offline(dsn: &str) -> AppResult<Arc<adk_memory::PostgresMemoryService>> {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .connect_lazy(dsn)
        .map_err(|e| AppError::Invalid(format!("[memory] postgres dsn 非法：{e}")))?;
    Ok(Arc::new(adk_memory::PostgresMemoryService::from_pool(
        pool, None,
    )))
}

/// 记忆后端构造（装配唯一入口）：校验 → enabled=false 返回 None（零泄漏）→
/// 按 backend 构造并推送 schema（具体类型的显式 migrate）。失败即启动失败
/// （serve 装配段上抛）。
pub async fn build_memory_service(
    profile: Profile,
    section: &MemorySection,
) -> AppResult<Option<Arc<dyn adk_memory::MemoryService>>> {
    validate_memory_config(profile, section)?;
    if !section.enabled {
        return Ok(None);
    }
    let svc: Arc<dyn adk_memory::MemoryService> = match section.backend {
        MemoryBackend::Sqlite => {
            let dsn = sqlite_dsn(&section.sqlite.path);
            let svc = adk_memory::SqliteMemoryService::new(&dsn)
                .await
                .map_err(|e| AppError::Internal(format!("memory sqlite 连接失败：{e}")))?;
            svc.migrate()
                .await
                .map_err(|e| AppError::Internal(format!("memory sqlite 建表失败：{e}")))?;
            Arc::new(svc)
        }
        MemoryBackend::Postgres => {
            let svc = postgres_service_offline(&section.postgres.dsn)?;
            svc.migrate()
                .await
                .map_err(|e| AppError::Internal(format!("memory postgres 建表失败：{e}")))?;
            svc
        }
    };
    Ok(Some(svc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use config::{MemoryPostgresSection, MemorySqliteSection};

    #[test]
    fn identity_maps_tenant_owner_and_defers_team() {
        let t = Uuid::now_v7();
        let u = Uuid::now_v7();
        let team = Uuid::now_v7();
        let mid = memory_identity(t, u, Some(team));
        assert_eq!(mid.app_name, t.to_string(), "app_name=tenant_id 字符串形");
        assert_eq!(mid.user_id, u.to_string(), "user_id=owner_user_id 字符串形");
        assert_eq!(mid.project_id, None, "V1 project 恒 None（全局档）");
        // team_id 预留不消费：有无 team 映射产物一致（V1 冻结面，后续批次解冻）
        assert_eq!(memory_identity(t, u, None), mid);
    }

    #[test]
    fn validate_disabled_section_always_ok() {
        let section = MemorySection {
            enabled: false,
            backend: MemoryBackend::Sqlite,
            sqlite: MemorySqliteSection::default(),
            postgres: MemoryPostgresSection { dsn: String::new() },
        };
        validate_memory_config(Profile::Cluster, &section)
            .unwrap_or_else(|e| panic!("enabled=false 交叉校验必须放行：{e}"));
    }

    #[test]
    fn validate_cluster_with_sqlite_backend_is_error() {
        let section = MemorySection {
            enabled: true,
            backend: MemoryBackend::Sqlite,
            sqlite: MemorySqliteSection::default(),
            postgres: MemoryPostgresSection::default(),
        };
        let Err(err) = validate_memory_config(Profile::Cluster, &section) else {
            panic!("cluster+sqlite 必须报错（集群态须 PG）");
        };
        assert!(
            err.to_string().contains("集群态须 PG"),
            "错误信息必须说明集群态须 PG，实际：{err}"
        );
    }

    #[test]
    fn validate_solo_postgres_is_legal_and_cluster_postgres_requires_dsn() {
        // solo + postgres 合法（后端选择与部署拓扑解耦）
        let section = MemorySection {
            enabled: true,
            backend: MemoryBackend::Postgres,
            sqlite: MemorySqliteSection::default(),
            postgres: MemoryPostgresSection {
                dsn: "postgres://u:p@db:5432/mem".into(),
            },
        };
        validate_memory_config(Profile::Solo, &section)
            .unwrap_or_else(|e| panic!("solo+postgres 必须合法：{e}"));
        validate_memory_config(Profile::Cluster, &section)
            .unwrap_or_else(|e| panic!("cluster+postgres 合法：{e}"));
        // enabled + postgres 但 dsn 空：两 profile 均拒（连接串必填）
        let empty_dsn = MemorySection {
            enabled: true,
            backend: MemoryBackend::Postgres,
            sqlite: MemorySqliteSection::default(),
            postgres: MemoryPostgresSection { dsn: String::new() },
        };
        assert!(validate_memory_config(Profile::Solo, &empty_dsn).is_err());
        assert!(validate_memory_config(Profile::Cluster, &empty_dsn).is_err());
    }

    #[test]
    fn sqlite_dsn_forms_rwc_url_from_path() {
        assert_eq!(
            sqlite_dsn("data/adk-memory.db"),
            "sqlite://data/adk-memory.db?mode=rwc",
            "路径转 rwc DSN（自动建文件）"
        );
    }

    #[tokio::test]
    async fn postgres_offline_constructs_without_live_db() {
        // 构造成功面测试：惰性池仅解析 DSN（不拨号；真连 PG 的集成面挂 CI
        // db-matrix 特性标注，另行覆盖）。tokio 运行时必需——sqlx 0.9 惰性池
        // 创建期即 spawn 维护任务（纯 #[test] 离运行时构造即 panic）。
        let svc = postgres_service_offline("postgres://u:p@127.0.0.1:1/none")
            .unwrap_or_else(|e| panic!("离线构造不应失败：{e}"));
        let mid = memory_identity(Uuid::now_v7(), Uuid::now_v7(), None);
        let _ = adk_memory::MemoryServiceAdapter::new(
            svc as Arc<dyn adk_memory::MemoryService>,
            mid.app_name,
            mid.user_id,
        );
    }
}
