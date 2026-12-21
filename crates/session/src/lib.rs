//! 会话域：配置合并 / 删除（硬删——事件级联在应用层）/ fork 前缀零复制。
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

pub struct SessionService {
    db: db_core::Database,
    transcript: transcript::TranscriptStore,
}

fn now_utc() -> sea_orm::prelude::DateTimeUtc {
    chrono::Utc::now()
}

fn db_err(e: sea_orm::DbErr) -> AppError {
    AppError::Database(e.to_string())
}

/// DTO 投影（providers bound-sessions 清单端点复用，QA-DEF-P2-09）。
pub fn to_dto(m: db_entities::sessions::Model) -> wire::dto::SessionDto {
    // B 档解析回显（PM 契约：生效值与显式存储值分离——effective* 只读，不回写
    // settings）：显式值优先，否则全局默认（medium / ask_when_needed）
    let settings: Option<wire::dto::SessionSettings> =
        m.settings.and_then(|v| serde_json::from_value(v).ok());
    let effective_thinking = settings
        .as_ref()
        .and_then(|s| s.thinking_level.clone())
        .unwrap_or_else(|| wire::dto::DEFAULT_THINKING_LEVEL.to_string());
    let effective_approval = settings
        .as_ref()
        .and_then(|s| s.approval_policy.clone())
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

impl SessionService {
    pub fn new(db: db_core::Database, transcript: transcript::TranscriptStore) -> Self {
        Self { db, transcript }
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
        Ok(to_dto(m))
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
        Ok(rows.into_iter().map(to_dto).collect())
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
            // （session-store create 稳态落库），此处 json_extract 过滤。唯一消费方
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
        Ok(rows.into_iter().map(to_dto).collect())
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
        // 合并 base 取自读出的行值（不依赖 into_active_model 产出的 ActiveValue 形态）
        let merged_settings = patch.settings.map(|p| match &m.settings {
            Some(base) => merge_json(base, &p),
            None => p,
        });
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
