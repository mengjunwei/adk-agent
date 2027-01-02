//! SSE 事件枚举（定稿 13 种，设计 §4.1；协议 v2 增补 goal_updated，best-practices §12.6）。
//! 序列化形态：`{"type":"text_delta","delta":"..."}`——tag snake_case、字段 camelCase。
use serde::{Deserialize, Serialize};
use util::ErrorEnvelope;

use crate::dto::{ContextBreakdownItem, GoalSnapshot, SubagentSnapshot};

/// run 以挂起（等待审批确认）收尾时的 RunInterrupted.reason 稳定标记（C2 修复）：
/// 框架确认事件（actions.tool_confirmation 携带）使 run 以挂起结束，终态复用
/// RunInterrupted 但 reason 携带本常量——前端据此区分"挂起等待"与真实中断，
/// 挂起态不清审批卡（卡存活性延续到回填后的 resume run）。前后端两端同源对齐。
pub const RUN_HELD_REASON: &str = "等待审批确认";

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, ts_rs::TS)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
#[ts(export, tag = "type")]
pub enum SseEvent {
    RunStarted {
        run_id: String,
    },
    RunFinished {
        run_id: String,
    },
    /// SSE 流内错误复用唯一错误信封（设计 §2.5）。
    RunError {
        run_id: String,
        envelope: ErrorEnvelope,
    },
    /// 本节点优雅关停或接管方补写的中断通知。
    RunInterrupted {
        run_id: String,
        reason: String,
    },
    TextDelta {
        delta: String,
    },
    ThinkingDelta {
        delta: String,
    },
    ToolCallStarted {
        call_id: String,
        tool: String,
    },
    ToolCallFinished {
        call_id: String,
        tool: String,
        is_error: bool,
        summary: String,
        /// 工具响应原值（与落库 meta.response 同源——上游 governor 脱敏已在
        /// response 进事件前完成，无新增暴露面；SSE 内存流不落盘无容量问题）。
        /// 实时态工具卡结构化渲染数据源（write/edit_file diff 红绿视图、shell
        /// exit 码徽标、screenshot 图片——此前只在回放路径可得）。加字段非破坏
        /// 不 bump PROTOCOL_VERSION（旧客户端未知字段忽略）。
        ///
        /// 类型面登记（backlog Q4 确认，评审 context-panel M7）：ts-rs 生成 TS
        /// 端本字段必填，滚动升级窗口（新前端 + 旧后端）的事件缺席该字段时
        /// 运行时 undefined——前端消费处已兜（`??` 系防御），类型层谎报是加字段
        /// 演进的标准代价（Option 化需波及全部构造处，收益仅类型精确），维持
        /// 登记不改。
        response: serde_json::Value,
    },
    /// shell 审批与确认合并（设计 §4.1）。function_call_id 是审批寻址统一键：
    /// 桥登记 pending / 决定轮询 / SSE 事件 / REST approve 回填四处同键（终审 F1
    /// 修复——此前事件不带寻址键，前端只能以 runId 回填导致放行链路断裂）。
    /// suggestions（后端联动批 1）：shell 审批的「总是允许」前缀候选（offered-only
    /// 下发——仅系统建议过的前缀可被记住；非 shell 工具/词法失格/denylist 恒空
    /// 数组）。加字段非破坏不 bump PROTOCOL_VERSION（旧客户端未知字段忽略）。
    ApprovalRequested {
        run_id: String,
        function_call_id: String,
        tool: String,
        preview: String,
        #[serde(default)]
        suggestions: Vec<crate::dto::ApprovalSuggestion>,
    },
    /// 用量：used/window 是 provider usage 的 token 占用口径；breakdown 是
    /// 请求前本地测量的七桶字符分解（容量面板分项彩色占比行数据源）——
    /// 两套口径并存。空 breakdown = 本 run 未测量（测量缺席/失败 fail-open，
    /// 旧会话回放）——前端只显总量条。加字段非破坏不 bump PROTOCOL_VERSION。
    ContextUsage {
        used: u64,
        window: u64,
        breakdown: Vec<ContextBreakdownItem>,
    },
    ContextCompacted {
        used_before: u64,
        used_after: u64,
    },
    /// 产物已生成（后端联动批 4 扩展：发送方装配 + 元信息字段）——write_file/
    /// edit_file 成功后产物抄送对象存储随事件下发（装配层产物桥追加，非翻译层
    /// 产物）。fileId 是 attachments 行 UUID——前端经既有 `/api/files/{id}` 读取
    /// 端点（Bearer fetch → blob）预览/下载；objectKey 保留为存储坐标（排障锚）。
    /// 事件同步落 session_events（kind=artifact）——回放侧产物卡同源。加字段非
    /// 破坏不 bump PROTOCOL_VERSION（旧客户端未知字段忽略）。
    ArtifactCreated {
        object_key: String,
        digest: String,
        /// 安全化文件名（路径末段——sanitize 后形态）
        #[serde(default)]
        filename: String,
        /// magic sniff mime（image/* 供前端内联预览分流）
        #[serde(default)]
        mime: String,
        /// 字节数
        #[serde(default)]
        size: u64,
        /// attachments 行 UUID（`/api/files/{id}` 读取端点寻址键）
        #[serde(default)]
        file_id: String,
        /// 产物来源锚（item 329 UX P-A）：G7 `attachments.origin` 单源在事件/
        /// 行面的透出——判定单源 J1：2=vision 编辑产物（交付物）、3=workspace
        /// 抄送（过程产物）、4=框架桥（过程产物）；1=upload 不走本事件；
        /// 0=存量行/缺省（迁移 DEFAULT——旧服务端事件缺席该字段经 serde
        /// default 兜 0，存量行不回填，前端按全量呈现兜底）。语义常量单源在
        /// `attachments::artifact` ORIGIN_*（wire 不反依 attachments，仅登记
        /// 数值契约）。加字段非破坏不 bump PROTOCOL_VERSION（旧客户端未知
        /// 字段忽略；同枚举 filename/mime/size/file_id 同款先例）。
        #[serde(default)]
        origin: i16,
    },
    SteerAccepted {
        note: String,
    },
    /// goal 无人值守状态推送（协议 v2 唯一新增变体，best-practices §12.6 协议流程：
    /// 加变体 + PROTOCOL_VERSION bump + capabilities 新能力名 "goal"）。
    /// 裁决要点：goal 事件不落 session_events（goals 表是唯一事实源），前端重进
    /// 经 GET 回读；"未知 type 一律忽略"的前端既有消费约定覆盖本变体——旧客户端
    /// 收到后静默跳过，不破坏既有会话流。
    GoalUpdated {
        goal: GoalSnapshot,
    },
    /// board 实时通知协商（协议 v3 新增变体，board P4 B4-b §9.4：加变体 +
    /// PROTOCOL_VERSION bump + capabilities 新能力名 "board"；§12.6 同款流程）。
    /// preview 经 clip_preview 定长截断（复用 envelope clip 1024B 逻辑）——
    /// SSE 不透板消息原文；"未知 type 一律忽略"的前端既有消费约定覆盖本变体。
    BoardMessageArrived {
        from_session: String,
        channel: String,
        preview: String,
    },
    /// 子代理已发起（协议 v4 新增变体，subagent P3 Task 4；GoalUpdated 同裁决
    /// 形态：不落 session_events——launches+adk_runs 事实源，GET 回读兜底；
    /// "未知 type 一律忽略"前端既有消费约定覆盖；capabilities 新能力名
    /// "subagent"。三变体统一全快照字段——前端无推断）。
    SubagentStarted {
        subagent: SubagentSnapshot,
    },
    /// 子代理开始执行（协议 v6 新增变体，running 状态链补齐）：goal worker
    /// claim（run state Queued→Running store 转换点）后由 `SubagentOutcomeSink`
    /// 后置臂发出——排队卡跳"运行中"的转换事件（此前 started(queued) 与
    /// finished 之间无任何事件，正文已在跑而卡片恒"排队中"，真机 01a25615
    /// 实证）。同上裁决：不落 session_events、全快照字段、 ApprovalResolved
    /// 同款协议流程（加变体 + PROTOCOL_VERSION bump；"未知 type 一律忽略"
    /// 前端既有消费约定覆盖）。跨 spawn 发布乱序窗口与 started 共享既有
    /// "最终一致以 GET 回读兜底"裁决（快照 status 幂等 upsert，无单调依赖）。
    SubagentRunning {
        subagent: SubagentSnapshot,
    },
    /// 子代理完成/失败/取消终态（同上裁决；result/error 预览已 1024B clip）。
    SubagentFinished {
        subagent: SubagentSnapshot,
    },
    /// 子代理审批停靠（同上裁决——子轮审批走无人值守档位语义）。
    SubagentWaitingApproval {
        subagent: SubagentSnapshot,
    },
    /// 审批/ask 等待项终态推送：用户回填成功（allow/deny/回答）即发——实时侧
    /// 交互卡立即落定，回放侧经同名 session_events 行（kind=approval_resolved）
    /// 同源落定，刷新不回退"等待审批"误导态。审批等待**无超时**（docs/
    /// approval-timeout-semantics.md）：等待项一直存活到用户决定，outcome 不再
    /// 出现 "timeout"（存量行回放兼容保留该分支）。加变体协议流程：
    /// PROTOCOL_VERSION bump + 未知 type 一律忽略的前端约定覆盖。
    ApprovalResolved {
        function_call_id: String,
        tool: String,
        /// 终态类别："approved"（允许执行）/ "denied"（拒绝——note 即拒绝理由）
        /// / "answered"（ask 文本回答——正文在同名落库行 text）。枚举串前向兼容：
        /// 旧客户端未知值忽略
        outcome: String,
    },
}
