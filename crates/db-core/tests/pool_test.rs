//! 池并发回归（池饥饿事故复盘，2026-12-07）：SQLite 写池自单连接放大器改为
//! WAL 标准多连接（写 4 / 读 8）后的安全面——并发写由 busy_timeout 串行化，
//! 不死锁、不 SQLITE_BUSY 裸炸；并发读全量通过。
use futures::future::join_all;
use sea_orm::{ConnectionTrait, Statement};

type TestR = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn 并发写_多连接无死锁无裸锁错误() -> TestR {
    let db = db_core::Database::test_sqlite().await?;
    db.conn()
        .execute_raw(Statement::from_string(
            db.backend(),
            "CREATE TABLE pool_probe (id INTEGER PRIMARY KEY, v TEXT)",
        ))
        .await?;

    // 4 路并发写（原写池 max=1 时全串行；多连接下写写竞争走 busy_timeout 重试）
    let mut futs: Vec<std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>> = Vec::new();
    for worker in 0..4u32 {
        let db = db.clone();
        futs.push(Box::pin(async move {
            for i in 0..25u32 {
                let sql = format!(
                    "INSERT INTO pool_probe (id, v) VALUES ({}, 'w{worker}-i{i}')",
                    worker * 100 + i
                );
                if let Err(e) = db
                    .conn()
                    .execute_raw(Statement::from_string(db.backend(), sql))
                    .await
                {
                    panic!("并发插入不应死锁或裸锁错误：{e}");
                }
            }
        }));
    }
    join_all(futs).await;

    let n: i64 = db
        .read_conn()
        .query_one_raw(Statement::from_string(
            db.backend(),
            "SELECT COUNT(*) AS c FROM pool_probe",
        ))
        .await?
        .map(|r| r.try_get::<i64>("", "c").unwrap_or(0))
        .unwrap_or(0);
    assert_eq!(n, 100, "4 worker × 25 行全部落库");
    Ok(())
}

#[tokio::test]
async fn 并发读_读池全量通过() -> TestR {
    let db = db_core::Database::test_sqlite().await?;
    db.conn()
        .execute_raw(Statement::from_string(
            db.backend(),
            "CREATE TABLE pool_probe_r (id INTEGER PRIMARY KEY)",
        ))
        .await?;
    for i in 0..20 {
        db.conn()
            .execute_raw(Statement::from_string(
                db.backend(),
                format!("INSERT INTO pool_probe_r (id) VALUES ({i})"),
            ))
            .await?;
    }

    // 16 路并发读（读池 max=8：两轮全占排队也应在 acquire_timeout 内完成）
    let mut futs: Vec<std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>> = Vec::new();
    for _ in 0..16 {
        let db = db.clone();
        futs.push(Box::pin(async move {
            if let Err(e) = db
                .read_conn()
                .query_one_raw(Statement::from_string(
                    db.backend(),
                    "SELECT COUNT(*) AS c FROM pool_probe_r",
                ))
                .await
            {
                panic!("并发读不应超时：{e}");
            }
        }));
    }
    join_all(futs).await;
    Ok(())
}

#[tokio::test]
async fn 读写并发_双池互不阻塞提交() -> TestR {
    let db = db_core::Database::test_sqlite().await?;
    db.conn()
        .execute_raw(Statement::from_string(
            db.backend(),
            "CREATE TABLE pool_probe_rw (id INTEGER PRIMARY KEY, v TEXT)",
        ))
        .await?;

    // 2 写 + 6 读并发：WAL 下读者不阻塞写者提交，写写竞争走 busy_timeout
    let mut futs: Vec<std::pin::Pin<Box<dyn std::future::Future<Output = ()>>>> = Vec::new();
    for worker in 0..2u32 {
        let db = db.clone();
        futs.push(Box::pin(async move {
            for i in 0..20u32 {
                if let Err(e) = db
                    .conn()
                    .execute_raw(Statement::from_string(
                        db.backend(),
                        format!(
                            "INSERT INTO pool_probe_rw (id, v) VALUES ({}, 'w{worker}')",
                            worker * 100 + i
                        ),
                    ))
                    .await
                {
                    panic!("读写并发下写不受阻：{e}");
                }
            }
        }));
    }
    for _ in 0..6 {
        let db = db.clone();
        futs.push(Box::pin(async move {
            for _ in 0..20 {
                if let Err(e) = db
                    .read_conn()
                    .query_one_raw(Statement::from_string(
                        db.backend(),
                        "SELECT COUNT(*) AS c FROM pool_probe_rw",
                    ))
                    .await
                {
                    panic!("读写并发下读不受阻：{e}");
                }
            }
        }));
    }
    join_all(futs).await;

    let n: i64 = db
        .read_conn()
        .query_one_raw(Statement::from_string(
            db.backend(),
            "SELECT COUNT(*) AS c FROM pool_probe_rw",
        ))
        .await?
        .map(|r| r.try_get::<i64>("", "c").unwrap_or(0))
        .unwrap_or(0);
    assert_eq!(n, 40, "2 writer × 20 行全部落库");
    Ok(())
}
