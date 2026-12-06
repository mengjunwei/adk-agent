//! board 域（二期 board P4，best-practices §12.5）：跨会话用户消息板。
//!
//! 板模型（cortex 平移）：每用户一块共享板（boards.user_id UNIQUE），该用户全部
//! 会话共享；频道组织 + 订阅制 + opt_out 抵消；帖子按 root 自组织讨论线程；
//! 通知走 pending_injections 表 at-most-once 投递（SKIP LOCKED/事务两步按后端分派）。
//! 纯模型内协议：唯一入口 = 板工具（tools.rs），唯一出口 = run 前 drain 注入。
//!
//! 依赖方向：board 只依赖 db-core/db-entities/util/sea-orm；不依赖 agent/adk-runner。
pub mod envelope;
pub mod error;
pub mod identity;
pub mod store;
pub mod tools;

pub use envelope::{
    ENVELOPE_PREVIEW_MAX_BYTES, clip_preview, render_channel_post_envelope,
    render_thread_reply_envelope,
};
pub use error::{BoardError, BoardResult};
pub use identity::{
    BoardIdentity, is_valid_channel_name, normalize_max_chars, normalize_page_limit,
};
pub use store::{
    BoardStore, DEFAULT_PAGE_LIMIT, MAX_PAYLOAD_BYTES, PostDestination, PostDispatchHook, PostIn,
    PostMeta, SubscriptionState,
};

/// pending kind 单值：board_post（CHECK 留扩展位，D9 树内通信走 SubagentHost.send）
pub const PENDING_KIND_BOARD_POST: i16 = 1;

/// 消费端每 run 注入上限（超出留下一 run，cortex 同款）
pub const DRAIN_LIMIT_PER_RUN: u32 = 8;
