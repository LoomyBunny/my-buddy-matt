use std::path::PathBuf;
use std::sync::Arc;

use askama::Template;
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Serialize;
use sqlx::SqlitePool;

const HTMX_JS: &[u8] = include_bytes!("../static/htmx.min.js");
const APP_JS: &[u8] = include_bytes!("../static/app.js");
const STYLES_CSS: &[u8] = include_bytes!("../static/styles.css");

pub struct AppState {
    pub pool: SqlitePool,
    pub music_dir: PathBuf,
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/api/status", get(status))
        .route("/healthz", get(healthz))
        .route("/static/htmx.min.js", get(htmx_js))
        .route("/static/app.js", get(app_js))
        .route("/static/styles.css", get(styles_css))
        .with_state(state)
}

#[derive(sqlx::FromRow)]
struct HostRow {
    #[allow(dead_code)]
    id: i64,
    display_name: String,
    #[allow(dead_code)]
    role: String,
    #[allow(dead_code)]
    created_at: String,
}

#[derive(Template)]
#[template(path = "index.html")]
struct IndexTemplate<'a> {
    host_name: &'a str,
    music_dir: &'a str,
}

async fn index(State(state): State<Arc<AppState>>) -> Result<Html<String>, Response> {
    let host = load_host(&state.pool).await?;
    let music_dir = state.music_dir.display().to_string();
    let template = IndexTemplate {
        host_name: &host.display_name,
        music_dir: &music_dir,
    };
    let html = template.render().map_err(|error| {
        tracing::error!(%error, "failed to render index template");
        (StatusCode::INTERNAL_SERVER_ERROR, "internal server error").into_response()
    })?;

    Ok(Html(html))
}

#[derive(Serialize)]
struct HostView {
    id: i64,
    display_name: String,
    role: String,
    created_at: String,
}

#[derive(Serialize)]
struct StatusResponse {
    host: HostView,
    user_count: i64,
}

async fn status(State(state): State<Arc<AppState>>) -> Result<Json<StatusResponse>, Response> {
    let host = load_host(&state.pool).await?;
    let user_count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users")
        .fetch_one(&state.pool)
        .await
        .map_err(|error| {
            tracing::error!(%error, "failed to count Users");
            (StatusCode::INTERNAL_SERVER_ERROR, "internal server error").into_response()
        })?;

    Ok(Json(StatusResponse {
        host: HostView {
            id: host.id,
            display_name: host.display_name,
            role: host.role,
            created_at: host.created_at,
        },
        user_count,
    }))
}

async fn load_host(pool: &SqlitePool) -> Result<HostRow, Response> {
    sqlx::query_as::<_, HostRow>(
        "SELECT id, display_name, role, created_at FROM users WHERE role = 'host' LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .map_err(|error| {
        tracing::error!(%error, "failed to load the Host User");
        (StatusCode::INTERNAL_SERVER_ERROR, "internal server error").into_response()
    })
}

async fn healthz() -> &'static str {
    "ok"
}

async fn htmx_js() -> Response {
    javascript(HTMX_JS)
}

async fn app_js() -> Response {
    javascript(APP_JS)
}

fn javascript(body: &'static [u8]) -> Response {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        body,
    )
        .into_response()
}

async fn styles_css() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLES_CSS,
    )
        .into_response()
}
