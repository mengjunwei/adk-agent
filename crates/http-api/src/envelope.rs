//! 统一信封 {code, message, data}（设计 §4.1 REST 统一信封）。
//! phase3 定稿：信封唯一类型源为 wire::dto::Envelope<T>{code,message,data}（data 非 Option），
//! 本模块不再本地定义 Envelope；错误分支不经信封包装——error_map 直接返回 ErrorEnvelope JSON
//! （ErrorEnvelope 本身即 wire re-export 的统一错误体）。
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;

pub fn ok_json<T: Serialize>(data: T) -> Response {
    let body = axum::Json(wire::dto::Envelope::ok(data));
    (StatusCode::OK, [("cache-control", "no-store")], body).into_response()
}
