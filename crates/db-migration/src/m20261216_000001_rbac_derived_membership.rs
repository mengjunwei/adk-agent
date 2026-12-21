//! RBAC 精简（QA-DEF-P3-RBAC，owner 定案：成员归属一律落团队——用户∈租户 ⇔
//! ∈该租户至少一个团队；「租户成员」悬浮态废除）：
//! - `tenants` 补 `created_by` 列（租户管理员锚的**事实源**——自举特例显式化：
//!   创建者恒为租户管理员，从派生前的 tenant_members 租户管理员行回填）；
//! - 删除 `tenant_member` 内置角色行（权限码本就为空——空壳角色）；
//! - DROP `tenant_members` 表（成员资格全量派生自团队归属，authz 解析已切
//!   派生模型——表零引用后删除）。
//!
//! # 回滚
//! `down` 有意最小化：重建 `tenant_members` 空表 + 回植 `tenant_member` 角色
//! 行（成员行无法从派生模型反推——登记偏差，回滚链保持可步进）。
use sea_orm::{ConnectionTrait, DbBackend, Statement};
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// 退役表快照导出（格式见 up() ⓪ 注释）。sqlite 经 `PRAGMA database_list` 取
/// 库文件目录；内存库/非 sqlite 后端落进程 CWD。
async fn export_tenant_members_snapshot(manager: &SchemaManager<'_>) -> Result<(), DbErr> {
    let conn = manager.get_connection();
    let backend = manager.get_database_backend();
    let rows = conn
        .query_all_raw(Statement::from_string(
            backend,
            "SELECT tenant_id, user_id, role_id, created_by, created_at FROM tenant_members",
        ))
        .await?;
    // uuid 列形态双兼容：sqlite blob → 连字符 UUID；CHAR(36)/文本 → 原样
    let cell = |row: &sea_orm::QueryResult, i: usize| -> String {
        if let Ok(b) = row.try_get_by_index::<Vec<u8>>(i) {
            if b.len() == 16 {
                let id = uuid::Uuid::from_slice(&b).unwrap_or_else(|_| uuid::Uuid::nil());
                return id.to_string();
            }
            return b.iter().map(|x| format!("{x:02x}")).collect();
        }
        row.try_get_by_index::<String>(i).unwrap_or_default()
    };
    // 0 行=合法态（空库迁移：表存在但从未有成员）——照常导出 `# rows=0` 文件
    let mut out = format!("# rows={}\n", rows.len());
    for r in &rows {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\n",
            cell(r, 0),
            cell(r, 1),
            cell(r, 2),
            cell(r, 3),
            cell(r, 4).trim_end_matches('Z').trim_end_matches('z'),
        ));
    }
    let dir = if backend == DbBackend::Sqlite {
        let file: String = conn
            .query_one_raw(Statement::from_string(backend, "PRAGMA database_list"))
            .await?
            .and_then(|r| r.try_get_by_index::<String>(2).ok())
            .unwrap_or_default();
        // 内存库（:memory: / 空文件路径）：无落盘语义——测试进程 CWD 不留副产物，
        // 直接跳过导出（内存库随进程即弃，无「秒回」对象）。
        if file.is_empty() {
            return Ok(());
        }
        let parent = std::path::PathBuf::from(&file)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.to_path_buf());
        match parent {
            Some(p) => p,
            None => std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from(".")),
        }
    } else {
        std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
    };
    let path = dir.join("tenant_members.pre-m14.snapshot.tsv");
    std::fs::write(&path, out)
        .map_err(|e| DbErr::Custom(format!("tenant_members 快照写盘失败（{path:?}）：{e}")))?;
    Ok(())
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // ⓪ 退役表快照回滚锚（PM 硬要求②）：任何破坏性动作前把 tenant_members
        //    全表行导出落盘——sqlite 写库文件同目录、其他后端写进程 CWD，文件名
        //    `tenant_members.pre-m14.snapshot.tsv`。格式：首行 `# rows=<n>`，
        //    数据行制表符分隔 [tenant_id, user_id, role_id, created_by, created_at]，
        //    uuid 列 blob→连字符 UUID 原文、CHAR(36) 列原样——派生语义有漏时按
        //    行回植不丢数据。写盘失败 = 迁移中止（fail-closed，DROP 永不先于快照）。
        export_tenant_members_snapshot(manager).await?;
        // ① tenants.created_by 列（回填 = 派生前租户管理员行；无管理员的空租户
        //    留 NULL——authz 派生按「无创建者痕迹 + 无团队成员 = 非成员」处理）
        manager
            .alter_table(
                Table::alter()
                    .table(Alias::new("tenants"))
                    .add_column_if_not_exists(ColumnDef::new(Alias::new("created_by")).uuid())
                    .to_owned(),
            )
            .await?;
        let backfill = "UPDATE tenants SET created_by = (SELECT tm.user_id FROM tenant_members tm \
             JOIN roles r ON r.id = tm.role_id WHERE tm.tenant_id = tenants.id \
             AND r.code = 'tenant_admin' LIMIT 1) WHERE created_by IS NULL;";
        manager
            .get_connection()
            .execute_unprepared(backfill)
            .await?;

        // ② tenant_member 内置角色行删除（角色权限码为空，无 role_permissions 面）
        manager
            .get_connection()
            .execute_unprepared("DELETE FROM roles WHERE code = 'tenant_member';")
            .await?;

        // ③ tenant_members 表退役（成员资格派生自团队归属）
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE tenant_members;")
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        // 摘 tenants.created_by（roundtrip 完整性——重放 up 不得撞重复列）
        manager
            .get_connection()
            .execute_unprepared("ALTER TABLE tenants DROP COLUMN created_by;")
            .await?;
        // 重建空表 + 回植角色行（成员行不回填——偏差登记）；回滚链保持可步进。
        // 返工对照（发现 #4 同族 PG 缺陷，矩阵 roundtrip 复核发现）：原 `_` 臂
        // 混用 SQLite 专属类型名 uuid_text / timestamp_with_time_zone 与
        // randomblob(16)——PG 上类型不存在（down 首败点）。PG/SQLite 分臂各归其名。
        let create = match manager.get_database_backend() {
            DbBackend::MySql => "CREATE TABLE tenant_members (tenant_id CHAR(36) NOT NULL, \
                 user_id CHAR(36) NOT NULL, role_id CHAR(36) NOT NULL, \
                 created_by CHAR(36) NOT NULL, created_at TIMESTAMP(6) NOT NULL, \
                 PRIMARY KEY (tenant_id, user_id));"
                .to_string(),
            DbBackend::Postgres => "CREATE TABLE tenant_members (tenant_id uuid NOT NULL, \
                 user_id uuid NOT NULL, role_id uuid NOT NULL, \
                 created_by uuid NOT NULL, created_at timestamptz NOT NULL, \
                 PRIMARY KEY (tenant_id, user_id));"
                .to_string(),
            _ => "CREATE TABLE tenant_members (tenant_id uuid_text NOT NULL, \
                 user_id uuid_text NOT NULL, role_id uuid_text NOT NULL, \
                 created_by uuid_text NOT NULL, created_at timestamp_with_time_zone_text NOT NULL, \
                 PRIMARY KEY (tenant_id, user_id));"
                .to_string(),
        };
        manager.get_connection().execute_unprepared(&create).await?;
        let reseed = match manager.get_database_backend() {
            DbBackend::MySql => "INSERT INTO roles (id, tenant_id, code, name, scope, builtin, created_at) \
                 SELECT UUID(), r.tenant_id, 'tenant_member', '租户成员', 1, TRUE, NOW(6) FROM (SELECT DISTINCT tenant_id FROM roles) r;"
                .to_string(),
            DbBackend::Postgres => "INSERT INTO roles (id, tenant_id, code, name, scope, builtin, created_at) \
                 SELECT gen_random_uuid(), r.tenant_id, 'tenant_member', '租户成员', 1, TRUE, \
                 '2026-12-16T00:00:00Z' FROM (SELECT DISTINCT tenant_id FROM roles) r;"
                .to_string(),
            _ => "INSERT INTO roles (id, tenant_id, code, name, scope, builtin, created_at) \
                 SELECT lower(hex(randomblob(16))), r.tenant_id, 'tenant_member', '租户成员', 1, 1, \
                 '2026-12-16T00:00:00Z' FROM (SELECT DISTINCT tenant_id FROM roles) r;"
                .to_string(),
        };
        manager.get_connection().execute_unprepared(&reseed).await?;
        Ok(())
    }
}
