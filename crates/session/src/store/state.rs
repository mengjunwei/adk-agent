//! `adk_session::State` 实现：内部可变（`Session::state(&self) -> &dyn State` 只给共享引用，
//! set 只在构建期用 `&mut self` 调用）。
use adk_session::State;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Default)]
pub struct MemState {
    map: Mutex<HashMap<String, Value>>,
}

impl MemState {
    pub fn from_map(m: HashMap<String, Value>) -> Self {
        Self { map: Mutex::new(m) }
    }
}

fn lock<'a>(
    m: &'a Mutex<HashMap<String, Value>>,
) -> std::sync::MutexGuard<'a, HashMap<String, Value>> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl State for MemState {
    fn get(&self, key: &str) -> Option<Value> {
        lock(&self.map).get(key).cloned()
    }
    fn set(&mut self, key: String, value: Value) {
        lock(&self.map).insert(key, value);
    }
    fn all(&self) -> HashMap<String, Value> {
        lock(&self.map).clone()
    }
}
