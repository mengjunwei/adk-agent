//! P2-C1 工作区检查点指针表（集群批次 2 设计 §2.3②）：一行/project——主仓文件树
//! 检查点在对象存储的指针与围栏锚。写方=workspace glue 上传路径（先 S3 put 后
//! 指针 CAS 只进不退）；读方=接管物化判定面（指针领先本地标记才物化）与 GC
//! 安全集判定（行内 object_key 引用）。无 FK（项目硬删由 glue purge 显式清行）。
use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "workspace_checkpoints")]
pub struct Model {
    /// 项目 id（主键——一行/project，设计 §2.3②）。
    #[sea_orm(primary_key, auto_increment = false)]
    pub project_id: Uuid,
    /// 胜出检查点的 durable run id（manifest 身份链核对：物化时与 tar 内 manifest
    /// 逐字段比对——run_id/epoch/generation 三锚全对齐才解包）。
    #[sea_orm(column_type = "Text")]
    pub run_id: String,
    /// 工作区租约世代（fencing 锚——指针 CAS 只进不退的比较键；zombie 旧世代
    /// 晚到恒拒，check_fence 同构）。
    pub epoch: i64,
    /// 项目内检查点序号（= 前值+1；同 epoch（同节点 slot 复用）并发写的严格
    /// 次序锚）。
    pub generation: i64,
    /// 对象存储 key（`workspace-checkpoints/{pid}/{epoch}-{generation}.tar`）。
    #[sea_orm(column_type = "Text")]
    pub object_key: String,
    /// tar 全量 sha256 hex（物化前完整性校验）。
    #[sea_orm(column_type = "Text")]
    pub manifest_digest: String,
    /// 上传节点身份（观测面；活性判定不在本列——nodes 表心跳口径）。
    #[sea_orm(column_type = "Text")]
    pub host_node_uuid: String,
    /// manifest 一致性锚（§2.3⑤：恢复时与 DB 会话事件行数核对——对不齐=检查点
    /// 陈旧告警，不阻断）。
    pub base_event_count: i64,
    /// 指针写入时刻（UTC 应用层生成）。
    pub written_at: DateTimeUtc,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
// 集群共享表：全局视角（节点域，无租户作用域——亲和/租约同域口径），不实现 TenantScoped。
