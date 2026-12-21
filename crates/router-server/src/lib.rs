//! HTTP surface: OpenAI/Anthropic-compatible API plus management routes.
//!
//! Routes land here as their behavior is ported and gated; the foundation
//! serves health and provider discovery so the binary is runnable and
//! testable from the first commit.

use axum::routing::get;
use axum::{Json, Router};
use router_core::Config;
use serde_json::{Value, json};
use tower_http::trace::TraceLayer;

/// Build the application router. State is explicit and cloneable; handlers
/// take it through axum's `State` extractor as units need it.
pub fn app(_config: &Config) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/providers", get(providers))
        .layer(TraceLayer::new_for_http())
}

async fn healthz() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "name": "9router-rs",
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn providers() -> Json<Value> {
    Json(json!({ "providers": router_providers::descriptors() }))
}

/// Serve until the process is stopped.
///
/// # Errors
/// Returns the bind/serve IO error.
pub async fn serve(config: Config) -> Result<(), router_core::Error> {
    let listener = tokio::net::TcpListener::bind(config.bind).await?;
    tracing::info!(bind = %config.bind, "9router-rs listening");
    axum::serve(listener, app(&config)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt as _;

    #[tokio::test]
    async fn healthz_is_ok() {
        let response = app(&Config::default())
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .body(Body::empty())
                    .expect("request builds"),
            )
            .await
            .expect("router responds");
        assert_eq!(response.status(), StatusCode::OK);
    }
}
