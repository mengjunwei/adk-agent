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
use uuid::Uuid;

use super::ADMISSION_LOCK_TTL_SECS;
use super::stores::{LeaseTrackInner, lock_track};
use crate::identity::identity_of;

/// 在 `adk_leases` 的 `session:{id}` 锁上做短持写互斥（仅包非嵌套的底层 DB 写闭包），
/// 保护 `transcript::append` 的 `MAX(ordinal)+1` 分配在多写入者（native 泵流、
/// `on_finish` 终态行、EXHAUST sweep）之间不并发交错。锁等待最多 ~10s（每 25ms 重试），
/// 获锁后 15s TTL 防进程崩溃长占。
pub(crate) async fn with_session_write_lock<T, F, Fut>(
    leases: &dyn crate::deps::SessionLease,
    session_id: Uuid,
    f: F,
) -> util::AppResult<T>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = util::AppResult<T>>,
{
    let started = tokio::time::Instant::now();
    let guard = loop {
        match leases
            .acquire(
                session_id,
                Uuid::now_v7(),
                Duration::from_secs(ADMISSION_LOCK_TTL_SECS),
            )
            .await
        {
            Ok(Some(g)) => break g,
            Ok(None) => {
                if started.elapsed() >= Duration::from_secs(10) {
                    return Err(util::AppError::Upstream("会话写互斥锁 10s 未获得".into()));
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(e) => return Err(e),
        }
    };
    let res = f().await;
    if let Err(e) = leases.release(guard).await {
        tracing::warn!(session_id = %session_id, error = %e, "会话写短锁释放失败（等 TTL 过期自愈）");
    }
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
}

impl std::fmt::Debug for AttemptFence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AttemptFence")
            .field("run_id", &self.run_id)
            .field("epoch", &self.epoch)
            .finish()
    }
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
        }
    }

    pub(crate) fn is_locally_valid(&self) -> bool {
        let g = lock_track(&self.track);
        g.epoch == self.epoch && g.is_valid()
    }

    pub(crate) async fn verify(&self) -> adk_core::Result<()> {
        if !self.is_locally_valid() {
            return Err(run_stale_epoch_error(&self.run_id, self.epoch));
        }
        match self.inner.get(&self.run_id).await {
            Ok(Some(r)) if r.state == RunState::Running && r.lease_epoch == self.epoch => Ok(()),
            Ok(Some(_)) => Err(run_stale_epoch_error(&self.run_id, self.epoch)),
            Ok(None) => Err(run_not_found_error(&self.run_id)),
            Err(e) => Err(e),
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
        self.fence.verify().await?;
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
        self.fence.verify().await?;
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
