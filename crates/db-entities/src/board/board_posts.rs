//! board_posts：帖子（seq 全局序主键 = 列表游标；root 首帖自组织讨论线程；
//! 请求指纹级幂等 UNIQUE(board_id, request_id, request_json)——request_id 取
//! function_call_id，模型重试不重复发帖；同 id 异内容 = 新帖，codex 取舍差异）。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "board_posts")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub seq: i64,
    pub board_id: Uuid, // FK→boards CASCADE（迁移建）；UNIQUE(board_id,id) 迁移建
    pub id: Uuid,
    pub channel: String,
    /// 首帖 root = 自身 id（讨论线程自组织核心）
    pub root: Uuid,
    /// 作者 session_id（单段身份，D9 剥离；varchar(64) 迁移建）
    pub author: String,
    /// 作者归属会话（UUID 形态，供展示与路由）
    pub author_session: Uuid,
    /// 正文（应用层 ≤64KiB）
    #[sea_orm(column_type = "Text")]
    pub payload: String,
    /// payload 小写副本（检索用）
    #[sea_orm(column_type = "Text")]
    pub body_search: String,
    /// 幂等键一半（function_call_id，≤512 字符）
    #[sea_orm(column_type = "String(StringLen::N(512))")]
    pub request_id: String,
    /// 幂等键另一半 = 请求指纹 JSON（append 加 "append:" 前缀）
    #[sea_orm(column_type = "Text")]
    pub request_json: String,
    pub created_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
