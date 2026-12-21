//! openraft 0.10 网络落地：节点间 Raft RPC 经内部 HTTP。
//! 客户端 reqwest + 服务端 axum 路由（装配形态见 server-core cluster_setup：与业务
//! API 合并主端口——单端口部署形态）。内部端点鉴权（HA H3）：节点与运维面共持
//! 主密钥派生令牌（util_crypto::internal_endpoint_token），客户端附
//! `x-adk-internal-token` 头、服务端中间件恒时校验——部署层 ACL（/internal/ 仅
//! 集群网段可达）之上的第二道门，无令牌/错令牌一律 401。
//! wire 类型直接用 openraft 自带 serde（feature "serde"），不引入第二套协议定义。
//! 对端地址约定：NodeRecord.addr（含 scheme 的 origin）→ BasicNode.addr。
//!
//! 【0.10 适配要点】（相对 brief 的 0.9 形态，逐项核对 0.10.2 锁定源码）：
//! - 实现主接口 `RaftNetworkV2`（0.9 的 `RaftNetwork` 已 deprecated）：blanket impl
//!   自动派生 NetVote/NetAppend/NetSnapshot/NetStreamAppend/NetBackoff/NetTransferLeader，
//!   满足 `RaftNetworkFactory::Network` 组合约束，以及 `Raft::new` 的
//!   `NetSnapshot<C, SnapshotData = SM::SnapshotData>` 要求（SnapshotData 与 Task 5
//!   状态机一致：`Cursor<Vec<u8>>`）；
//! - `append_entries` 返回 `AppendResult<C>`（无 serde）——wire 采用官方推荐的
//!   `StreamAppendResult<C>`，两端 `map_err(Into::into)` 互转（丢弃 conflict hint，
//!   Leader 以二分查找定位匹配日志）；
//! - 快照从 0.9 分块 `install_snapshot` 改为整体 `full_snapshot`（传输层自行搬运
//!   SnapshotData，cancel future 响应取消），服务端经 `Raft::install_full_snapshot`
//!   安装；wire 为自定义 `SnapshotWire`（vote + meta + 完整载荷字节）；
//! - 错误类型统一 `RPCError<C>` 单参形态：`NetworkError::<C>::new` / `Unreachable::<C>::new`；
//!   远端 Raft 错误按升级指南映射为 Unreachable（`RPCError<C>` 的 RemoteError 变体为
//!   `RemoteError<C, Infallible>` 不可构造）；
//! - `pre_vote` 真实转发（V2 默认实现无条件 grant，会使 Pre-Vote 失去任期保护意义）；
//!   `transfer_leader` 保留默认 Unreachable（V1 无 leadership transfer 需求，升级指南
//!   明示该默认行为可接受：等待 Leader 租约超时后重新选举）；
//! - `RPCOption` 无 Default（测试用 `RPCOption::new`）；按 trait 文档要求施加
//!   `soft_ttl()` 为请求超时；超时因传输层无本节点 id 上下文而映射为 Network
//!   （非 Timeout 变体，避免伪造发起者字段）。
use std::io::Cursor;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::response::IntoResponse;
use axum::routing::post;
use openraft::BasicNode;
use openraft::OptionalSend;
use openraft::Raft;
use openraft::Snapshot;
use openraft::error::Fatal;
use openraft::error::NetworkError;
use openraft::error::RPCError;
use openraft::error::RaftError;
use openraft::error::ReplicationClosed;
use openraft::error::StreamingError;
use openraft::error::Unreachable;
use openraft::network::RPCOption;
use openraft::network::RaftNetworkFactory;
use openraft::network::RaftNetworkV2;
use openraft::raft::AppendEntriesRequest;
use openraft::raft::AppendResult;
use openraft::raft::SnapshotResponse;
use openraft::raft::StreamAppendError;
use openraft::raft::StreamAppendResult;
use openraft::raft::VoteRequest;
use openraft::raft::VoteResponse;
use openraft::type_config::alias::SnapshotMetaOf;
use openraft::type_config::alias::SnapshotOf;
use openraft::type_config::alias::VoteOf;
use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::store::RaftStateMachineStore;
use crate::types::{NodeId, TypeConfig};

/// 快照传输 wire 结构：0.10 full_snapshot 整体传输（vote + meta + 完整载荷）。
/// 载荷为本 crate 状态机快照的字节内容（`Cursor<Vec<u8>>` 的 inner）。
#[derive(Debug, Serialize, Deserialize)]
struct SnapshotWire {
    vote: VoteOf<TypeConfig>,
    meta: SnapshotMetaOf<TypeConfig>,
    data: Vec<u8>,
}

/// 内部端点鉴权头（HA H3）：客户端附头与服务端校验共用常量。
pub const INTERNAL_TOKEN_HEADER: &str = "x-adk-internal-token";

/// 内部端点令牌校验（HA H3）：期望令牌 None=未配置（放行——单机开发形态）；
/// 配置后要求请求头精确恒等（恒时比较，util_crypto::tokens_equal）。true=放行。
pub fn verify_internal_token(header: Option<&str>, expected: &Option<String>) -> bool {
    match expected {
        None => true,
        Some(expected) => {
            let provided = header.filter(|s| !s.is_empty());
            provided.is_some_and(|p| util_crypto::tokens_equal(p, expected))
        }
    }
}

/// HTTP 传输工厂：为每个对端节点创建独立 `HttpRaftNetwork` 客户端。
#[derive(Clone, Default)]
pub struct HttpRaftNetworkFactory {
    client: reqwest::Client,
    /// 内部端点令牌（HA H3）：Some 时每个 RPC 附 `x-adk-internal-token` 头。
    token: Option<String>,
}

impl HttpRaftNetworkFactory {
    pub fn new() -> Self {
        Self::default()
    }

    /// 附内部端点令牌（装配注入：主密钥派生，与对端服务端同值）。
    pub fn with_token(mut self, token: Option<String>) -> Self {
        self.token = token;
        self
    }
}

impl RaftNetworkFactory<TypeConfig> for HttpRaftNetworkFactory {
    type Network = HttpRaftNetwork;

    async fn new_client(&mut self, target: NodeId, node: &BasicNode) -> Self::Network {
        HttpRaftNetwork {
            client: self.client.clone(),
            target,
            token: self.token.clone(),
            // 尾斜杠归一化，避免拼接出 `//internal/...` 破坏 axum 路由匹配
            base: node.addr.trim_end_matches('/').to_string(),
        }
    }
}

/// 单对端 HTTP 客户端（openraft 0.10 `RaftNetworkV2`）。
pub struct HttpRaftNetwork {
    client: reqwest::Client,
    target: NodeId,
    token: Option<String>,
    base: String,
}

impl HttpRaftNetwork {
    /// 通用 RPC：POST JSON → 反序列化 `Result<Resp, ErrWire>`（服务端直接返回 openraft
    /// Result 的 serde 形态，HTTP 恒 200，错误在 body Err 分支）。
    ///
    /// 错误映射（0.10 语义）：
    /// - 连接类失败 → `RPCError::Unreachable`（openraft 对 Unreachable 走 backoff
    ///   不立即重试）；
    /// - 其余传输失败（含 soft_ttl 超时）→ `RPCError::Network`；
    /// - 远端 Raft 错误（body Err 分支）→ `RPCError::Unreachable`（升级指南要求：
    ///   远端 Fatal 必须报告为 Unreachable；`RPCError<C>` 的 RemoteError 变体类型为
    ///   `RemoteError<C, Infallible>`，本就不可构造）。
    async fn send_rpc<Req, Resp, ErrWire>(
        &self,
        uri: &str,
        req: Req,
        option: &RPCOption,
    ) -> Result<Resp, RPCError<TypeConfig>>
    where
        Req: Serialize,
        Resp: DeserializeOwned,
        ErrWire: DeserializeOwned + std::fmt::Display,
    {
        let url = format!("{}/{}", self.base, uri);
        let mut request = self.client.post(&url);
        // 内部端点鉴权（HA H3）：配置令牌时附 `x-adk-internal-token` 头
        if let Some(token) = &self.token {
            request = request.header(INTERNAL_TOKEN_HEADER, token);
        }
        let resp = request
            // trait 文档要求：传输层负责施加 soft_ttl 为请求超时
            .timeout(option.soft_ttl())
            .json(&req)
            .send()
            .await
            .map_err(|e| {
                if e.is_connect() {
                    RPCError::Unreachable(Unreachable::<TypeConfig>::new(&e))
                } else {
                    RPCError::Network(NetworkError::<TypeConfig>::new(&e))
                }
            })?;
        let inner: Result<Resp, ErrWire> = resp
            .json()
            .await
            .map_err(|e| RPCError::Network(NetworkError::<TypeConfig>::new(&e)))?;
        inner.map_err(|e| {
            RPCError::Unreachable(Unreachable::<TypeConfig>::from_string(format!(
                "对端 {} Raft 错误：{e}",
                self.target
            )))
        })
    }
}

impl RaftNetworkV2<TypeConfig> for HttpRaftNetwork {
    /// 与 Task 5 状态机一致（`Raft::new` 要求 `NetSnapshot<SnapshotData = SM::SnapshotData>`）。
    type SnapshotData = Cursor<Vec<u8>>;

    async fn append_entries(
        &mut self,
        rpc: AppendEntriesRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<AppendResult<TypeConfig>, RPCError<TypeConfig>> {
        // AppendResult 无 serde：wire 用 StreamAppendResult（无 conflict hint），两端互转
        let res: StreamAppendResult<TypeConfig> = self
            .send_rpc::<_, _, RaftError<TypeConfig>>("internal/raft/append", rpc, &option)
            .await?;
        Ok(res.map_err(Into::into))
    }

    async fn vote(
        &mut self,
        rpc: VoteRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        self.send_rpc::<_, _, RaftError<TypeConfig>>("internal/raft/vote", rpc, &option)
            .await
    }

    async fn pre_vote(
        &mut self,
        rpc: VoteRequest<TypeConfig>,
        option: RPCOption,
    ) -> Result<VoteResponse<TypeConfig>, RPCError<TypeConfig>> {
        self.send_rpc::<_, _, RaftError<TypeConfig>>("internal/raft/pre_vote", rpc, &option)
            .await
    }

    async fn full_snapshot(
        &mut self,
        vote: VoteOf<TypeConfig>,
        snapshot: SnapshotOf<TypeConfig, Self::SnapshotData>,
        cancel: impl Future<Output = ReplicationClosed> + OptionalSend + 'static,
        option: RPCOption,
    ) -> Result<SnapshotResponse<TypeConfig>, StreamingError<TypeConfig>> {
        let wire = SnapshotWire {
            vote,
            meta: snapshot.meta.clone(),
            data: snapshot.snapshot.into_inner(),
        };
        // cancel ready 时放弃传输（StreamingError::Closed）；否则整体 POST，
        // 传输层失败（Timeout/Unreachable/Network）经 From 直转
        tokio::select! {
            biased;
            closed = cancel => Err(StreamingError::Closed(closed)),
            res = self.send_rpc::<SnapshotWire, SnapshotResponse<TypeConfig>, Fatal<TypeConfig>>(
                "internal/raft/snapshot",
                wire,
                &option,
            ) => match res {
                Ok(resp) => Ok(resp),
                Err(e) => Err(e.into()),
            },
        }
    }
}

/// 服务端路由：Raft 内部端点（反序列化请求 → 调用本节点 Raft → 返回其 Result 的 serde
/// 形态）。与 openraft 官方示例的服务端形态等价（0.10 签名核对）。装配形态见
/// server-core::cluster_setup（合并业务主端口；ACL 约束见模块文档）。
///
/// 请求体上限（Task 11 硬要求⑨）：axum 默认 2MB——快照 wire（vote + meta + 完整
/// 载荷 JSON）经 JSON 文本编码有 3-4x 放大（u8 数组逐字节十进制编码），集群元数据
/// 快照在大成员表/扩展 meta 下会越过默认值；放宽至 64MB 并仅作用于本路由（layer
/// 限定，不抬全局默认）。V1 meta 状态机仅成员表（KB 级），上限给足余量；无鉴权
/// RPC 的 DoS 面由部署层 ACL 收敛（仅集群网段可达），不依赖 body limit 兜底。
pub fn raft_routes(raft: Raft<TypeConfig, RaftStateMachineStore>, token: Option<String>) -> Router {
    let raft = Arc::new(raft);
    Router::new()
        .route("/internal/raft/vote", post(raft_vote))
        .route("/internal/raft/pre_vote", post(raft_pre_vote))
        .route("/internal/raft/append", post(raft_append))
        .route("/internal/raft/snapshot", post(raft_snapshot))
        .layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024))
        // 内部端点鉴权（HA H3）：令牌配置后要求 `x-adk-internal-token` 恒等
        //（恒时比较）；None=未配置放行（单机开发形态）。401 不带细节（防探测）。
        .layer(axum::middleware::from_fn(
            move |req: axum::extract::Request, next: axum::middleware::Next| {
                let expected = token.clone();
                async move {
                    if verify_internal_token(
                        req.headers()
                            .get(INTERNAL_TOKEN_HEADER)
                            .and_then(|v| v.to_str().ok()),
                        &expected,
                    ) {
                        next.run(req).await
                    } else {
                        axum::http::StatusCode::UNAUTHORIZED.into_response()
                    }
                }
            },
        ))
        .with_state(raft)
}

type RaftShared = Arc<Raft<TypeConfig, RaftStateMachineStore>>;

async fn raft_vote(
    State(raft): State<RaftShared>,
    Json(req): Json<VoteRequest<TypeConfig>>,
) -> Json<Result<VoteResponse<TypeConfig>, RaftError<TypeConfig>>> {
    Json(raft.vote(req).await)
}

async fn raft_pre_vote(
    State(raft): State<RaftShared>,
    Json(req): Json<VoteRequest<TypeConfig>>,
) -> Json<Result<VoteResponse<TypeConfig>, RaftError<TypeConfig>>> {
    Json(raft.pre_vote(req).await)
}

async fn raft_append(
    State(raft): State<RaftShared>,
    Json(req): Json<AppendEntriesRequest<TypeConfig>>,
) -> Json<Result<StreamAppendResult<TypeConfig>, RaftError<TypeConfig>>> {
    // AppendResult 无 serde：转官方 wire 格式 StreamAppendResult（丢弃 conflict hint）
    Json(
        raft.append_entries(req)
            .await
            .map(|r| r.map_err(StreamAppendError::from)),
    )
}

async fn raft_snapshot(
    State(raft): State<RaftShared>,
    Json(wire): Json<SnapshotWire>,
) -> Json<Result<SnapshotResponse<TypeConfig>, Fatal<TypeConfig>>> {
    let SnapshotWire { vote, meta, data } = wire;
    let snapshot = Snapshot {
        meta,
        snapshot: Cursor::new(data),
    };
    Json(raft.install_full_snapshot(vote, snapshot).await)
}

#[cfg(test)]
mod tests {
    use super::verify_internal_token;

    /// 内部端点令牌校验三态（HA H3）：未配置放行 / 配置后正令牌放行 / 缺头或错
    /// 令牌一律拒绝（恒时比较语义在 util_crypto::tokens_equal 单测覆盖）。
    #[test]
    fn verify_internal_token_three_states() {
        let expected = Some("tok-abc".to_string());
        // 未配置（None）：放行（单机开发形态）
        assert!(verify_internal_token(None, &None));
        assert!(verify_internal_token(Some("任意"), &None));
        // 配置后：正令牌放行
        assert!(verify_internal_token(Some("tok-abc"), &expected));
        // 缺头 / 错令牌 / 空头：拒绝
        assert!(!verify_internal_token(None, &expected));
        assert!(!verify_internal_token(Some("tok-wrong"), &expected));
        assert!(!verify_internal_token(Some(""), &expected));
    }
}
