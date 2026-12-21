//! 集群诊断与成员运维（设计 §1.2 bins/admin-cli 职责：集群诊断/成员变更入口）。
//! 红线：change_membership/bootstrap 只经目标节点的 Raft 提交（内部端点转发），
//! CLI 不直写集群表。首启组建入口（B1）：`cluster init` 对目标节点提交成员表
//! bootstrap——单成员起步后其余节点经 Join 加入，三节点一次成型传全部 --member；
//! 已初始化集群复跑幂等（服务端 NotAllowed 容错 + ClusterMeta 非空不覆写）。
#![allow(clippy::print_stdout)] // CLI 用户面输出（计划 1 豁免条款只限 bin target；本模块因测试需从 lib 访问挂 lib，就地豁免）
use clap::{Parser, Subcommand};
use util::{AppError, AppResult};

/// `admin-cli cluster` 子树。
#[derive(Parser, Debug)]
pub struct ClusterCli {
    #[command(subcommand)]
    pub command: AdminClusterCmd,
}

#[derive(Subcommand, Debug)]
pub enum AdminClusterCmd {
    /// 集群首启组建（B1）：对目标节点提交成员表 bootstrap（幂等可重入）。
    /// 目标节点须在成员清单内（initialize 要求发起节点可 campaign）。组建失败
    /// （多数派未就绪）复跑即重试。
    #[command(alias = "bootstrap")]
    Init {
        /// 目标节点基础地址（如 http://10.0.0.1:8080）
        #[arg(long)]
        server: String,
        /// 初始成员清单 node_id=addr（可多次；如 --member 1=http://10.0.0.1:8080）
        #[arg(long = "member")]
        members: Vec<String>,
    },
    /// 查看集群状态（Leader/成员/meta/发现视图）
    Status {
        /// 目标节点基础地址（如 http://10.0.0.1:8080）
        #[arg(long)]
        server: String,
    },
    /// 加入新节点（经 Raft 提交成员变更；新节点需先以同号启动并配置 seeds）
    Join {
        #[arg(long)]
        server: String,
        #[arg(long)]
        node_id: u64,
        /// 新节点广告地址（含 scheme）
        #[arg(long)]
        addr: String,
    },
    /// 移除节点（经 Raft 提交成员变更；被移除节点随后优雅退网）
    Leave {
        #[arg(long)]
        server: String,
        #[arg(long)]
        node_id: u64,
    },
}

impl AdminClusterCmd {
    pub async fn run(&self) -> AppResult<()> {
        // 内部端点鉴权令牌（HA H3）：主密钥派生（与节点侧同源同值，主密钥不上线路）
        let token = internal_token()?;
        match self {
            AdminClusterCmd::Init { server, members } => {
                let nodes = parse_member_specs(members)?;
                println!(
                    "提交集群组建（bootstrap {} 个初始成员）→ {server}/internal/cluster/bootstrap",
                    nodes.len()
                );
                let client = reqwest::Client::new();
                let resp = client
                    .post(format!("{server}/internal/cluster/bootstrap"))
                    .header(consensus::INTERNAL_TOKEN_HEADER, &token)
                    .json(&serde_json::json!({ "nodes": nodes }))
                    .send()
                    .await
                    .map_err(|e| AppError::Upstream(format!("组建提交失败 {server}：{e}")))?;
                let code = resp.status();
                let text = resp.text().await.unwrap_or_default();
                if !code.is_success() {
                    return Err(AppError::Upstream(format!(
                        "集群组建被拒绝（{code}）：{text}\n\
                         多数派未就绪属组建期常态——对端节点起来后复跑本命令即重试"
                    )));
                }
                let result: serde_json::Value = serde_json::from_str(&text)
                    .map_err(|e| AppError::Upstream(format!("组建响应不是合法 JSON：{e}")))?;
                println!(
                    "集群组建完成：leader={:?} initialized={} meta={}",
                    result.get("leader").and_then(|v| v.as_u64()),
                    result
                        .get("initialized")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    result
                        .get("meta")
                        .map(|m| m.to_string())
                        .unwrap_or_else(|| "null".into())
                );
                Ok(())
            }
            AdminClusterCmd::Status { server } => {
                let url = format!("{server}/internal/cluster/status");
                let text = http_get(&url, &token).await?;
                println!("{text}");
                Ok(())
            }
            AdminClusterCmd::Join {
                server,
                node_id,
                addr,
            } => {
                // join = 现状成员 + 新节点（服务器端再读现状合并亦可；此处客户端合并后整体提交）
                let status: serde_json::Value =
                    http_get_json(&format!("{server}/internal/cluster/status"), &token).await?;
                let mut nodes: Vec<consensus::NodeRecord> = Vec::new();
                if let Some(members) = status
                    .get("meta")
                    .and_then(|m| m.get("members"))
                    .and_then(|m| m.as_array())
                {
                    for m in members {
                        let node_id = m
                            .get("node_id")
                            .and_then(|v| v.as_u64())
                            .unwrap_or_default();
                        let node_addr = m
                            .get("addr")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string();
                        if node_id != 0 && !node_addr.is_empty() {
                            nodes.push(consensus::NodeRecord {
                                node_id,
                                addr: node_addr,
                            });
                        }
                    }
                }
                nodes.retain(|n| n.node_id != *node_id);
                nodes.push(consensus::NodeRecord {
                    node_id: *node_id,
                    addr: addr.clone(),
                });
                post_membership(server, &nodes, &token).await
            }
            AdminClusterCmd::Leave { server, node_id } => {
                let status: serde_json::Value =
                    http_get_json(&format!("{server}/internal/cluster/status"), &token).await?;
                let mut nodes: Vec<consensus::NodeRecord> = Vec::new();
                if let Some(members) = status
                    .get("meta")
                    .and_then(|m| m.get("members"))
                    .and_then(|m| m.as_array())
                {
                    for m in members {
                        let nid = m
                            .get("node_id")
                            .and_then(|v| v.as_u64())
                            .unwrap_or_default();
                        let node_addr = m
                            .get("addr")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default()
                            .to_string();
                        if nid != 0 && nid != *node_id && !node_addr.is_empty() {
                            nodes.push(consensus::NodeRecord {
                                node_id: nid,
                                addr: node_addr,
                            });
                        }
                    }
                }
                post_membership(server, &nodes, &token).await
            }
        }
    }
}

/// 内部端点鉴权令牌（HA H3）：主密钥派生（与节点侧同源同值；节点/运维面共持
/// ADK_MASTER_KEY，主密钥本体不上线路）。
fn internal_token() -> AppResult<String> {
    use util_crypto::KeyProvider;
    let key = util_crypto::EnvKeyProvider.master_key()?;
    Ok(util_crypto::internal_endpoint_token(&key))
}

/// `--member node_id=addr` 清单解析（init 子命令；与 serve 侧 ADK_BOOTSTRAP_MEMBERS
/// 同格式同校验口径：非空、数字节点号、addr 非空、无重复）。
fn parse_member_specs(specs: &[String]) -> AppResult<Vec<consensus::NodeRecord>> {
    if specs.is_empty() {
        return Err(AppError::Invalid(
            "init 至少需要一个初始成员：--member <node_id>=<addr>（可多次）".into(),
        ));
    }
    let mut records = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for spec in specs {
        let (id, addr) = spec.split_once('=').ok_or_else(|| {
            AppError::Invalid(format!("--member「{spec}」非法（格式：node_id=addr）"))
        })?;
        let node_id: u64 = id
            .trim()
            .parse()
            .map_err(|_| AppError::Invalid(format!("--member 节点号「{id}」非法（须为数字）")))?;
        let addr = addr.trim();
        if addr.is_empty() {
            return Err(AppError::Invalid(format!(
                "--member 节点 {node_id} 的 addr 为空（格式：node_id=addr）"
            )));
        }
        if !seen.insert(node_id) {
            return Err(AppError::Invalid(format!("--member 重复节点号 {node_id}")));
        }
        records.push(consensus::NodeRecord {
            node_id,
            addr: addr.to_string(),
        });
    }
    Ok(records)
}

async fn http_get(url: &str, token: &str) -> AppResult<String> {
    let client = reqwest::Client::new();
    let resp = client
        .get(url)
        // 内部端点鉴权（HA H3）：令牌附头
        .header(consensus::INTERNAL_TOKEN_HEADER, token)
        .send()
        .await
        .map_err(|e| AppError::Upstream(format!("请求失败 {url}：{e}")))?;
    resp.text()
        .await
        .map_err(|e| AppError::Upstream(format!("读取响应失败：{e}")))
}

async fn http_get_json(url: &str, token: &str) -> AppResult<serde_json::Value> {
    let text = http_get(url, token).await?;
    serde_json::from_str(&text).map_err(|e| AppError::Upstream(format!("响应不是合法 JSON：{e}")))
}

async fn post_membership(
    server: &str,
    nodes: &[consensus::NodeRecord],
    token: &str,
) -> AppResult<()> {
    let url = format!("{server}/internal/cluster/membership");
    let body = serde_json::json!({ "nodes": nodes });
    let client = reqwest::Client::new();
    let resp = client
        .post(&url)
        // 内部端点鉴权（HA H3）：令牌附头
        .header(consensus::INTERNAL_TOKEN_HEADER, token)
        .json(&body)
        .send()
        .await
        .map_err(|e| AppError::Upstream(format!("成员变更提交失败 {url}：{e}")))?;
    if !resp.status().is_success() {
        let code = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Upstream(format!(
            "成员变更被拒绝（{code}）：{text}"
        )));
    }
    println!("集群成员变更已提交（Raft 一致性配置）");
    Ok(())
}

// ---------------------------------------------------------------------------
// 测试：--member 清单解析（init 子命令快败面；纯同步零网络）
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::parse_member_specs;

    #[test]
    fn parse_member_specs_accepts_multi_members() {
        let records = parse_member_specs(&[
            "1=http://127.0.0.1:8080".into(),
            "2=http://127.0.0.2:8080".into(),
        ])
        .unwrap_or_else(|e| panic!("合法清单必须可解析：{e}"));
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].node_id, 1);
        assert_eq!(records[1].addr, "http://127.0.0.2:8080");
    }

    #[test]
    fn parse_member_specs_requires_at_least_one() {
        let err = parse_member_specs(&[])
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("--member"), "空清单必须给出用法指引：{err}");
    }

    #[test]
    fn parse_member_specs_rejects_malformed_and_duplicates() {
        let err = parse_member_specs(&["1http://a".into()])
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("非法"), "缺 = 必须拒绝：{err}");
        let err = parse_member_specs(&["1=http://a".into(), "1=http://b".into()])
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(err.contains("重复节点号 1"), "重复节点号必须拒绝：{err}");
    }
}
