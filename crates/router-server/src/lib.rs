//! HTTP surface: OpenAI/Anthropic-compatible API plus management routes.
//!
//! The Zen and Kilo free lanes are live here: `/v1/models` (catalog fetch with
//! seed fallback) and `/v1/chat/completions` (attempt build +
//! executor rotation over the Bun-fingerprint client). Stream
//! translation and the responses wire land with the translator unit;
//! upstream bodies pass through as-is for now.

use std::collections::BTreeMap;
use std::sync::Mutex;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use router_core::Config;
use router_providers::kilo::{
    KILO_CATALOG_URL, KILO_CHAT_URL, KiloConfig, KiloPacer, kilo_classify_catalog,
};
use router_providers::zen_catalog::{
    MODELS_DEV_URL, ModelDef, ZEN_INFERENCE_URL, ZEN_MODELS_URL, zen_seed_models,
};
use router_providers::zen_executor::clamp_max_tokens;
use router_providers::zen_executor::{
    attempt_plan, classify_catalog_fetch, client_error, execute_zen, parse_request_body,
    retry_headers,
};
use router_providers::zen_identity::{ZenIdentityStore, now_ms, zen_rotation_disabled};
use serde_json::{Value, json};
use tower_http::trace::TraceLayer;

struct AppState {
    store: tokio::sync::Mutex<ZenIdentityStore>,
    catalog: Mutex<Option<Vec<ModelDef>>>,
    kilo_config: KiloConfig,
    kilo_pacer: tokio::sync::Mutex<KiloPacer>,
}

/// Build the application router.
pub fn app(config: &Config) -> Router {
    let kilo_config = KiloConfig::from_env();
    let state = std::sync::Arc::new(AppState {
        store: tokio::sync::Mutex::new(ZenIdentityStore::new(config.data_dir.clone())),
        catalog: Mutex::new(None),
        kilo_pacer: tokio::sync::Mutex::new(KiloPacer::new(kilo_config.pace_ms)),
        kilo_config,
    });
    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/providers", get(providers))
        .route("/v1/models", get(models))
        .route("/v1/chat/completions", post(chat_completions))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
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

async fn fetch_catalog(state: &AppState) -> Vec<ModelDef> {
    if let Ok(cached) = state.catalog.lock()
        && let Some(models) = cached.clone()
    {
        return models;
    }
    let fetched = fetch_catalog_live(state).await;
    let mut models = fetched.unwrap_or_else(zen_seed_models);
    if let Some(kilo) = fetch_kilo_catalog_live(state).await {
        models.extend(kilo);
    }
    if let Ok(mut cached) = state.catalog.lock() {
        *cached = Some(models.clone());
    }
    models
}

async fn fetch_catalog_live(state: &AppState) -> Option<Vec<ModelDef>> {
    // Hard outer bound: per-request timeouts do not cover every stage
    // (DNS/connect on some platforms), and a hung catalog fetch must
    // degrade to the seed catalog, never wedge the handler.
    tokio::time::timeout(
        std::time::Duration::from_secs(25),
        fetch_catalog_live_inner(state),
    )
    .await
    .ok()
    .flatten()
}

async fn fetch_catalog_live_inner(state: &AppState) -> Option<Vec<ModelDef>> {
    tracing::info!("catalog fetch: building client");
    let client = router_providers::fingerprint::bun_client().ok()?;
    let headers = {
        let mut store = state.store.lock().await;
        store.opencode_headers(None, true, now_ms()).ok()?
    };
    tracing::info!("catalog fetch: listing");
    let listing = client
        .get(format!("{ZEN_MODELS_URL}/models"))
        .timeout(std::time::Duration::from_secs(6))
        .headers(to_header_map(&headers))
        .send()
        .await
        .ok()?;
    let listing_status = i64::from(listing.status().as_u16());
    let listing_body = listing.text().await.ok()?;
    tracing::info!(status = listing_status, "catalog fetch: index");
    let index = client
        .get(MODELS_DEV_URL)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .ok()?;
    let index_status = i64::from(index.status().as_u16());
    let index_body = index.text().await.ok()?;
    tracing::info!(status = index_status, "catalog fetch: classify");
    // CPU-bound parse of a multi-MB index: keep it off the async
    // workers so the outer timeout can actually fire.
    tokio::task::spawn_blocking(move || {
        classify_catalog_fetch(listing_status, &listing_body, index_status, &index_body)
    })
    .await
    .ok()
    .flatten()
}

async fn fetch_kilo_catalog_live(state: &AppState) -> Option<Vec<ModelDef>> {
    tokio::time::timeout(
        std::time::Duration::from_secs(20),
        fetch_kilo_catalog_live_inner(state),
    )
    .await
    .ok()
    .flatten()
}

async fn fetch_kilo_catalog_live_inner(state: &AppState) -> Option<Vec<ModelDef>> {
    let client = wreq::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
        .ok()?;
    tracing::info!("kilo catalog fetch: listing");
    let listing = client
        .get(KILO_CATALOG_URL)
        .timeout(std::time::Duration::from_secs(15))
        .headers(to_header_map(&state.kilo_config.headers()))
        .send()
        .await
        .ok()?;
    let status = i64::from(listing.status().as_u16());
    let body = listing.text().await.ok()?;
    let extra = state.kilo_config.extra_ids.clone();
    tokio::task::spawn_blocking(move || kilo_classify_catalog(status, &body, &extra))
        .await
        .ok()
        .flatten()
}

fn to_header_map(headers: &BTreeMap<String, String>) -> wreq::header::HeaderMap {
    let mut map = wreq::header::HeaderMap::new();
    for (key, value) in headers {
        if let (Ok(name), Ok(value)) = (
            wreq::header::HeaderName::from_bytes(key.as_bytes()),
            wreq::header::HeaderValue::from_str(value),
        ) {
            map.insert(name, value);
        }
    }
    map
}

async fn models(State(state): State<std::sync::Arc<AppState>>) -> Json<Value> {
    let models = fetch_catalog(&state).await;
    let data: Vec<Value> = models
        .iter()
        .map(|m| json!({ "id": m.id, "object": "model", "owned_by": m.source }))
        .collect();
    Json(json!({ "object": "list", "data": data }))
}

fn error_response(status: i64, typ: &str, message: &str, retry_after_ms: i64) -> Response {
    let error = client_error(status, typ, message, retry_after_ms);
    let body = json!({
        "error": {
            "message": message,
            "type": error.typ,
            "code": error.code,
        }
    });
    let mut response = Response::new(Body::from(body.to_string()));
    *response.status_mut() = StatusCode::from_u16(u16::try_from(error.status).unwrap_or(500))
        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        "application/json".parse().expect("static header"),
    );
    for (key, value) in retry_headers(&error) {
        if let (Ok(name), Ok(value)) = (
            header::HeaderName::from_bytes(key.as_bytes()),
            header::HeaderValue::from_str(&value),
        ) {
            response.headers_mut().insert(name, value);
        }
    }
    response
}

async fn chat_completions(
    State(state): State<std::sync::Arc<AppState>>,
    caller_headers: HeaderMap,
    body: String,
) -> Response {
    let Some(parsed) = parse_request_body(&body) else {
        return error_response(400, "", "invalid request body", 0);
    };
    let requested = parsed
        .get("model")
        .and_then(|m| m.as_str())
        .unwrap_or("big-pickle")
        .to_string();
    let catalog = fetch_catalog(&state).await;
    let Some(model) = catalog.iter().find(|m| m.id == requested).cloned() else {
        return error_response(400, "", &format!("unknown model: {requested}"), 0);
    };

    if model.source == "kilo" {
        return kilo_chat(state, &model, parsed).await;
    }

    let caller: BTreeMap<String, Vec<String>> = caller_headers
        .iter()
        .filter_map(|(k, v)| {
            v.to_str()
                .ok()
                .map(|v| (k.as_str().to_string(), vec![v.to_string()]))
        })
        .collect();
    let headers = {
        let mut store = state.store.lock().await;
        match store.opencode_headers(Some(&caller), false, now_ms()) {
            Ok(headers) => headers,
            Err(e) => return error_response(500, "", &e, 0),
        }
    };
    let mut headers: BTreeMap<String, String> = headers
        .into_iter()
        .map(|(k, v)| (k.to_lowercase(), v))
        .collect();
    headers.insert("content-type".to_string(), "application/json".to_string());
    headers.insert("accept".to_string(), "*/*".to_string());
    headers.insert("accept-encoding".to_string(), "gzip, deflate".to_string());
    let session = headers
        .get("x-opencode-session")
        .cloned()
        .unwrap_or_default();
    let free_auth = headers.get("authorization").map(String::as_str) == Some("Bearer public");
    let rotation_disabled =
        zen_rotation_disabled(&std::env::var("ROUTER_ZEN_ROTATION").unwrap_or_default());

    let plan = attempt_plan(
        &parsed,
        &model.id,
        &model.wire_api,
        model.max_tokens,
        model.reasoning,
        &session,
    );
    let url = if plan.responses_wire {
        format!("{ZEN_INFERENCE_URL}/responses")
    } else {
        format!("{ZEN_INFERENCE_URL}/chat/completions")
    };
    let client = match router_providers::fingerprint::bun_client() {
        Ok(client) => client,
        Err(e) => return error_response(502, "", &format!("upstream request failed: {e}"), 0),
    };
    let send = |url: String, headers: BTreeMap<String, String>, payload: Vec<u8>| {
        let client = client.clone();
        async move {
            let response = client
                .post(&url)
                .timeout(std::time::Duration::from_secs(120))
                .headers(to_header_map(&headers))
                .body(payload)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = response.status().as_u16();
            let resp_headers: BTreeMap<String, String> = response
                .headers()
                .iter()
                .filter_map(|(k, v)| {
                    v.to_str()
                        .ok()
                        .map(|v| (k.as_str().to_lowercase(), v.to_string()))
                })
                .collect();
            let body = response.bytes().await.map_err(|e| e.to_string())?;
            Ok((status, resp_headers, body.to_vec()))
        }
    };
    let outcome = {
        let mut store = state.store.lock().await;
        execute_zen(
            &mut store,
            &url,
            &plan,
            &model.wire_api,
            headers,
            free_auth,
            rotation_disabled,
            now_ms(),
            send,
        )
        .await
    };
    match outcome {
        Ok(outcome) => {
            tracing::info!(
                model = %model.id,
                status = outcome.status,
                rotations = outcome.rotations,
                "zen attempt finished"
            );
            let mut response = Response::new(Body::from(outcome.body));
            *response.status_mut() =
                StatusCode::from_u16(outcome.status).unwrap_or(StatusCode::BAD_GATEWAY);
            if let Some(content_type) = outcome.headers.get("content-type")
                && let Ok(value) = header::HeaderValue::from_str(content_type)
            {
                response.headers_mut().insert(header::CONTENT_TYPE, value);
            }
            response
        }
        Err(e) => error_response(502, "", &format!("upstream request failed: {e}"), 0),
    }
}

async fn kilo_chat(
    state: std::sync::Arc<AppState>,
    model: &ModelDef,
    parsed: router_translator::value::Value,
) -> Response {
    {
        let mut pacer = state.kilo_pacer.lock().await;
        let wait = pacer.wait_ms(model, now_ms());
        if wait > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(
                u64::try_from(wait).unwrap_or(0),
            ))
            .await;
        }
        pacer.mark_start(model, now_ms());
    }
    let mut body = parsed.with(
        "model",
        router_translator::value::Value::from(model.id.as_str()),
    );
    clamp_max_tokens(&mut body, model.max_tokens, model.reasoning);
    let payload = router_translator::ordered::ordered_marshal(&body);
    let mut headers = state.kilo_config.headers();
    headers.insert("content-type".to_string(), "application/json".to_string());
    headers.insert("accept".to_string(), "*/*".to_string());
    let client = match wreq::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .build()
    {
        Ok(client) => client,
        Err(e) => return error_response(502, "", &format!("upstream request failed: {e}"), 0),
    };
    let sent = client
        .post(KILO_CHAT_URL)
        .timeout(std::time::Duration::from_secs(120))
        .headers(to_header_map(&headers))
        .body(payload)
        .send()
        .await;
    match sent {
        Ok(upstream) => {
            let status = upstream.status().as_u16();
            let content_type = upstream
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            match upstream.bytes().await {
                Ok(bytes) => {
                    tracing::info!(model = %model.id, status, "kilo attempt finished");
                    let mut response = Response::new(Body::from(bytes.to_vec()));
                    *response.status_mut() =
                        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
                    if let Some(content_type) = content_type
                        && let Ok(value) = header::HeaderValue::from_str(&content_type)
                    {
                        response.headers_mut().insert(header::CONTENT_TYPE, value);
                    }
                    response
                }
                Err(e) => error_response(502, "", &format!("upstream request failed: {e}"), 0),
            }
        }
        Err(e) => error_response(502, "", &format!("upstream request failed: {e}"), 0),
    }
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
