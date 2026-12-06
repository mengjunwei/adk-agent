//! 分层配置：默认值 → TOML 文件 → ADK_ 前缀 env 覆盖（__ 分层）。
//! 二分原则：部署拓扑与凭证进文件，租户业务配置进 DB（后续计划）。
use figment::Figment;
use figment::providers::{Env, Format, Toml};
use serde::{Deserialize, Serialize};
use util::{AppError, AppResult};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    #[default]
    Solo,
    Cluster,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct ServerSection {
    pub listen: String,
}

impl Default for ServerSection {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:0".into(),
        } // 0 = 随机端口（桌面内嵌）
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct DatabaseSection {
    pub backend: String, // "sqlite" | "mysql" | "postgres"
    #[serde(default)]
    pub dsn: String,
}

impl Default for DatabaseSection {
    fn default() -> Self {
        Self {
            backend: "sqlite".into(),
            dsn: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct StorageSection {
    pub backend: String,
    pub endpoint: String,
    pub bucket: String,
}

impl Default for StorageSection {
    fn default() -> Self {
        Self {
            backend: "local".into(),
            endpoint: String::new(),
            bucket: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct KvSection {
    pub backend: String,
    pub addrs: Vec<String>,
}

impl Default for KvSection {
    fn default() -> Self {
        Self {
            backend: "memory".into(),
            addrs: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct ClusterSection {
    pub seeds: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct TelemetrySection {
    pub otlp_endpoint: Option<String>,
    pub log_level: String,
}

impl TelemetrySection {
    fn default_level() -> String {
        "info".into()
    }
}

impl Default for TelemetrySection {
    fn default() -> Self {
        Self {
            otlp_endpoint: None,
            log_level: Self::default_level(),
        }
    }
}

/// scheduler 域配置（二期 P2 触发层）：驱动循环装配参数。
/// 消费侧（worker 消费 enqueue 的 run）归 goal 域 worker（主控 Task 6 产物，
/// 队列名中性 "tasks" 双方对齐）。
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct SchedulerSection {
    /// 总开关：false 时全链零装配（无驱动循环、health capabilities 不带 scheduler 位）
    pub enabled: bool,
    /// durable run enqueue 队列名（中性 "tasks"——goal/scheduler 共享同一 worker）
    pub queue: String,
    /// 驱动循环空闲轮询间隔（毫秒）
    pub poll_interval_ms: u64,
    /// MissedFirePolicy::CatchUp 的补跑上限
    pub catch_up_limit: u32,
    /// schedule store 独立 SQLite 文件 DSN（与业务库物理隔离，双池裁决沿用）
    pub dsn: String,
}

impl Default for SchedulerSection {
    fn default() -> Self {
        Self {
            enabled: false,
            queue: "tasks".into(),
            poll_interval_ms: 1_000,
            catch_up_limit: 3,
            dsn: "sqlite://data/adk-schedules.db?mode=rwc".into(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct AppConfig {
    pub profile: Profile,
    pub server: ServerSection,
    pub database: Option<DatabaseSection>,
    pub storage: Option<StorageSection>,
    pub kv: Option<KvSection>,
    pub cluster: Option<ClusterSection>,
    pub telemetry: TelemetrySection,
    /// scheduler 域（二期 P2 触发层）：默认关闭——enabled=true 时装配驱动循环
    pub scheduler: SchedulerSection,
    /// board 域（二期 board P4）：默认关闭——enabled=true 时装配板工具/消费注入
    pub board: BoardSection,
}

/// board 域配置（二期 board P4）：开关语义只控制板工具与消费注入
///（pending 通道与板域整体缺席的粒度权衡，登记 deviations——cortex 为
/// "pending 恒用"三粒度）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, rename_all = "lowercase")]
pub struct BoardSection {
    /// 板工具 + 消费注入总开关（默认关闭，cortex BoardConfig.enabled 默认 false 同款）
    pub enabled: bool,
}

/// 装载分层配置：默认值 → TOML 文件 → `ADK_` 前缀 env 覆盖（`__` 分层）。
/// `path` 为 `None` 时尝试当前目录 `config.toml`（不存在则仅用默认 + env）。
pub fn load<'a>(path: impl Into<Option<&'a str>>) -> AppResult<AppConfig> {
    let mut fig = Figment::new();
    match path.into() {
        Some(p) => {
            if !std::path::Path::new(p).exists() {
                return Err(AppError::Invalid(format!("配置文件不存在：{p}")));
            }
            fig = fig.merge(Toml::file(p));
        }
        None => {
            let default_file = std::path::Path::new("config.toml");
            if default_file.exists() {
                fig = fig.merge(Toml::file(default_file));
            }
        }
    }
    fig = fig.merge(Env::prefixed("ADK_").split("__"));
    let mut cfg: AppConfig = fig
        .extract()
        .map_err(|e| AppError::Invalid(format!("配置装载失败：{e}")))?;
    // solo 省略段取默认：SQLite 本地 / 本地盘 / 内存 kv
    if cfg.profile == Profile::Solo {
        cfg.database.get_or_insert_with(DatabaseSection::default);
        cfg.storage.get_or_insert_with(StorageSection::default);
        cfg.kv.get_or_insert_with(KvSection::default);
    }
    Ok(cfg)
}

impl AppConfig {
    /// profile × 段交叉校验：不匹配段的组合启动报错（不静默忽略）。
    pub fn validate(&self) -> AppResult<()> {
        match self.profile {
            Profile::Solo => {
                if self.cluster.is_some() {
                    return Err(AppError::Invalid(
                        "profile=solo 不允许配置 [cluster] 段".into(),
                    ));
                }
                if let Some(db) = &self.database
                    && db.backend != "sqlite"
                {
                    return Err(AppError::Invalid(format!(
                        "profile=solo 数据库后端必须是 sqlite，实际 {}",
                        db.backend
                    )));
                }
                Ok(())
            }
            Profile::Cluster => {
                let Some(db) = &self.database else {
                    return Err(AppError::Invalid(
                        "profile=cluster 必须配置 [database]".into(),
                    ));
                };
                if !matches!(db.backend.as_str(), "mysql" | "postgres") {
                    return Err(AppError::Invalid(format!(
                        "profile=cluster 数据库后端必须是 mysql/postgres，实际 {}",
                        db.backend
                    )));
                }
                if self.storage.as_ref().map(|s| s.backend.as_str()) != Some("s3") {
                    return Err(AppError::Invalid(
                        "profile=cluster 存储后端必须是 s3".into(),
                    ));
                }
                if self.kv.as_ref().map(|k| k.backend.as_str()) != Some("redis") {
                    return Err(AppError::Invalid(
                        "profile=cluster kv 后端必须是 redis".into(),
                    ));
                }
                Ok(())
            }
        }
    }
}

/// 导出 JSON Schema（供编辑器校验配置文件）。
pub fn schema_json() -> String {
    serde_json::to_string_pretty(&schemars::schema_for!(AppConfig)).unwrap_or_default()
}
