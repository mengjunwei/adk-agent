//! 会话域（item 170 归并后定层 L2——原 session-store crate 整体并入为 [`store`]
//! 模块，agent 等内核侧消费方同层横向先例 agent→tools/llm）：配置合并 / 删除
//! （硬删——事件级联在应用层）/ fork 前缀零复制 / adk_session 服务 trait 的
//! DB 存储适配。
pub mod store;

/// 兼容 re-export（原 session-store crate 根符号，item 170 期 1——消费方
/// `use session_store::` → `use session::` 机械替换零逻辑改动）。
pub use store::service::{
    DbSessionService, INITIAL_STATE_KEY, PARENT_SESSION_STATE_KEY, PROVIDER_STATE_KEY,
    TEAM_STATE_KEY,
};
pub use store::session::{DbSession, MemEvents};
pub use store::state::MemState;

use sea_orm::{
    ActiveModelTrait, ColumnTrait, ConnectionTrait, EntityTrait, IntoActiveModel, QueryFilter,
    QueryOrder, QuerySelect, Set, TransactionTrait,
};
use util::{AppError, AppResult};
use uuid::Uuid;

/// 团队域列表的项目过滤档（P2 项目域批 2）——见 [`SessionService::list_for_team`]。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProjectScope {
    /// 不过滤（缺省全部）
    #[default]
    All,
    /// 只列挂到指定项目的会话
    Assigned(Uuid),
}

pub type PurgeFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = AppResult<()>> + Send + 'a>>;

/// 会话硬删外部存储清理钩子（High-1：由 server-core 在 native 内核开启时注入 `agent` 原生
/// 清理实现，`session` crate 不反向依赖 `agent`）。实现必须幂等、可重入。
pub trait SessionPurgeListener: Send + Sync {
    /// 业务硬删事务提交前调用（返回 Err 会中止 purge，保证业务侧未删、可重试）：
    /// 取消 native 非终态 run、预占终态跳过标记、清理 native 派生行。
    fn before_session_purge<'a>(&'a self, tenant_id: Uuid, session_id: Uuid) -> PurgeFuture<'a>;
    /// 业务硬删事务提交成功后调用（会话行已物理删除）：二次清理 purge 窗口内可能新落入的
    /// steer/pending 残留。返回 Err 仅记录告警，不回滚已提交的会话删除。
    fn after_session_purge<'a>(&'a self, tenant_id: Uuid, session_id: Uuid) -> PurgeFuture<'a>;
}

pub struct SessionService {
    db: db_core::Database,
    transcript: transcript::TranscriptStore,
    purge_listener: std::sync::RwLock<Option<std::sync::Arc<dyn SessionPurgeListener>>>,
}

fn now_utc() -> sea_orm::prelude::DateTimeUtc {
    chrono::Utc::now()
}

fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

/// DTO 投影（providers bound-sessions 清单端点复用，QA-DEF-P2-09）。
///
/// 无模型感知变体（绑定模型行缺失时回显维持存储口径）；带模型行用
/// [`to_dto_with_model`]（item 110 低项 1：thinking 回显与实际下发同源）。
pub fn to_dto(m: db_entities::sessions::Model) -> wire::dto::SessionDto {
    to_dto_with_model(m, None)
}

/// 绑定模型行 → 该模型能否接收 effort/thinking 控制参数（回显降级判定源，与
/// `llm::factory::model_takes_effort` 运行时同源同判）：capabilities `thinking`
/// 经 `llm::ThinkingCapability` 三态判读（显式 false / 缺键 Unknown 保守皆不可
/// 下发），目录 `Unsupported` 姿态亦不可下发。
fn model_takes_effort_for_echo(model: &db_entities::llm_models::Model) -> bool {
    llm::factory::model_takes_effort(
        &model.model_key,
        llm::ThinkingCapability::from_caps_json(model.capabilities.as_ref()),
    )
}

/// DTO 投影（模型感知变体，item 110 低项 1——回显与实际下发同源）：会话显式非默认
/// 思考档在绑定模型不可下发 effort/thinking 时，运行时计划在
/// `ProviderFactory::build_with_thinking_plan` 降级 `Default`（模型默认不带参），
/// `effectiveThinkingLevel` 同源降级回显 `default`——修「设 medium 实际降级仍回显
/// medium」的回显/执行分裂。模型行缺失（未绑定/悬挂 model_id/取行失败）不降级：
/// 投影期无法定论（运行时走供应商默认锚），维持存储口径回显。
pub fn to_dto_with_model(
    m: db_entities::sessions::Model,
    model: Option<&db_entities::llm_models::Model>,
) -> wire::dto::SessionDto {
    // B 档解析回显（PM 契约：生效值与显式存储值分离——effective* 只读，不回写
    // settings）：经共享解析函数回显（存量非法值回默认，approvalPolicy 与运行时同源）。
    let settings: Option<wire::dto::SessionSettings> = m
        .settings
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    let explicit_thinking = m
        .settings
        .as_ref()
        .and_then(wire::dto::explicit_thinking_level_value);
    let degraded_to_default = match model {
        Some(mo) if !model_takes_effort_for_echo(mo) => {
            explicit_thinking.is_some_and(|s| s != "default")
        }
        _ => false,
    };
    let effective_thinking = if degraded_to_default {
        // 运行时真实下发 = Default（模型默认不带参），回显真实值
        "default".to_string()
    } else {
        m.settings
            .as_ref()
            .map(wire::dto::resolve_thinking_level)
            .unwrap_or_else(|| wire::dto::DEFAULT_THINKING_LEVEL.to_string())
    };
    let effective_approval = m
        .settings
        .as_ref()
        .map(wire::dto::resolve_approval_policy)
        .unwrap_or_else(|| wire::dto::DEFAULT_APPROVAL_POLICY.to_string());
    wire::dto::SessionDto {
        id: m.id.to_string(),
        title: m.title.unwrap_or_default(), // phase3 定稿 title 非 Option（缺省空串）
        model_id: m.model_id.map(|v| v.to_string()),
        settings,
        effective_thinking_level: effective_thinking,
        effective_approval_policy: effective_approval,
        source: i32::from(m.source), // phase3 定稿 source i32（1 web / 2 desktop / 3 api）
        fork_session_id: m.fork_session_id.map(|v| v.to_string()),
        fork_ordinal: m.fork_ordinal,
        created_at: m.created_at.to_rfc3339(),
        last_active_at: m.last_active_at.to_rfc3339(), // RFC3339（列表 Page 游标同口径）
        // 组织与权限基座（Task 4.2）：归属/可见性/属主投影；my_relation 由
        // 路由层按观察者补齐（域层无观察者上下文，恒空串）
        team_id: m.team_id.to_string(),
        visibility: i32::from(m.visibility),
        owner_user_id: m.owner_user_id.to_string(),
        my_relation: String::new(),
        project_id: m.project_id.to_string(),
    }
}

/// 会话绑定模型行按 id 批量解析（回显降级判定用）：悬挂 model_id（模型已删）→
/// 不入映射，回显维持存储口径。取行失败不阻断读面（warn 降级，与
/// `agent::thinking::session_thinking_plan_from_db` 读路径容错先例同口径）。
/// 注：按主键直取，来源为已过租户/可见性授权的会话行；投影输出仅五值枚举回显
/// 无敏感面，运行时绑定面（`llm::DbModelSource::binding`）仍全量校验租户。
async fn load_models_by_ids(
    db: &db_core::Database,
    model_ids: Vec<Uuid>,
) -> std::collections::HashMap<Uuid, db_entities::llm_models::Model> {
    if model_ids.is_empty() {
        return std::collections::HashMap::new();
    }
    match db_entities::llm_models::Entity::find()
        .filter(db_entities::llm_models::Column::Id.is_in(model_ids.clone()))
        .all(db.conn())
        .await
    {
        Ok(rows) => rows.into_iter().map(|m| (m.id, m)).collect(),
        Err(e) => {
            tracing::warn!(error = %e, "批量取会话绑定模型行失败，thinking 回显降级存储口径");
            std::collections::HashMap::new()
        }
    }
}

/// 会话行批次 → DTO（模型感知 thinking 回显，item 110 低项 1）：绑定模型行单查询
/// 批量解析后逐行投影（[`to_dto_with_model`]）。列表/聚合端点共用，替代
/// `rows.map(to_dto)` 逐行无模型投影。
pub async fn to_dtos_with_models(
    db: &db_core::Database,
    rows: Vec<db_entities::sessions::Model>,
) -> Vec<wire::dto::SessionDto> {
    let model_ids: Vec<Uuid> = rows.iter().filter_map(|r| r.model_id).collect();
    let models = load_models_by_ids(db, model_ids).await;
    rows.into_iter()
        .map(|r| {
            let bound = r.model_id.and_then(|mid| models.get(&mid));
            to_dto_with_model(r, bound)
        })
        .collect()
}

impl SessionService {
    pub fn new(db: db_core::Database, transcript: transcript::TranscriptStore) -> Self {
        Self {
            db,
            transcript,
            purge_listener: std::sync::RwLock::new(None),
        }
    }

    /// 注入会话硬删外部派生清理钩子（None 恢复无钩子）。装配期调用一次。
    pub fn set_purge_listener(&self, listener: Option<std::sync::Arc<dyn SessionPurgeListener>>) {
        *self
            .purge_listener
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = listener;
    }

    fn purge_listener_handle(&self) -> Option<std::sync::Arc<dyn SessionPurgeListener>> {
        self.purge_listener
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// 建会话：应用层生成 UUIDv7，title 物化截断（§2.2）。会话归属团队 `team_id`
    /// （团队是资源归属域；调用方负责解析团队并校验 `session:create`），可见性默认私有。
    /// `project_id`：可空挂点（P2 项目域——None = 未挂项目，存量零回填口径；调用方
    /// 负责校验项目存在且属本团队，R-b 防探测 404 语义在路由层）。
    #[allow(clippy::too_many_arguments)] // 挂点列齐平（project_id 增列）；结构体重构超出本批
    pub async fn create(
        &self,
        tenant_id: Uuid,
        team_id: Uuid,
        owner_user_id: Uuid,
        title: Option<&str>,
        model_id: Option<Uuid>,
        source: i16,
        project_id: Uuid,
        provider_id: Uuid,
        initial_settings: Option<serde_json::Value>,
    ) -> AppResult<Uuid> {
        let id = Uuid::now_v7();
        let initial_settings = initial_settings
            .map(|s| merge_settings(None, &s))
            .transpose()?;
        let title = title.map(|t| t.chars().take(256).collect::<String>()); // 应用层物化截断（§2.2）
        db_entities::sessions::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant_id),
            owner_user_id: Set(owner_user_id),
            team_id: Set(team_id),
            visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
            project_id: Set(project_id),
            provider_id: Set(provider_id),
            title: Set(title),
            model_id: Set(model_id),
            settings: Set(initial_settings),
            source: Set(source),
            fork_session_id: Set(None),
            fork_ordinal: Set(None),
            last_active_at: Set(now_utc()),
            created_at: Set(now_utc()),
            updated_at: Set(now_utc()),
        }
        .insert(self.db.conn())
        .await
        .map_err(db_err)?;
        Ok(id)
    }

    pub async fn get(&self, tenant_id: Uuid, id: Uuid) -> AppResult<wire::dto::SessionDto> {
        let m = db_entities::sessions::Entity::find_by_id(id)
            .filter(db_entities::sessions::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)?;
        let models = load_models_by_ids(&self.db, m.model_id.into_iter().collect()).await;
        let bound = m.model_id.and_then(|mid| models.get(&mid));
        Ok(to_dto_with_model(m, bound))
    }

    /// 团队域列表（组织基座 Task 4.4）：按归属团队过滤；`owner` 带出时取
    /// 「本人 ∪ `grant_ids` 授权会话」（spec §4.2 列表 = 自己的 ∪ 被授权的），
    /// `owner` 为 None（持 `session:manage_any`）时为全团队。其余口径与
    /// [`Self::list`] 同。`project`：项目过滤（P2 项目域——`Assigned` 指定项目 /
    /// `Unassigned` 未挂 / `All` 不过滤；列表过滤是查询语义，不适用资源 404 防探测，
    /// 无匹配即空列表——QA R-c 定稿口径）。
    pub async fn list_for_team(
        &self,
        team_id: Uuid,
        owner: Option<Uuid>,
        grant_ids: Vec<Uuid>,
        project: ProjectScope,
        limit: u64,
        before_last_active: Option<String>,
    ) -> AppResult<Vec<wire::dto::SessionDto>> {
        let mut q = db_entities::sessions::Entity::find()
            .filter(db_entities::sessions::Column::TeamId.eq(team_id));
        if let ProjectScope::Assigned(id) = project {
            q = q.filter(db_entities::sessions::Column::ProjectId.eq(id));
        }
        if owner.is_some() || !grant_ids.is_empty() {
            let mut cond = sea_orm::Condition::any();
            if let Some(owner) = owner {
                cond = cond.add(db_entities::sessions::Column::OwnerUserId.eq(owner));
            }
            if !grant_ids.is_empty() {
                cond = cond.add(db_entities::sessions::Column::Id.is_in(grant_ids));
            }
            q = q.filter(cond);
        }
        // 子代理子会话不出用户列表（同 list 语义）；方言分支收口 db-core::dialect
        //（返工对照 WSL 发现 #5——json_extract 在 PG 读路径 5002）
        q = q.filter(db_core::dialect::ctx_origin_not_subagent(
            sea_orm::ConnectionTrait::get_database_backend(self.db.conn()),
        ));
        // 空串游标归一化（QA-DEF-P2-03，owner 实测侧栏首屏 1001 死屏）：前端首屏固定
        // 携带 `before=`（FE1 起的翻页契约形态，cursor 初值 ''），query 层空值反序列化为
        // Some("")——按「无游标 = 首页」语义归一为 None，非空串才进 RFC3339 校验。
        if let Some(before) = before_last_active.filter(|s| !s.is_empty()) {
            let t = chrono::DateTime::parse_from_rfc3339(&before)
                .map_err(|_| AppError::Invalid("before 游标非 RFC3339".into()))?
                .with_timezone(&chrono::Utc);
            q = q.filter(db_entities::sessions::Column::LastActiveAt.lt(t));
        }
        let rows = q
            .order_by_desc(db_entities::sessions::Column::LastActiveAt)
            .limit(limit)
            .all(self.db.conn())
            .await
            .map_err(db_err)?;
        Ok(to_dtos_with_models(&self.db, rows).await)
    }

    /// 列表分页：覆盖索引扫描，零 events 访问（§2.3）；last_active_at < before 增量翻页。
    pub async fn list(
        &self,
        tenant_id: Uuid,
        owner: Option<Uuid>,
        limit: u64,
        before_last_active: Option<String>,
    ) -> AppResult<Vec<wire::dto::SessionDto>> {
        let mut q = db_entities::sessions::Entity::find()
            .filter(db_entities::sessions::Column::TenantId.eq(tenant_id))
            // 子代理子会话不出用户列表（spawn 内部会话泄漏——用户反馈）：spawn 链
            // create 时对 subagent- 前缀 session_id 注入 settings.ctx_origin 标记
            // （session::store create 稳态落库），此处 json_extract 过滤。唯一消费方
            // 是本会话列表（goal/子代理按 id 直取不走 list）；存量行由一次性运维
            // UPDATE 补标。
            .filter(db_core::dialect::ctx_origin_not_subagent(
                sea_orm::ConnectionTrait::get_database_backend(self.db.read_conn()),
            ))
            .order_by_desc(db_entities::sessions::Column::LastActiveAt)
            .limit(limit);
        if let Some(owner) = owner {
            q = q.filter(db_entities::sessions::Column::OwnerUserId.eq(owner));
        }
        if let Some(before) = before_last_active {
            // 游标为 to_dto 产出的 RFC3339 字符串（next_cursor 原样回传 ?before=）；
            // parse_from_rfc3339 产出 FixedOffset，回灌 Utc 后与列同口径比较
            if let Ok(t) = chrono::DateTime::parse_from_rfc3339(&before) {
                q = q.filter(
                    db_entities::sessions::Column::LastActiveAt.lt(t.with_timezone(&chrono::Utc)),
                );
            }
        }
        // 只读路径走读池（db-core §2.4：列表/回放等只读路径）
        let rows = q.all(self.db.read_conn()).await.map_err(db_err)?;
        Ok(to_dtos_with_models(&self.db, rows).await)
    }

    /// 更新：title 全量替换；model_id 覆盖切换；settings JSON 合并（浅合并键级覆盖，§2.2 settings 仅会话级覆盖项）。
    /// 入参为 phase3 定稿 wire::dto::SessionPatch（title/model_id/settings 可选字段）。
    pub async fn update(
        &self,
        tenant_id: Uuid,
        id: Uuid,
        patch: wire::dto::SessionPatch,
    ) -> AppResult<()> {
        let m = self.find_model(tenant_id, id).await?;
        // 合并 base 取自读出的行值（不依赖 into_active_model 产出的 ActiveValue 形态）；
        // approvalPolicy 归一/枚举校验/null 恢复默认语义见 merge_settings。
        let merged_settings = patch
            .settings
            .map(|p| merge_settings(m.settings.as_ref(), &p))
            .transpose()?;
        let mut am = m.into_active_model();
        if let Some(t) = patch.title {
            am.title = Set(Some(t.chars().take(256).collect()));
        }
        if let Some(model_id) = patch.model_id {
            // phase3 定稿 SessionPatch 含 model_id（UUID 字符串；解析失败按清除覆盖处理，回落全局默认）
            am.model_id = Set(Uuid::parse_str(&model_id).ok());
        }
        if let Some(merged) = merged_settings {
            am.settings = Set(Some(merged));
        }
        // 项目换挂（P2 决策①必选语义：只能换挂，摘除消失）。目标项目的存在性/
        // 团队归属校验在路由层（R-b 404）；非法串在此拒绝（路由层已先行校验，
        // 本分支防其它调用面）。
        if let Some(project) = patch.project_id {
            let pid = Uuid::parse_str(&project)
                .map_err(|_| AppError::Invalid("projectId 非 UUID".into()))?;
            am.project_id = Set(pid);
        }
        am.updated_at = Set(now_utc());
        am.update(self.db.conn()).await.map_err(db_err)?;
        Ok(())
    }

    /// 删除（硬删，2026-12-20 owner 裁定：全平台删除一律硬删——两段式 archive 相
    /// 退役，DELETE 即物理清除）。session_events 为分区表无 FK（豁免②），级联在
    /// 应用层执行（phase2 权威 transcript 只有 append/read/fork——事件行删除走
    /// db_entities；外置 blob 失去引用后成为孤儿，由 storage GC（scan_orphans/
    /// purge）异步回收）。单事务删 events + 会话派生旁表（无 FK：审批等待/租约/
    /// 投递/子代理派生行——purge 后不留悬空派生行）+ 会话行（镜像
    /// session-store::delete 的级联一致性）。
    pub async fn purge(&self, tenant_id: Uuid, id: Uuid) -> AppResult<()> {
        self.find_model(tenant_id, id).await?;
        let purge_listener = self.purge_listener_handle();
        if let Some(l) = &purge_listener {
            l.before_session_purge(tenant_id, id).await?;
        }
        let txn = self.db.conn().begin().await.map_err(db_err)?;
        // UUID 以绑定参数下发（SQLite uuid 列为 16 字节 blob，文本字面量比较恒不命中）。
        // 占位符经 db-core::dialect::build_stmt 按方言下发（NEW-2：裸 `?` 经
        // from_sql_and_values 原样进 PG → syntax error，会话删除确定性 5002；
        // 回归锁 tests/dialect_purge_test.rs 双方言）
        let backend = txn.get_database_backend();
        let s = sea_orm::Value::Uuid(Some(id));
        let t = sea_orm::Value::Uuid(Some(tenant_id));
        // 无 FK 派生旁表（FK 豁免②/豁免面）：先清，再删会话行
        txn.execute_raw(db_core::dialect::build_stmt(
            backend,
            "DELETE FROM session_events WHERE session_id = {0} AND tenant_id = {1}",
            &[s.clone(), t.clone()],
        ))
        .await
        .map_err(db_err)?;
        txn.execute_raw(db_core::dialect::build_stmt(
            backend,
            "DELETE FROM session_assignments WHERE session_id = {0}",
            std::slice::from_ref(&s),
        ))
        .await
        .map_err(db_err)?;
        txn.execute_raw(db_core::dialect::build_stmt(
            backend,
            "DELETE FROM approval_pending WHERE session_id = {0} AND tenant_id = {1}",
            &[s.clone(), t.clone()],
        ))
        .await
        .map_err(db_err)?;
        txn.execute_raw(db_core::dialect::build_stmt(
            backend,
            "DELETE FROM pending_injections WHERE session_id = {0}",
            std::slice::from_ref(&s),
        ))
        .await
        .map_err(db_err)?;
        txn.execute_raw(db_core::dialect::build_stmt(
            backend,
            "DELETE FROM subagent_launches WHERE parent_session_id = {0} AND tenant_id = {1}",
            &[s.clone(), t.clone()],
        ))
        .await
        .map_err(db_err)?;
        // fork 自引用 Restrict：他人 fork 指向本会话的指针置空（溯源让位删除可行性）
        txn.execute_raw(db_core::dialect::build_stmt(
            backend,
            "UPDATE sessions SET fork_session_id = NULL WHERE fork_session_id = {0}",
            std::slice::from_ref(&s),
        ))
        .await
        .map_err(db_err)?;
        db_entities::sessions::Entity::delete_by_id(id)
            .filter(db_entities::sessions::Column::TenantId.eq(tenant_id))
            .exec(&txn)
            .await
            .map_err(db_err)?;
        txn.commit().await.map_err(db_err)?;
        if let Some(l) = &purge_listener
            && let Err(e) = l.after_session_purge(tenant_id, id).await
        {
            tracing::warn!(
                session_id = %id,
                error = %e,
                "会话硬删已提交，native 后置派生清理告警（会话行已不存在，fence/终态写已被拦截）"
            );
        }
        Ok(())
    }

    /// fork：前缀共享零复制——新会话只记 (fork_session_id, fork_ordinal)（设计 §1.2 session 条目）。
    /// 派生会话归入源会话的团队、可见性私有（授权关系不随 fork 继承）。
    pub async fn fork(
        &self,
        tenant_id: Uuid,
        src_id: Uuid,
        ordinal: i64,
        owner_user_id: Uuid,
    ) -> AppResult<Uuid> {
        let src = self.find_model(tenant_id, src_id).await?;
        // phase2 权威原语：transcript.fork 读 <=ordinal 前缀事件集，末条 ordinal 即有效上界
        // （phase2 未提供 latest_ordinal——越界校验借前缀读取完成，低频操作可接受全前缀扫描）
        let prefix = self.transcript.fork(src_id, ordinal).await?;
        let latest = prefix.last().map(|e| e.ordinal).unwrap_or(0);
        if ordinal < 0 || ordinal > latest {
            return Err(AppError::Invalid(format!("fork 点越界：0..={latest}")));
        }
        let id = Uuid::now_v7();
        // title 列 VARCHAR(256)：先物化截断源标题再拼前缀（前缀 "Fork: " 6 字符），
        // 防 MySQL/PG 严格模式插入失败
        let title = src
            .title
            .map(|t| format!("Fork: {}", t.chars().take(250).collect::<String>()));
        db_entities::sessions::ActiveModel {
            id: Set(id),
            tenant_id: Set(tenant_id),
            owner_user_id: Set(owner_user_id),
            team_id: Set(src.team_id),
            visibility: Set(db_entities::sessions::VISIBILITY_PRIVATE),
            project_id: Set(src.project_id), // fork 继承源会话项目（必选语义）
            provider_id: Set(src.provider_id), // fork 继承源供应商
            title: Set(title),
            model_id: Set(src.model_id),
            settings: Set(src.settings),
            source: Set(3), // fork 派生按 api 来源计
            fork_session_id: Set(Some(src_id)),
            fork_ordinal: Set(Some(ordinal)),
            last_active_at: Set(now_utc()),
            created_at: Set(now_utc()),
            updated_at: Set(now_utc()),
        }
        .insert(self.db.conn())
        .await
        .map_err(db_err)?;
        Ok(id)
    }

    async fn find_model(
        &self,
        tenant_id: Uuid,
        id: Uuid,
    ) -> AppResult<db_entities::sessions::Model> {
        db_entities::sessions::Entity::find_by_id(id)
            .filter(db_entities::sessions::Column::TenantId.eq(tenant_id))
            .one(self.db.conn())
            .await
            .map_err(db_err)?
            .ok_or(AppError::NotFound)
    }
}

/// JSON 对象浅合并（patch 键覆盖 base；非对象直接以 patch 为准）。
fn merge_json(base: &serde_json::Value, patch: &serde_json::Value) -> serde_json::Value {
    match (base, patch) {
        (serde_json::Value::Object(b), serde_json::Value::Object(p)) => {
            let mut out = b.clone();
            for (k, v) in p {
                out.insert(k.clone(), v.clone());
            }
            serde_json::Value::Object(out)
        }
        _ => patch.clone(),
    }
}

/// 会话 settings 写侧合并（在 `merge_json` 浅合并基础上对受控枚举键归一与校验）：
/// - `approvalPolicy`：唯一规范键 camelCase；patch 只给旧 snake_case `approval_policy` 时迁移
///   写入 camelCase，落库结果恒删除 `approval_policy`；显式 `null` = 恢复默认（删除显式键，
///   绝不穿透到旧键残留）；非 null 值须在枚举白名单内，否则返回 Invalid（HTTP 400 / 1001）不入库。
/// - `thinkingLevel`：唯一规范键 camelCase；旧 snake_case `thinking_level` 迁移写入 camelCase
///   并删除旧键；显式 `null` = 恢复默认（删除显式键，不穿透旧键残留）；非 null 值须在枚举
///   白名单（default/off/low/medium/high）内，否则返回 Invalid（HTTP 400 / 1001）不入库。
fn merge_settings(
    base: Option<&serde_json::Value>,
    patch: &serde_json::Value,
) -> AppResult<serde_json::Value> {
    let base_obj = base
        .and_then(|b| b.as_object())
        .cloned()
        .unwrap_or_default();
    let merged = merge_json(&serde_json::Value::Object(base_obj), patch);
    let Some(p) = patch.as_object() else {
        return Ok(merged);
    };
    let mut out_map = match merged {
        serde_json::Value::Object(map) => map,
        other => return Ok(other),
    };

    // ① approvalPolicy：patch 显式给 camelCase 优先；只给旧 snake_case 则迁移该值。
    // patch 未涉及时若 base 残留旧 snake 键，顺带迁移归一（删除旧键）。
    let explicit = p.get("approvalPolicy").or_else(|| p.get("approval_policy"));
    let desired: Option<serde_json::Value> = match explicit {
        Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => {
            if !wire::dto::is_valid_approval_policy(s) {
                return Err(AppError::Invalid(format!(
                    "非法 approvalPolicy：{s}（允许 auto_approve / ask_when_needed / always_confirm / accept_edits / full_access，或 null 恢复默认）"
                )));
            }
            Some(serde_json::Value::String(s.clone()))
        }
        Some(other) => {
            return Err(AppError::Invalid(format!(
                "非法 approvalPolicy 类型（须字符串或 null）：{other}"
            )));
        }
        None => match base
            .and_then(|b| b.get("approval_policy"))
            .and_then(|v| v.as_str())
            .filter(|s| wire::dto::is_valid_approval_policy(s))
        {
            Some(s) if !out_map.get("approvalPolicy").is_some_and(|v| v.is_string()) => {
                Some(serde_json::Value::String(s.to_string()))
            }
            _ => out_map
                .get("approvalPolicy")
                .cloned()
                .filter(|v| !v.is_null()),
        },
    };
    out_map.remove("approval_policy");
    out_map.remove("approvalPolicy");
    if let Some(v) = desired {
        out_map.insert("approvalPolicy".to_string(), v);
    }

    // ② thinkingLevel：写侧归一迁移（规则与 approvalPolicy 完全一致）+ 枚举白名单校验。
    let explicit_thinking = p.get("thinkingLevel").or_else(|| p.get("thinking_level"));
    let thinking_desired: Option<serde_json::Value> = match explicit_thinking {
        Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => {
            if !wire::dto::is_valid_thinking_level(s) {
                return Err(AppError::Invalid(format!(
                    "非法 thinkingLevel：{s}（允许 default / off / low / medium / high，或 null 恢复默认）"
                )));
            }
            Some(serde_json::Value::String(s.clone()))
        }
        Some(other) => {
            return Err(AppError::Invalid(format!(
                "非法 thinkingLevel 类型（须字符串或 null）：{other}"
            )));
        }
        None => match base
            .and_then(|b| b.get("thinking_level"))
            .and_then(|v| v.as_str())
            .filter(|s| wire::dto::is_valid_thinking_level(s))
        {
            Some(s) if !out_map.get("thinkingLevel").is_some_and(|v| v.is_string()) => {
                Some(serde_json::Value::String(s.to_string()))
            }
            _ => out_map
                .get("thinkingLevel")
                .cloned()
                .filter(|v| !v.is_null()),
        },
    };
    out_map.remove("thinking_level");
    out_map.remove("thinkingLevel");
    if let Some(v) = thinking_desired {
        out_map.insert("thinkingLevel".to_string(), v);
    }

    Ok(serde_json::Value::Object(out_map))
}

#[cfg(test)]
mod policy_settings_tests {
    use super::{merge_settings, to_dto, to_dto_with_model};
    use serde_json::json;

    #[test]
    fn approval_patch_migrates_legacy_key_and_null_clears_override() {
        // 1. 旧 snake_case 写入 → 迁移为 camelCase 落库并删旧键
        let m1 = merge_settings(None, &json!({"approval_policy":"auto_approve"}))
            .unwrap_or_else(|e| panic!("snake 迁移失败: {e}"));
        assert_eq!(m1, json!({"approvalPolicy":"auto_approve"}));

        // 2. 再写 camelCase → 单一规范键，旧键不再存活
        let m2 = merge_settings(Some(&m1), &json!({"approvalPolicy":"always_confirm"}))
            .unwrap_or_else(|e| panic!("camel 覆盖失败: {e}"));
        assert_eq!(m2, json!({"approvalPolicy":"always_confirm"}));

        // 3. camelCase null → 删除显式键恢复默认，不残留也不穿透
        let m3 = merge_settings(Some(&m2), &json!({"approvalPolicy":null}))
            .unwrap_or_else(|e| panic!("null 清除失败: {e}"));
        assert_eq!(m3, json!({}));

        // 4. QA ①-D2 实证二配方：snake 键在 base、再置 camel null
        let base_dirty = json!({"providerId":"p-1","approval_policy":"auto_approve"});
        let cleared = merge_settings(Some(&base_dirty), &json!({"approvalPolicy":null}))
            .unwrap_or_else(|e| panic!("混合脏键 null 清除失败: {e}"));
        assert_eq!(cleared, json!({"providerId":"p-1"}));

        // 5. 同时给双键：camelCase 权威、旧键删除
        let both = merge_settings(
            None,
            &json!({"approval_policy":"auto_approve","approvalPolicy":"ask_when_needed"}),
        )
        .unwrap_or_else(|e| panic!("双键合并失败: {e}"));
        assert_eq!(both, json!({"approvalPolicy":"ask_when_needed"}));

        // 6. 无关 settings 补丁顺带清理 base 残留 snake 键（迁移到规范键）
        let base_legacy = json!({"approval_policy":"auto_approve","taskType":"general"});
        let other = merge_settings(Some(&base_legacy), &json!({"taskType":"simple"}))
            .unwrap_or_else(|e| panic!("无关补丁清理旧键失败: {e}"));
        assert_eq!(
            other,
            json!({"taskType":"simple","approvalPolicy":"auto_approve"})
        );
    }

    #[test]
    fn approval_policy_all_five_tiers_accepted_on_write() {
        // 四档审批扩展：新增 accept_edits / full_access 写侧与既有三值同面通过
        //（白名单唯一源 wire::dto::APPROVAL_POLICY_VALUES——此处逐值落库锁面）
        for good in wire::dto::APPROVAL_POLICY_VALUES {
            let m = merge_settings(None, &json!({ "approvalPolicy": good }))
                .unwrap_or_else(|e| panic!("合法 approvalPolicy {good} 被拒: {e}"));
            assert_eq!(
                m,
                json!({ "approvalPolicy": good }),
                "{good} 应原样落 camelCase 规范键"
            );
        }
    }

    #[test]
    fn approval_and_thinking_invalid_values_rejected_on_write() {
        for bad in [
            json!("bogus_policy"),
            json!("always"),
            json!(42),
            json!(true),
            json!({"x":1}),
        ] {
            let r = merge_settings(None, &json!({"approvalPolicy": bad}));
            assert!(r.is_err(), "非法 approvalPolicy 必须拒绝：{bad}");
            assert!(
                matches!(&r, Err(util::AppError::Invalid(_))),
                "须为 Invalid 错误：{r:?}"
            );
        }
        assert!(merge_settings(None, &json!({"approval_policy":"bogus"})).is_err());
        for bad in [json!("turbo"), json!(1), json!(false)] {
            let r = merge_settings(
                Some(&json!({"thinkingLevel":"high"})),
                &json!({"thinkingLevel": bad}),
            );
            assert!(
                matches!(&r, Err(util::AppError::Invalid(_))),
                "非法 thinkingLevel 须 Invalid：{r:?}"
            );
        }
        // 合法值与 null 恢复默认
        let ok = merge_settings(None, &json!({"thinkingLevel":"off"}))
            .unwrap_or_else(|e| panic!("合法 thinkingLevel 被拒: {e}"));
        let cleared = merge_settings(Some(&ok), &json!({"thinkingLevel":null}))
            .unwrap_or_else(|e| panic!("thinkingLevel null 被拒: {e}"));
        assert_eq!(cleared, json!({}));
    }

    #[test]
    fn thinking_patch_migrates_legacy_key_and_null_clears_override() {
        // 1. 旧 snake_case 写入 → 迁移为 camelCase 落库并删旧键
        let m1 = merge_settings(None, &json!({"thinking_level":"high"}))
            .unwrap_or_else(|e| panic!("snake thinking 迁移失败: {e}"));
        assert_eq!(m1, json!({"thinkingLevel":"high"}));

        // 2. 再写 camelCase → 单一规范键，旧键不再存活
        let m2 = merge_settings(Some(&m1), &json!({"thinkingLevel":"low"}))
            .unwrap_or_else(|e| panic!("camel thinking 覆盖失败: {e}"));
        assert_eq!(m2, json!({"thinkingLevel":"low"}));

        // 3. camelCase null → 删除显式键恢复默认，不残留也不穿透
        let m3 = merge_settings(Some(&m2), &json!({"thinkingLevel":null}))
            .unwrap_or_else(|e| panic!("thinking null 清除失败: {e}"));
        assert_eq!(m3, json!({}));
        assert_eq!(
            wire::dto::resolve_thinking_level(&m3),
            wire::dto::DEFAULT_THINKING_LEVEL
        );

        // 4. 脏 base 残留 snake + camel null → 清双键、解析不穿透 snake
        let base_dirty = json!({"providerId":"p-1","thinking_level":"high"});
        let cleared = merge_settings(Some(&base_dirty), &json!({"thinkingLevel":null}))
            .unwrap_or_else(|e| panic!("混合脏键 thinking null 清除失败: {e}"));
        assert_eq!(cleared, json!({"providerId":"p-1"}));
        assert_eq!(
            wire::dto::resolve_thinking_level(&cleared),
            wire::dto::DEFAULT_THINKING_LEVEL
        );

        // 5. 同时给双键：camelCase 权威、旧键删除
        let both = merge_settings(
            None,
            &json!({"thinking_level":"high","thinkingLevel":"off"}),
        )
        .unwrap_or_else(|e| panic!("thinking 双键合并失败: {e}"));
        assert_eq!(both, json!({"thinkingLevel":"off"}));

        // 6. 无关 settings 补丁顺带迁移 base 残留 snake 键
        let base_legacy = json!({"thinking_level":"medium","taskType":"general"});
        let other = merge_settings(Some(&base_legacy), &json!({"taskType":"simple"}))
            .unwrap_or_else(|e| panic!("无关补丁迁移 thinking 旧键失败: {e}"));
        assert_eq!(other, json!({"taskType":"simple","thinkingLevel":"medium"}));
    }

    #[test]
    fn thinking_five_valid_values_roundtrip_dto_and_default_echo() {
        for level in ["default", "off", "low", "medium", "high"] {
            for patch in [
                json!({"thinkingLevel": level}),
                json!({"thinking_level": level}),
            ] {
                let merged = merge_settings(None, &patch)
                    .unwrap_or_else(|e| panic!("合法 thinkingLevel {level} 被拒: {e}"));
                assert_eq!(merged, json!({"thinkingLevel": level}));
                assert!(merged.get("thinking_level").is_none());
                assert_eq!(wire::dto::resolve_thinking_level(&merged), level);
                let dto = to_dto(model_with_settings(merged));
                assert_eq!(dto.effective_thinking_level, level);
            }
        }
        // camel null 不穿透残留 snake（直接读侧）
        let dirty_null = json!({"thinkingLevel": null, "thinking_level": "high"});
        assert_eq!(
            wire::dto::resolve_thinking_level(&dirty_null),
            wire::dto::DEFAULT_THINKING_LEVEL
        );
    }

    fn model_with_settings(settings: serde_json::Value) -> db_entities::sessions::Model {
        let id = uuid::Uuid::now_v7();
        db_entities::sessions::Model {
            id,
            tenant_id: uuid::Uuid::now_v7(),
            owner_user_id: uuid::Uuid::now_v7(),
            title: Some("t".into()),
            model_id: None,
            settings: Some(settings),
            source: 1,
            fork_session_id: None,
            fork_ordinal: None,
            last_active_at: chrono::Utc::now(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            team_id: uuid::Uuid::now_v7(),
            visibility: 2,
            project_id: uuid::Uuid::now_v7(),
            provider_id: uuid::Uuid::now_v7(),
        }
    }

    /// 绑定模型行夹具（item 110 低项 1 回显降级测试）。
    fn llm_model(
        model_key: &str,
        capabilities: Option<serde_json::Value>,
    ) -> db_entities::llm_models::Model {
        db_entities::llm_models::Model {
            id: uuid::Uuid::now_v7(),
            tenant_id: uuid::Uuid::now_v7(),
            provider_id: uuid::Uuid::now_v7(),
            model_key: model_key.into(),
            display_name: "m".into(),
            capabilities,
            default_chat_model_id: None,
        }
    }

    #[test]
    fn thinking_echo_degrades_to_default_when_model_cannot_take_effort() {
        // QA 主体用例：medium + 目录 Unsupported 姿态（capabilities 显式 true 仍不可
        // 下发 effort）→ 运行时降级 Default，回显真实值 "default"
        let claude45 = llm_model(
            "claude-sonnet-4-5-20250929",
            Some(json!({"thinking": true})),
        );
        let dto = to_dto_with_model(
            model_with_settings(json!({"thinkingLevel": "medium"})),
            Some(&claude45),
        );
        assert_eq!(dto.effective_thinking_level, "default");

        // snake 键同判
        let dto_snake = to_dto_with_model(
            model_with_settings(json!({"thinking_level": "medium"})),
            Some(&claude45),
        );
        assert_eq!(dto_snake.effective_thinking_level, "default");

        // capabilities.thinking 显式 false（非思考型号 gpt-4o）→ 降级
        let gpt4o = llm_model("gpt-4o", Some(json!({"thinking": false})));
        let dto_gpt = to_dto_with_model(
            model_with_settings(json!({"thinkingLevel": "medium"})),
            Some(&gpt4o),
        );
        assert_eq!(dto_gpt.effective_thinking_level, "default");

        // 显式 off 降级后实际同样是 Default 不带参 → 回显 "default"
        let dto_off = to_dto_with_model(
            model_with_settings(json!({"thinkingLevel": "off"})),
            Some(&gpt4o),
        );
        assert_eq!(dto_off.effective_thinking_level, "default");

        // capabilities 缺 thinking 键（建档未标记）→ 保守不可下发 → 降级
        let unmarked = llm_model("glm-4.6", Some(json!({"context_window": 128_000})));
        let dto_unmarked = to_dto_with_model(
            model_with_settings(json!({"thinkingLevel": "high"})),
            Some(&unmarked),
        );
        assert_eq!(dto_unmarked.effective_thinking_level, "default");
    }

    #[test]
    fn thinking_echo_keeps_explicit_level_when_model_takes_effort() {
        // 目录 Unknown 姿态（glm-4.6）+ capabilities.thinking 显式 true → 正常下发，
        // 回显维持显式档位
        let glm = llm_model("glm-4.6", Some(json!({"thinking": true})));
        let dto = to_dto_with_model(
            model_with_settings(json!({"thinkingLevel": "medium"})),
            Some(&glm),
        );
        assert_eq!(dto.effective_thinking_level, "medium");

        // Adaptive 姿态 + 显式 true → 同上
        let claude46 = llm_model("claude-sonnet-4-6", Some(json!({"thinking": true})));
        let dto46 = to_dto_with_model(
            model_with_settings(json!({"thinkingLevel": "high"})),
            Some(&claude46),
        );
        assert_eq!(dto46.effective_thinking_level, "high");
    }

    #[test]
    fn thinking_echo_unchanged_without_explicit_level_or_model() {
        let gpt4o = llm_model("gpt-4o", Some(json!({"thinking": false})));

        // 未设置思考档（缺省 medium 回显口径）不参与降级——产品缺省档显示口径不变
        let dto_unset = to_dto_with_model(model_with_settings(json!({})), Some(&gpt4o));
        assert_eq!(
            dto_unset.effective_thinking_level,
            wire::dto::DEFAULT_THINKING_LEVEL
        );

        // 显式 "default" 本就是模型默认不带参，回显不变
        let dto_explicit_default = to_dto_with_model(
            model_with_settings(json!({"thinkingLevel": "default"})),
            Some(&gpt4o),
        );
        assert_eq!(dto_explicit_default.effective_thinking_level, "default");

        // 存量非法值回默认（非显式档）不降级
        let dto_garbage = to_dto_with_model(
            model_with_settings(json!({"thinkingLevel": "turbo"})),
            Some(&gpt4o),
        );
        assert_eq!(dto_garbage.effective_thinking_level, "medium");

        // 模型行缺失（未绑定/悬挂 model_id）→ 投影期无法定论，维持存储口径
        let dto_no_model = to_dto_with_model(
            model_with_settings(json!({"thinkingLevel": "medium"})),
            None,
        );
        assert_eq!(dto_no_model.effective_thinking_level, "medium");

        // 无模型感知变体（to_dto）行为与存储口径完全一致（既有端点回归锁）
        let dto_plain = to_dto(model_with_settings(json!({"thinkingLevel": "medium"})));
        assert_eq!(dto_plain.effective_thinking_level, "medium");
    }

    #[test]
    fn to_dto_effective_falls_back_on_stale_dirty_values() {
        // 存量双键 + null 穿透组合：effective 回默认，绝不回 snake 值
        let dto = to_dto(model_with_settings(
            json!({"approvalPolicy":null,"approval_policy":"auto_approve","thinkingLevel":"turbo"}),
        ));
        assert_eq!(dto.effective_approval_policy, "ask_when_needed");
        assert_eq!(dto.effective_thinking_level, "medium");

        // 存量非法显式值：effective 回默认
        let dto2 = to_dto(model_with_settings(
            json!({"approvalPolicy":"bogus","thinkingLevel":"ultra"}),
        ));
        assert_eq!(dto2.effective_approval_policy, "ask_when_needed");
        assert_eq!(dto2.effective_thinking_level, "medium");

        // 存量仅旧 snake 合法值：回显与共享解析一致
        let dirty = json!({"approval_policy":"auto_approve"});
        let dto3 = to_dto(model_with_settings(dirty.clone()));
        assert_eq!(dto3.effective_approval_policy, "auto_approve");
        assert_eq!(
            dto3.effective_approval_policy,
            wire::dto::resolve_approval_policy(&dirty)
        );
    }
}
