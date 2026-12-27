//! `adk_session::Session` / `Events` 的内存视图（一次 get 装载，供 Runner 读取）。
use adk_core::Event;
use adk_session::{Events, Session, State};
use chrono::{DateTime, Utc};

use crate::store::state::MemState;

pub struct MemEvents {
    events: Vec<Event>,
}

impl MemEvents {
    pub fn new(events: Vec<Event>) -> Self {
        Self { events }
    }
}

impl Events for MemEvents {
    fn all(&self) -> Vec<Event> {
        self.events.clone()
    }
    fn len(&self) -> usize {
        self.events.len()
    }
    fn at(&self, index: usize) -> Option<&Event> {
        self.events.get(index)
    }
    fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

pub struct DbSession {
    id: String,
    app_name: String,
    user_id: String,
    state: MemState,
    events: MemEvents,
    last_update_time: DateTime<Utc>,
}

impl DbSession {
    pub fn new(
        id: String,
        app_name: String,
        user_id: String,
        state: MemState,
        events: Vec<Event>,
        last_update_time: DateTime<Utc>,
    ) -> Self {
        Self {
            id,
            app_name,
            user_id,
            state,
            events: MemEvents::new(events),
            last_update_time,
        }
    }
}

impl Session for DbSession {
    fn id(&self) -> &str {
        &self.id
    }
    fn app_name(&self) -> &str {
        &self.app_name
    }
    fn user_id(&self) -> &str {
        &self.user_id
    }
    fn state(&self) -> &dyn State {
        &self.state
    }
    fn events(&self) -> &dyn Events {
        &self.events
    }
    fn last_update_time(&self) -> DateTime<Utc> {
        self.last_update_time
    }
}
