//! attempt 级 fencing（workflow 路径补齐原生 LeaseFence）、会话写 epoch 防护与
//! transcript `MAX(ordinal)` 写互斥短锁。

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adk_core::run_store::{run_not_found_error, run_stale_epoch_error};
use adk_core::{
    AdkError, AdkIdentity, BeforeModelResult, CallbackContext, Content, DurableRunStore,
    ErrorCategory, ErrorComponent, Event, InvocationHooks, LlmRequest, LlmResponse, Part, RunState,
};
use adk_session::{
    AppendEventRequest, CreateRequest, DeleteRequest, GetRequest, ListRequest, Session,
    SessionService,
};
use async_trait::async_trait;
use sea_orm::{ColumnTrait, EntityTrait, QueryFilter};
use uuid::Uuid;

use super::stores::{LeaseTrackInner, lock_track};
use crate::identity::identity_of;

/// M-P1-2：会话 transcript/终态写短锁的独立资源命名空间——与 H-1 跨链准入/legacy
/// 执行 guard 的 `session:{id}` 行**彻底分开**，终态落行/purge 写不再与 `POST /run` 准入抢同一行。
const WRITE_LOCK_KEY_PREFIX: &str = "native-tx-write:";

/// 无底层 `LeaseStore` 的自定义 `SessionLease` mock 时的进程内回退锁（绝不触碰 `session:{id}`）。
static LOCAL_WRITE_LOCKS: std::sync::LazyLock<dashmap::DashMap<Uuid, Arc<tokio::sync::Mutex<()>>>> =
    std::sync::LazyLock::new(dashmap::DashMap::new);

/// 写短锁 TTL（秒，6s）与等待上限（10s）：TTL 严格小于等待上限——即便持有进程被 `kill -9`
/// 残留未释放行，等待者也能在单次超时窗口内等到租约过期后拿锁（不会 10s 超时早于 15s 残留 TTL）。
const WRITE_LOCK_TTL_SECS: u64 = 6;

/// RAII 释放守卫：正常路径显式 await `release`；若持有任务在 `f().await` 中被 abort/drop
/// （如崩溃注入 `worker.abort()`），Drop 立即 `tokio::spawn` 补释放，绝不把短锁泄留到 TTL 过期。
struct RawWriteLeaseGuard {
    store: Arc<dyn adk_core::LeaseStore>,
    lease: Option<adk_core::lease::Lease>,
}

impl RawWriteLeaseGuard {
    async fn release_now(&mut self) -> adk_core::Result<()> {
        if let Some(l) = self.lease.take() {
            self.store.release(&l).await
        } else {
            Ok(())
        }
    }
}

impl Drop for RawWriteLeaseGuard {
    fn drop(&mut self) {
        if let Some(l) = self.lease.take()
            && let Ok(h) = tokio::runtime::Handle::try_current()
        {
            let store = self.store.clone();
            h.spawn(async move {
                let _ = store.release(&l).await;
            });
        }
    }
}

/// 在独立的 `native-tx-write:{session_id}` 资源上做短持写互斥（仅包非嵌套的底层 DB 写闭包），
/// 保护 `transcript::append` 的 `MAX(ordinal)+1` 分配在多写入者（native 泵流、
/// `on_finish` 终态行、EXHAUST sweep）之间不并发交错。
///
/// 锁域与顺序约定（M-P1-2）：
/// - 底层 `LeaseStore` 可用时直接单语句 `acquire` + `release`（2 次 SQL 往返，无 `SessionLease`
///   桥的三段 `current` 检查与进程内 gate 串行门闩）；每次调用用全新随机 owner，绝不触发同 owner 重入；
///   RAII 兜底在 future 被 abort/drop 时也立即释放。
/// - 锁等待最多 ~10s（每 25ms 重试），获锁后 6s TTL 防进程崩溃长占（TTL < 等待上限）。
/// - **禁止嵌套顺序反转**：本写短锁闭包内绝不申请跨链准入锁 `session:{id}`；跨链准入锁内也无需
///   获取写短锁（锁顺序恒为「跨链准入锁 → （如需）写短锁」，写短锁内绝不反向申请准入锁），无死锁环。
pub(crate) async fn with_session_write_lock<T, F, Fut>(
    leases: &dyn crate::deps::SessionLease,
    session_id: Uuid,
    f: F,
) -> util::AppResult<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = util::AppResult<T>>,
{
    if let Some(store) = leases.raw_lease_store() {
        let key = format!("{WRITE_LOCK_KEY_PREFIX}{session_id}");
        let owner = Uuid::now_v7().to_string();
        let ttl = Duration::from_secs(WRITE_LOCK_TTL_SECS);
        let started = tokio::time::Instant::now();
        let lease = loop {
            match store.acquire(&key, &owner, ttl).await {
                Ok(Some(l)) => break l,
                Ok(None) => {
                    if started.elapsed() >= Duration::from_secs(10) {
                        return Err(util::AppError::Upstream("会话写互斥锁 10s 未获得".into()));
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(e) => {
                    return Err(util::AppError::Upstream(format!(
                        "会话写互斥锁获取失败：{}",
                        e.message
                    )));
                }
            }
        };
        let mut guard = RawWriteLeaseGuard {
            store: store.clone(),
            lease: Some(lease),
        };
        let res = f().await;
        if let Err(e) = guard.release_now().await {
            tracing::warn!(session_id = %session_id, error = %e.message, "会话写短锁释放失败（等 TTL 过期自愈）");
        }
        return res;
    }
    // 回退：纯测试 mock（无底层 LeaseStore）用进程内 per-session Mutex，不触碰 `session:{id}`。
    let entry = LOCAL_WRITE_LOCKS
        .entry(session_id)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone();
    let guard = tokio::time::timeout(Duration::from_secs(10), entry.lock_owned())
        .await
        .map_err(|_| util::AppError::Upstream("会话写互斥锁 10s 未获得".into()))?;
    let res = f().await;
    drop(guard);
    res
}

fn lock_err_to_adk(e: util::AppError) -> AdkError {
    AdkError::new(
        ErrorComponent::Session,
        ErrorCategory::Unavailable,
        "session.write_lock",
        e.to_string(),
    )
}

#[derive(Clone)]
pub(crate) struct AttemptFence {
    inner: Arc<dyn DurableRunStore>,
    track: Arc<Mutex<LeaseTrackInner>>,
    run_id: String,
    epoch: u64,
    /// High-1：会话行存活校验（`(db, tenant_id, session_id)`）——硬删后 fence 立即拒绝一切会话写。
    session_scope: Option<(db_core::Database, Uuid, Uuid)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PumpFenceState {
    Continue,
    CancelRequested,
    SessionDeleted,
    LeaseLost,
}

impl std::fmt::Debug for AttemptFence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttemptFence")
            .field("run_id", &self.run_id)
            .field("epoch", &self.epoch)
            .finish()
    }
}

fn session_gone_adk_error(session_id: Uuid) -> AdkError {
    AdkError::new(
        ErrorComponent::Session,
        ErrorCategory::NotFound,
        "session.not_found",
        format!("会话 {session_id} 已不存在（可能已被硬删），拒绝继续执行/写入"),
    )
}

impl AttemptFence {
    pub(crate) fn new(
        inner: Arc<dyn DurableRunStore>,
        track: Arc<Mutex<LeaseTrackInner>>,
        run_id: String,
        epoch: u64,
    ) -> Self {
        Self {
            inner,
            track,
            run_id,
            epoch,
            session_scope: None,
        }
    }

    pub(crate) fn with_session_scope(
        mut self,
        db: db_core::Database,
        tenant_id: Uuid,
        session_id: Uuid,
    ) -> Self {
        self.session_scope = Some((db, tenant_id, session_id));
        self
    }

    pub(crate) async fn session_exists(&self) -> adk_core::Result<bool> {
        let Some((db, tenant_id, session_id)) = &self.session_scope else {
            return Ok(true);
        };
        db_entities::sessions::Entity::find_by_id(*session_id)
            .filter(db_entities::sessions::Column::TenantId.eq(*tenant_id))
            .one(db.conn())
            .await
            .map(|r| r.is_some())
            .map_err(|e| {
                AdkError::new(
                    ErrorComponent::Session,
                    ErrorCategory::Unavailable,
                    "native.session_lookup_failed",
                    e.to_string(),
                )
            })
    }

    pub(crate) fn is_locally_valid(&self) -> bool {
        let g = lock_track(&self.track);
        g.epoch == self.epoch && g.is_valid()
    }

    fn session_id_for_log(&self) -> Uuid {
        self.session_scope.as_ref().map(|s| s.2).unwrap_or_default()
    }

    pub(crate) async fn verify(&self) -> adk_core::Result<()> {
        if !self.is_locally_valid() {
            return Err(run_stale_epoch_error(&self.run_id, self.epoch));
        }
        match self.inner.get(&self.run_id).await {
            Ok(Some(r)) if r.state == RunState::Running && r.lease_epoch == self.epoch => {}
            Ok(Some(_)) => return Err(run_stale_epoch_error(&self.run_id, self.epoch)),
            Ok(None) => return Err(run_not_found_error(&self.run_id)),
            Err(e) => return Err(e),
        }
        if !self.session_exists().await? {
            return Err(session_gone_adk_error(self.session_id_for_log()));
        }
        Ok(())
    }

    /// 新模型/工具工作边界栅栏：与 `verify` 同口径（会话行已删则拒绝启动新模型/工具调用）。
    /// 注意：用户/硬删取消（`cancel_requested`）刻意**不**在这里映射成 `RUN_STALE_EPOCH` 错误——
    /// 取消由泵流 `interrupt.cancel()` + `cancelled` directive 收口，避免把普通取消误判为租约丢失重试。
    pub(crate) async fn verify_work_boundary(&self) -> adk_core::Result<()> {
        self.verify().await
    }

    /// 泵流周期（~120ms）状态核对：区分「会话已硬删」「收到取消请求」「租约丢失」与普通继续。
    pub(crate) async fn pump_state(&self) -> PumpFenceState {
        if !self.is_locally_valid() {
            return PumpFenceState::LeaseLost;
        }
        match self.inner.get(&self.run_id).await {
            Ok(Some(r)) if r.state == RunState::Running && r.lease_epoch == self.epoch => {
                if r.cancel_requested {
                    return PumpFenceState::CancelRequested;
                }
            }
            Ok(Some(r)) if r.state == RunState::Cancelled || r.cancel_requested => {
                return PumpFenceState::CancelRequested;
            }
            Ok(Some(_)) | Ok(None) | Err(_) => {
                return PumpFenceState::LeaseLost;
            }
        }
        match self.session_exists().await {
            Ok(true) => PumpFenceState::Continue,
            Ok(false) => PumpFenceState::SessionDeleted,
            Err(_) => PumpFenceState::Continue,
        }
    }
}

#[derive(Debug)]
pub(crate) struct AttemptFenceHook {
    pub fence: AttemptFence,
}

#[async_trait]
impl InvocationHooks for AttemptFenceHook {
    async fn before_model(
        &self,
        _ctx: Arc<dyn CallbackContext>,
        request: LlmRequest,
    ) -> adk_core::Result<BeforeModelResult> {
        self.fence.verify_work_boundary().await?;
        Ok(BeforeModelResult::Continue(request))
    }

    async fn after_model(
        &self,
        _ctx: Arc<dyn CallbackContext>,
        _response: LlmResponse,
    ) -> adk_core::Result<Option<LlmResponse>> {
        self.fence.verify().await?;
        Ok(None)
    }

    async fn before_tool(
        &self,
        _ctx: Arc<dyn CallbackContext>,
    ) -> adk_core::Result<Option<Content>> {
        self.fence.verify_work_boundary().await?;
        Ok(None)
    }

    async fn after_tool(
        &self,
        _ctx: Arc<dyn CallbackContext>,
    ) -> adk_core::Result<Option<Content>> {
        self.fence.verify().await?;
        Ok(None)
    }
}

pub(crate) struct FencedSessionService {
    inner: Arc<dyn SessionService>,
    fence: AttemptFence,
    leases: Option<Arc<dyn crate::deps::SessionLease>>,
}

impl FencedSessionService {
    pub(crate) fn new(
        inner: Arc<dyn SessionService>,
        fence: AttemptFence,
        leases: Option<Arc<dyn crate::deps::SessionLease>>,
    ) -> Self {
        Self {
            inner,
            fence,
            leases,
        }
    }

    fn skip_event(ev: &Event) -> bool {
        if ev.author != "user" || ev.actions.steering.is_some() {
            return false;
        }
        match &ev.llm_response.content {
            None => true,
            Some(c) => c
                .parts
                .iter()
                .all(|p| matches!(p, Part::Text { text } if text.trim().is_empty())),
        }
    }

    async fn do_append(
        &self,
        event: Event,
        identity: Option<&AdkIdentity>,
        sid: &str,
    ) -> adk_core::Result<()> {
        self.fence.verify().await?;
        match identity {
            Some(identity) => {
                self.inner
                    .append_event_for_identity(AppendEventRequest {
                        identity: identity.clone(),
                        event,
                    })
                    .await
            }
            None => self.inner.append_event(sid, event).await,
        }
    }

    async fn do_append_app(
        &self,
        event: Event,
        identity: Option<&AdkIdentity>,
        sid: &str,
    ) -> util::AppResult<()> {
        self.do_append(event, identity, sid)
            .await
            .map_err(|e| util::AppError::Upstream(format!("{} {}", e.code, e.message)))
    }

    async fn append_checked(
        &self,
        event: Event,
        identity: Option<&AdkIdentity>,
        sid: &str,
    ) -> adk_core::Result<()> {
        if Self::skip_event(&event) {
            return Ok(());
        }
        self.fence.verify().await?;
        match &self.leases {
            Some(leases) => with_session_write_lock(
                leases.as_ref(),
                Uuid::parse_str(sid).unwrap_or_else(|_| Uuid::nil()),
                || self.do_append_app(event, identity, sid),
            )
            .await
            .map_err(lock_err_to_adk),
            None => self.do_append(event, identity, sid).await,
        }
    }
}

#[async_trait]
impl SessionService for FencedSessionService {
    async fn create(&self, req: CreateRequest) -> adk_core::Result<Box<dyn Session>> {
        self.inner.create(req).await
    }

    async fn get(&self, req: GetRequest) -> adk_core::Result<Box<dyn Session>> {
        self.inner.get(req).await
    }

    async fn get_for_identity(&self, identity: &AdkIdentity) -> adk_core::Result<Box<dyn Session>> {
        self.inner.get_for_identity(identity).await
    }

    async fn list(&self, req: ListRequest) -> adk_core::Result<Vec<Box<dyn Session>>> {
        self.inner.list(req).await
    }

    async fn delete(&self, req: DeleteRequest) -> adk_core::Result<()> {
        self.inner.delete(req).await
    }

    async fn append_event(&self, session_id: &str, event: Event) -> adk_core::Result<()> {
        self.append_checked(event, None, session_id).await
    }

    async fn append_event_for_identity(&self, req: AppendEventRequest) -> adk_core::Result<()> {
        self.append_checked(
            req.event,
            Some(&req.identity),
            req.identity.session_id.as_ref(),
        )
        .await
    }

    async fn delete_all_sessions(&self, app_name: &str, user_id: &str) -> adk_core::Result<()> {
        self.inner.delete_all_sessions(app_name, user_id).await
    }
}

/// 恢复首条 user turn 是否已持久化判据（P1 替代跨节点时钟 `ev.timestamp >= created_at`）：
/// 只认 `invocation_id == 本次 checkpoint 记录的 invocation_id` 的**非 steer** 非空白
/// `author="user"` 事件。因此：
/// - 不依赖跨节点时钟同步；
/// - 会话里后来落库的其他 steer user 行（不同 invocation_id 或带 `SteeringMarker`）绝不会
///   掩盖「首条用户消息尚未落库」的 D0/D1 崩溃窗。
pub fn user_turn_persisted_for_invocation(events: &[Event], invocation_id: Option<&str>) -> bool {
    let Some(inv_id) = invocation_id.filter(|s| !s.is_empty()) else {
        return false;
    };
    events.iter().any(|ev| {
        ev.author == "user"
            && ev.invocation_id == inv_id
            && ev.actions.steering.is_none()
            && ev.llm_response.content.as_ref().is_some_and(|c| {
                c.parts
                    .iter()
                    .any(|p| matches!(p, Part::Text { text } if !text.trim().is_empty()))
            })
    })
}

/// M-P1-5 恢复 user 幂等判据（扩展版）：
/// 1. 优先按 checkpoint 记录的 `invocation_id` 精确命中（最准，不受任何内容巧合影响）；
/// 2. 否则兜底「入队基线 `base_event_count` 之后最后一条非 steer user 文本与本次 input 文本去空白精确相等」
///    （复审 #1 M-P1-5：只比基线后事件且精确相等，上轮残留同文本/子串零误判）——覆盖「attempt 1 user 行已落库但 `Session` checkpoint 未写即崩溃，
///    checkpoint 仍 `Graph`」窗口，使恢复 attempt 发空 user turn（`FencedSessionService` 不落空行），
///    绝不重发第二条用户消息；全程零跨节点时钟比较、不受 steer user 行干扰。
pub fn user_turn_already_persisted(
    events: &[Event],
    invocation_id: Option<&str>,
    expected_user_text: &str,
    base_event_count: usize,
) -> bool {
    if user_turn_persisted_for_invocation(events, invocation_id) {
        return true;
    }
    let expected = expected_user_text.trim();
    if expected.is_empty() {
        return false;
    }
    // 入队基线过滤：只在本次入队后追加的事件（`skip(base_event_count)`）中找最后一条非 steer
    // user 文本做去空白**精确相等**比对——上一轮或更早的同文本/长文本子串绝不可能被当成本 run 已落库。
    let last_user_text = events.iter().skip(base_event_count).rev().find_map(|ev| {
        if ev.author != "user" || ev.actions.steering.is_some() {
            return None;
        }
        let text = ev
            .llm_response
            .content
            .as_ref()?
            .parts
            .iter()
            .filter_map(Part::text)
            .collect::<Vec<_>>()
            .join("");
        (!text.trim().is_empty()).then_some(text)
    });
    last_user_text
        .as_deref()
        .is_some_and(|t| t.trim() == expected)
}

/// T5b 直验探针：构造指定旧 epoch 尝试写会话，验证 fencing 拒绝。不在正常执行路径调用。
#[allow(clippy::too_many_arguments)] // 显式 fencing 探针参数面
pub async fn verify_stale_session_write_rejected(
    sessions: Arc<dyn SessionService>,
    inner: Arc<dyn DurableRunStore>,
    track: Arc<Mutex<LeaseTrackInner>>,
    tenant_id: Uuid,
    owner_user_id: Uuid,
    session_id: Uuid,
    run_id: &str,
    old_epoch: u64,
    event: Event,
) -> adk_core::Result<()> {
    lock_track(&track).epoch = old_epoch;
    let fenced = FencedSessionService::new(
        sessions,
        AttemptFence::new(inner, track, run_id.to_string(), old_epoch),
        None,
    );
    fenced
        .append_event_for_identity(AppendEventRequest {
            identity: identity_of(tenant_id, owner_user_id, session_id).map_err(|e| {
                AdkError::new(
                    ErrorComponent::Session,
                    ErrorCategory::InvalidInput,
                    "native.invalid_identity",
                    e.to_string(),
                )
            })?,
            event,
        })
        .await
}
