//! Windows Firewall, for Home's "Allow Rubylight": `POST /api/firewall/allow` switches off the rules
//! that block this host and puts setup's back, only when somebody asks. Console-only: API tokens
//! cannot reach it.

use super::error;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use butterpollo_stream::{host_warnings, state::Shared};
use serde_json::json;

pub(super) async fn allow(h: &Shared) -> Response {
    let h = h.clone();
    match tokio::task::spawn_blocking(move || {
        host_warnings::allow_through_firewall(&h.directory, &h.warnings)
    })
    .await
    {
        Ok(Ok(())) => Json(json!({"status": true})).into_response(),
        Ok(Err(reason)) => error(StatusCode::CONFLICT, &format!("{reason:#}")),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn api_tokens_cannot_change_the_firewall() {
        assert!(
            !super::super::token_catalog()
                .iter()
                .any(|scope| scope.path.contains("firewall"))
        );
    }
}
