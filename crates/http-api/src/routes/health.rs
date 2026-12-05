//! 健康探针（无鉴权）：能力清单 CapabilityReport（§4.1 健康行）。
use axum::extract::State;
use axum::response::Response;
use wire::dto::CapabilityReport;

pub async fn health(State(state): State<crate::AppState>) -> Response {
    let report = CapabilityReport {
        status: "ok".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        capabilities: state.capabilities.clone(),
    };
    crate::envelope::ok_json(report)
}
