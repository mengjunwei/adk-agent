//! JSON 标量抽取的方言分支收口（返工对照 WSL 集成测试发现 #5 运行期 SQLite 方言
//! json_extract ×7）：`json_extract` 是 SQLite/MySQL 函数，PG 无此函数——cluster(PG)
//! 态下聚合列表（sessions/projects/providers GLOBALVIEW）、会话列表（session——
//! 含 store 模块，原 session-store，item 170 期 1 并入）、模型路由（llm capabilities
//! tags）等核心读路径全部 5002。
//! 运行期 JSON 路径取值按方言产出等价 SQL 片段：PG 走 `->>'`（jsonb 文本抽取——
//! settings/capabilities 列均经 `.json_binary()` 迁移建），SQLite/MySQL 保持
//! `json_extract`（MySQL 的 JSON 比较语义与既有行为一致，零变更）。
//!
//! `column` 入参为受控列名常量、`path` 为字面量路径（两者皆无注入面）。
use sea_orm::DatabaseBackend;
use sea_orm::sea_query::{Expr, SimpleExpr};
use sea_orm::{Statement, Value};

/// 裸 SQL 编号占位符模板 → 方言 [`Statement`]（goal/subagent store 私有
/// `build_stmt` 的 db-core 统一出口——session purge / authn 账号硬删级联 /
/// authz 租户删除级联同族裸 SQL 的方言安全形态）。NEW-2 实锤：`?` 直写经
/// `Statement::from_sql_and_values` **原样下发**（无改写），SQLite/MySQL 原生
/// 认 `?` 而 PG 只认 `$N` → syntax error，DELETE /api/sessions/{id} 三节点
/// 确定性 5002（同族与 json_extract 泄漏同类：方言面直写）。
///
/// 模板中 `{N}`（N 从 0 起）替换为后端方言占位符：
/// - SQLite：`?N`（编号占位符可复用，同编号只登记一次值）；
/// - PG：`$N`（同上）；
/// - MySQL：无编号复用，每次出现展开 `?` 并重复登记值。
pub fn build_stmt(backend: DatabaseBackend, template: &str, params: &[Value]) -> Statement {
    let mut sql = template.to_string();
    let mut values = Vec::with_capacity(params.len());
    for (i, v) in params.iter().enumerate() {
        let marker = format!("{{{i}}}");
        match backend {
            DatabaseBackend::Postgres => {
                sql = sql.replace(&marker, &format!("${}", i + 1));
                values.push(v.clone());
            }
            DatabaseBackend::Sqlite => {
                sql = sql.replace(&marker, &format!("?{}", i + 1));
                values.push(v.clone());
            }
            // MySQL（及未来后端兜底）：无编号复用，每次出现展开 `?` 并重复登记值
            _ => {
                while sql.contains(&marker) {
                    sql = sql.replacen(&marker, "?", 1);
                    values.push(v.clone());
                }
            }
        }
    }
    Statement::from_sql_and_values(backend, sql, values)
}

/// JSON 列按路径取标量文本（结果可为 NULL——COALESCE/LIKE 组装由调用方完成）。
///
/// PG 注意点：`->>` 操作符取**裸键名**（`col->>'key'`），不认 SQLite/MySQL 的
/// `$.key` 路径形态（`$.tags` 会被当成字面键名落 NULL）——路径前缀在此归一。
pub fn json_path_text(backend: DatabaseBackend, column: &str, path: &str) -> String {
    match backend {
        // PG：`->>'` 返回 text（jsonb 无 json_extract 函数——原样使用即 5002）
        DatabaseBackend::Postgres => {
            let key = path
                .strip_prefix('$')
                .unwrap_or(path)
                .strip_prefix('.')
                .unwrap_or(path);
            format!("{column}->>'{key}'")
        }
        _ => format!("json_extract({column}, '{path}')"),
    }
}

/// 子代理标记过滤 SQL 片段（`COALESCE(ctx_origin, '') != 'subagent'` 形态全文）：
/// session（含 store 模块）/ http-api 两 crate 五处聚合与会话列表的共享方言收口
/// （返工对照发现 #5——六处同形过滤逐点手写分支会漂移，统一出口 + 方言单测锁定）。
pub fn ctx_origin_filter_sql(backend: DatabaseBackend) -> String {
    format!(
        "COALESCE({}, '') != 'subagent'",
        json_path_text(backend, "settings", "$.ctx_origin")
    )
}

/// [`ctx_origin_filter_sql`] 的 SeaORM 过滤表达形态。
pub fn ctx_origin_not_subagent(backend: DatabaseBackend) -> SimpleExpr {
    Expr::cust(ctx_origin_filter_sql(backend))
}

/// JSON 文本 LIKE 匹配（tags 数组元素精确匹配形态 `LIKE '%"x"%'`）：模型路由
/// capabilities 过滤的方言收口（返工对照发现 #5——json_extract 在 PG 5002）。
/// `needle` 为受控词表值（http-api 入口校验），无注入面。
pub fn json_text_like(
    backend: DatabaseBackend,
    column: &str,
    path: &str,
    needle: &str,
) -> SimpleExpr {
    Expr::cust(format!(
        "{} LIKE '%\"{needle}\"%'",
        json_path_text(backend, column, path)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 方言分派锁定（返工对照发现 #5）：SQLite/MySQL 保持 json_extract 形态
    /// （行为零变更），PG 走 `->>` 文本抽取。片段形态回归即在此暴露。
    #[test]
    fn json_path_text_branches_per_backend() {
        let sqlite = json_path_text(DatabaseBackend::Sqlite, "settings", "$.ctx_origin");
        assert_eq!(sqlite, "json_extract(settings, '$.ctx_origin')");
        let mysql = json_path_text(DatabaseBackend::MySql, "capabilities", "$.tags");
        assert_eq!(mysql, "json_extract(capabilities, '$.tags')");
        let pg = json_path_text(DatabaseBackend::Postgres, "settings", "$.ctx_origin");
        assert_eq!(
            pg, "settings->>'ctx_origin'",
            "PG 取裸键名（$.key 形态会落 NULL）"
        );
    }

    #[test]
    fn ctx_origin_filter_shape_per_backend() {
        let sqlite = ctx_origin_filter_sql(DatabaseBackend::Sqlite);
        assert_eq!(
            sqlite,
            "COALESCE(json_extract(settings, '$.ctx_origin'), '') != 'subagent'"
        );
        let pg = ctx_origin_filter_sql(DatabaseBackend::Postgres);
        assert_eq!(pg, "COALESCE(settings->>'ctx_origin', '') != 'subagent'");
        // SimpleExpr 形态与片段同源（调用方面）
        assert!(matches!(
            ctx_origin_not_subagent(DatabaseBackend::Postgres),
            sea_orm::sea_query::SimpleExpr::Custom(_)
        ));
    }

    /// 编号占位符方言分派锁定（NEW-2 回归锁）：同编号复用单值下发；PG `$N`、
    /// SQLite `?N`、MySQL 展开重复登记。`?` 直写在 PG 的 syntax error 形态
    /// （`WHERE a = ? AND b = ?` 原样下发）即本函数收口前的实锤形态。
    #[test]
    fn build_stmt_placeholders_per_backend() {
        let id = uuid::Uuid::now_v7();
        let params = [Value::Uuid(Some(id))];
        // 复用标记：PG/SQLite 同编号（值只登记一次），MySQL 展开（值重复登记）
        let reused = "DELETE FROM t WHERE a = {0} OR b = {0}";
        let pg = build_stmt(DatabaseBackend::Postgres, reused, &params);
        assert_eq!(pg.sql, "DELETE FROM t WHERE a = $1 OR b = $1");
        assert_eq!(
            pg.values.as_ref().map(|v| v.0.len()),
            Some(1),
            "PG 同编号复用单值下发"
        );
        let sqlite = build_stmt(DatabaseBackend::Sqlite, reused, &params);
        assert_eq!(sqlite.sql, "DELETE FROM t WHERE a = ?1 OR b = ?1");
        assert_eq!(sqlite.values.as_ref().map(|v| v.0.len()), Some(1));
        let mysql = build_stmt(DatabaseBackend::MySql, reused, &params);
        assert_eq!(mysql.sql, "DELETE FROM t WHERE a = ? OR b = ?");
        assert_eq!(
            mysql.values.as_ref().map(|v| v.0.len()),
            Some(2),
            "MySQL 无编号占位符按出现次数重复登记"
        );
        // 多参数双键（session purge 主形态 session_id + tenant_id）
        let tenant = uuid::Uuid::now_v7();
        let two = build_stmt(
            DatabaseBackend::Postgres,
            "DELETE FROM session_events WHERE session_id = {0} AND tenant_id = {1}",
            &[Value::Uuid(Some(id)), Value::Uuid(Some(tenant))],
        );
        assert_eq!(
            two.sql,
            "DELETE FROM session_events WHERE session_id = $1 AND tenant_id = $2"
        );
        assert_eq!(two.values.as_ref().map(|v| v.0.len()), Some(2));
        let sqlite_two = build_stmt(
            DatabaseBackend::Sqlite,
            "UPDATE sessions SET fork_session_id = NULL WHERE fork_session_id = {0}",
            &[Value::Uuid(Some(id))],
        );
        assert_eq!(
            sqlite_two.sql,
            "UPDATE sessions SET fork_session_id = NULL WHERE fork_session_id = ?1"
        );
    }
}
