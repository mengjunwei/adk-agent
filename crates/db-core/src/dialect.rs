//! JSON 标量抽取的方言分支收口（返工对照 WSL 集成测试发现 #5 运行期 SQLite 方言
//! json_extract ×7）：`json_extract` 是 SQLite/MySQL 函数，PG 无此函数——cluster(PG)
//! 态下聚合列表（sessions/projects/providers GLOBALVIEW）、会话列表（session/
//! session-store）、模型路由（llm capabilities tags）等核心读路径全部 5002。
//! 运行期 JSON 路径取值按方言产出等价 SQL 片段：PG 走 `->>'`（jsonb 文本抽取——
//! settings/capabilities 列均经 `.json_binary()` 迁移建），SQLite/MySQL 保持
//! `json_extract`（MySQL 的 JSON 比较语义与既有行为一致，零变更）。
//!
//! `column` 入参为受控列名常量、`path` 为字面量路径（两者皆无注入面）。
use sea_orm::DatabaseBackend;
use sea_orm::sea_query::{Expr, SimpleExpr};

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
/// session / session-store / http-api 三 crate 五处聚合与会话列表的共享方言收口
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
}
