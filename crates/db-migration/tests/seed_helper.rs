//! 辅助：数据态测试造数（位置值渲染——blob X'..' / 字符串 '..' / 数字原样）。

use sea_orm::ConnectionTrait;
use sea_orm::Value;

/// 16 字节 blob 值（真机口径：sea-orm SQLite uuid 为 blob）。
#[must_use]
pub fn bv(hex: &str) -> Value {
    assert_eq!(hex.len() % 2, 0, "hex 长度须为偶数");
    Value::Bytes(Some(
        (0..hex.len() / 2)
            .map(|i| {
                u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
                    .unwrap_or_else(|e| panic!("hex 非法：{e}"))
            })
            .collect::<Vec<u8>>(),
    ))
}

/// 字符串值。
#[must_use]
pub fn sv(s: &str) -> Value {
    Value::String(Some(s.to_string()))
}

/// 小整数值（scope/status/visibility 等）。
#[must_use]
pub fn iv(n: i16) -> Value {
    Value::SmallInt(Some(n))
}

/// 渲染并执行造数 SQL：`?` 占位符从左到右按 values 位置渲染
/// （blob → X'..'，字符串 → '..'，整数 → 原样；NULL 直接写 SQL）。
pub async fn seed(db: &db_core::Database, sql: &str, values: &[Value]) {
    let mut out = sql.to_string();
    for v in values {
        let pos = out.find('?').unwrap_or_else(|| panic!("占位符不足: {sql}"));
        let rendered = match v {
            Value::Bytes(Some(bytes)) => {
                format!(
                    "X'{}'",
                    bytes.iter().map(|x| format!("{x:02x}")).collect::<String>()
                )
            }
            Value::String(Some(s)) => format!("'{s}'"),
            Value::SmallInt(Some(n)) => n.to_string(),
            Value::BigInt(Some(n)) => n.to_string(),
            other => panic!("未支持的值形态: {other:?}"),
        };
        out.replace_range(pos..pos + 1, &rendered);
    }
    if out.contains('?') {
        panic!("占位符多余: {sql}");
    }
    db.conn()
        .execute_unprepared(&out)
        .await
        .unwrap_or_else(|e| panic!("造数失败 {out}: {e}"));
}
