//! 集群诊断与成员运维（设计 §1.2 bins/admin-cli 职责：集群诊断/成员变更入口）。
//! 红线：change_membership 只经目标节点的 Raft 提交（内部端点转发），CLI 不直写集群表。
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
        match self {
            AdminClusterCmd::Status { server } => {
                let url = format!("{server}/internal/cluster/status");
                let text = http_get(&url).await?;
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
                    http_get_json(&format!("{server}/internal/cluster/status")).await?;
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
                post_membership(server, &nodes).await
            }
            AdminClusterCmd::Leave { server, node_id } => {
                let status: serde_json::Value =
                    http_get_json(&format!("{server}/internal/cluster/status")).await?;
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
                post_membership(server, &nodes).await
            }
        }
    }
}

async fn http_get(url: &str) -> AppResult<String> {
    let client = reqwest::Client::new();
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| AppError::Upstream(format!("请求失败 {url}：{e}")))?;
    resp.text()
        .await
        .map_err(|e| AppError::Upstream(format!("读取响应失败：{e}")))
}

async fn http_get_json(url: &str) -> AppResult<serde_json::Value> {
    let text = http_get(url).await?;
    serde_json::from_str(&text).map_err(|e| AppError::Upstream(format!("响应不是合法 JSON：{e}")))
}

async fn post_membership(server: &str, nodes: &[consensus::NodeRecord]) -> AppResult<()> {
    let url = format!("{server}/internal/cluster/membership");
    let body = serde_json::json!({ "nodes": nodes });
    let client = reqwest::Client::new();
    let resp = client
        .post(&url)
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
