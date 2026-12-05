//! 路由模块：Task 7 仅 health 与 run 登记表；端点组于 Task 11/12 扩充。
pub mod health;
pub mod run;

pub use run::RunRegistry;
