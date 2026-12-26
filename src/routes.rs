use std::collections::HashMap;
use std::fmt::Display;
use std::path::{Component, Path as FilePath, PathBuf};
use std::sync::Arc;

use askama::Template;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use crate::db::HOST_ROLE;
use crate::library::{ScanCoordinator, ScanOptions};

const HTMX_JS: &[u8] = include_bytes!("../static/htmx.min.js");
const APP_JS: &[u8] = include_bytes!("../static/app.js");
const STYLES_CSS: &[u8] = include_bytes!("../static/styles.css");

pub struct AppState {
    pub pool: SqlitePool,
    pub music_dir: PathBuf,
    pub scan_options: ScanOptions,
    pub scan_coordinator: Arc<ScanCoordinator>,
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(library_page))
        .route("/artists", get(library_page))
        .route("/library/fragment", get(library_fragment))
        .route("/scan/status", get(library_fragment))
        .route("/rescan", post(rescan))
        .route("/artists/:id", get(artist_page))
        .route("/albums/:id", get(album_page))
        .route("/tracks/:id", get(track_page))
        .route("/tracks/:id/audio", get(track_audio))
        .route("/api/status", get(status))
        .route("/api/play-events", get(play_events).post(record_play_event))
        .route("/healthz", get(healthz))
        .route("/static/htmx.min.js", get(htmx_js))
        .route("/static/app.js", get(app_js))
        .route("/static/styles.css", get(styles_css))
        .with_state(state)
}

#[derive(sqlx::FromRow, Serialize)]
struct Host {
    id: i64,
    display_name: String,
    role: String,
    created_at: String,
}

#[derive(sqlx::FromRow, Clone)]
struct ScanStatus {
    state: String,
    finished_at: Option<String>,
    discovered: i64,
    added: i64,
    updated: i64,
    unchanged: i64,
    skipped: i64,
    removed: i64,
    failure_message: Option<String>,
}

impl ScanStatus {
    fn is_scanning(&self) -> bool {
        self.state == "scanning"
    }

    fn is_failed(&self) -> bool {
        self.state == "failed"
    }

    fn indexed(&self) -> i64 {
        self.added + self.updated + self.unchanged
    }
}

#[derive(sqlx::FromRow)]
struct ScanError {
    path: String,
    message: String,
}

#[derive(sqlx::FromRow)]
struct ArtistRow {
    id: i64,
    name: String,
    album_count: i64,
    track_count: i64,
}

#[derive(Template)]
#[template(path = "library.html")]
struct LibraryTemplate<'a> {
    host_name: &'a str,
    music_dir: &'a str,
    htmx: bool,
    scan_state: &'a str,
    scanning: bool,
    artists: Vec<ArtistRow>,
    scan: Option<ScanStatus>,
    scan_errors: Vec<ScanError>,
}

#[derive(Template)]
#[template(path = "library_live.html")]
struct LibraryLiveTemplate<'a> {
    music_dir: &'a str,
    scan_state: &'a str,
    scanning: bool,
    artists: Vec<ArtistRow>,
    scan: Option<ScanStatus>,
    scan_errors: Vec<ScanError>,
}

struct LibraryData {
    artists: Vec<ArtistRow>,
    scan: Option<ScanStatus>,
    scan_errors: Vec<ScanError>,
    scanning: bool,
    scan_state: String,
}

#[derive(sqlx::FromRow, Clone)]
struct ArtistBasic {
    id: i64,
    name: String,
}

#[derive(sqlx::FromRow)]
struct AlbumSummary {
    id: i64,
    title: String,
    album_artist_name: String,
    track_count: i64,
}

#[derive(Template)]
#[template(path = "artist_albums.html")]
struct ArtistAlbumsTemplate<'a> {
    host_name: &'a str,
    htmx: bool,
    artist: ArtistBasic,
    albums: Vec<AlbumSummary>,
}

#[derive(sqlx::FromRow)]
struct AlbumHeader {
    title: String,
    album_artist_id: i64,
    album_artist_name: String,
}

#[derive(sqlx::FromRow)]
struct AlbumTrackRow {
    id: i64,
    title: String,
    disc_number: Option<i64>,
    track_number: Option<i64>,
    duration_ms: i64,
}

struct AlbumTrackView {
    id: i64,
    title: String,
    disc_number: Option<i64>,
    track_number: Option<i64>,
    duration_ms: i64,
    duration_display: String,
    artist_names: String,
}

#[derive(Template)]
#[template(path = "album_tracks.html")]
struct AlbumTracksTemplate<'a> {
    host_name: &'a str,
    htmx: bool,
    album: AlbumHeader,
    tracks: Vec<AlbumTrackView>,
}

#[derive(sqlx::FromRow)]
struct TrackDetailRow {
    id: i64,
    title: String,
    path: String,
    album_id: i64,
    album_title: String,
    album_artist_id: i64,
    album_artist_name: String,
    disc_number: Option<i64>,
    track_number: Option<i64>,
    year: Option<i64>,
    genre: Option<String>,
    duration_ms: i64,
}

#[derive(Template)]
#[template(path = "track.html")]
struct TrackTemplate<'a> {
    host_name: &'a str,
    htmx: bool,
    track: TrackDetailRow,
    duration_display: String,
    artists: Vec<ArtistBasic>,
    artist_names: String,
}

async fn library_page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Html<String>, Response> {
    let host = load_host(&state.pool).await?;
    let data = load_library_data(&state.pool).await?;
    let music_dir = state.music_dir.display().to_string();
    let LibraryData {
        artists,
        scan,
        scan_errors,
        scanning,
        scan_state,
    } = data;
    let template = LibraryTemplate {
        host_name: &host.display_name,
        music_dir: &music_dir,
        htmx: is_htmx(&headers),
        scan_state: &scan_state,
        scanning,
        artists,
        scan,
        scan_errors,
    };
    render_template(&template)
}

async fn library_fragment(State(state): State<Arc<AppState>>) -> Result<Html<String>, Response> {
    let data = load_library_data(&state.pool).await?;
    let music_dir = state.music_dir.display().to_string();
    let LibraryData {
        artists,
        scan,
        scan_errors,
        scanning,
        scan_state,
    } = data;
    let template = LibraryLiveTemplate {
        music_dir: &music_dir,
        scan_state: &scan_state,
        scanning,
        artists,
        scan,
        scan_errors,
    };
    render_template(&template)
}

async fn rescan(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    if state.scan_coordinator.try_start() {
        if let Err(error) = crate::library::begin_scan(&state.pool).await {
            state.scan_coordinator.finish();
            return Err(internal_error(error, "failed to start manual Library scan"));
        }

        let pool = state.pool.clone();
        let music_dir = state.music_dir.clone();
        let options = state.scan_options.clone();
        let coordinator = state.scan_coordinator.clone();
        tokio::spawn(async move {
            crate::library::run_scan(pool, music_dir, options).await;
            coordinator.finish();
        });
    }

    if is_htmx(&headers) {
        let data = load_library_data(&state.pool).await?;
        let LibraryData {
            artists,
            scan,
            scan_errors,
            scanning,
            scan_state,
        } = data;
        let music_dir = state.music_dir.display().to_string();
        let template = LibraryLiveTemplate {
            music_dir: &music_dir,
            scan_state: &scan_state,
            scanning,
            artists,
            scan,
            scan_errors,
        };
        let mut response = render_template(&template)?.into_response();
        *response.status_mut() = StatusCode::ACCEPTED;
        Ok(response)
    } else {
        Ok(Redirect::to("/").into_response())
    }
}

async fn load_library_data(pool: &SqlitePool) -> Result<LibraryData, Response> {
    let artists = sqlx::query_as::<_, ArtistRow>(
        "SELECT ar.id, ar.name, \
                COALESCE(track_counts.track_count, 0) AS track_count, \
                COALESCE(album_counts.album_count, 0) AS album_count \
         FROM artists ar \
         LEFT JOIN ( \
           SELECT artist_id, COUNT(*) AS track_count \
           FROM track_artists \
           GROUP BY artist_id \
         ) track_counts ON track_counts.artist_id = ar.id \
         LEFT JOIN ( \
           SELECT artist_id, COUNT(*) AS album_count \
           FROM ( \
             SELECT album_artist_id AS artist_id, id AS album_id FROM albums \
             UNION \
             SELECT ta.artist_id, t.album_id AS album_id \
             FROM tracks t \
             JOIN track_artists ta ON ta.track_id = t.id \
           ) \
           GROUP BY artist_id \
         ) album_counts ON album_counts.artist_id = ar.id \
         ORDER BY lower(ar.name), ar.name, ar.id",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| internal_error(error, "failed to load Artists"))?;

    let scan = sqlx::query_as::<_, ScanStatus>(
        "SELECT state, finished_at, discovered, added, updated, unchanged, skipped, \
                removed, failure_message \
         FROM scan_status WHERE id = 1",
    )
    .fetch_optional(pool)
    .await
    .map_err(|error| internal_error(error, "failed to load scan status"))?;

    let scan_errors =
        sqlx::query_as::<_, ScanError>("SELECT path, message FROM scan_errors ORDER BY path, id")
            .fetch_all(pool)
            .await
            .map_err(|error| internal_error(error, "failed to load scan errors"))?;

    let scanning = scan.as_ref().map(ScanStatus::is_scanning).unwrap_or(false);
    let scan_state = scan
        .as_ref()
        .map(|status| status.state.clone())
        .unwrap_or_else(|| "unknown".to_string());

    Ok(LibraryData {
        artists,
        scan,
        scan_errors,
        scanning,
        scan_state,
    })
}

async fn artist_page(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Html<String>, Response> {
    let host = load_host(&state.pool).await?;
    let artist = sqlx::query_as::<_, ArtistBasic>("SELECT id, name FROM artists WHERE id = ?")
        .bind(id)
        .fetch_optional(&state.pool)
        .await
        .map_err(|error| internal_error(error, "failed to load Artist"))?
        .ok_or_else(not_found)?;

    let albums = sqlx::query_as::<_, AlbumSummary>(
        "SELECT a.id, a.title, ar.name AS album_artist_name, \
           (SELECT COUNT(*) FROM tracks t WHERE t.album_id = a.id) AS track_count \
         FROM albums a \
         JOIN artists ar ON ar.id = a.album_artist_id \
         WHERE a.album_artist_id = ? \
            OR a.id IN ( \
              SELECT t.album_id FROM tracks t \
              JOIN track_artists ta ON ta.track_id = t.id \
              WHERE ta.artist_id = ? \
            ) \
         ORDER BY lower(a.title), a.title, a.id",
    )
    .bind(id)
    .bind(id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| internal_error(error, "failed to load Artist Albums"))?;

    let template = ArtistAlbumsTemplate {
        host_name: &host.display_name,
        htmx: is_htmx(&headers),
        artist,
        albums,
    };
    render_template(&template)
}

async fn album_page(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Html<String>, Response> {
    let host = load_host(&state.pool).await?;
    let album = sqlx::query_as::<_, AlbumHeader>(
        "SELECT a.title, ar.id AS album_artist_id, ar.name AS album_artist_name \
         FROM albums a JOIN artists ar ON ar.id = a.album_artist_id WHERE a.id = ?",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| internal_error(error, "failed to load Album"))?
    .ok_or_else(not_found)?;

    let track_rows = sqlx::query_as::<_, AlbumTrackRow>(
        "SELECT id, title, disc_number, track_number, duration_ms \
         FROM tracks WHERE album_id = ? \
         ORDER BY COALESCE(disc_number, 1), track_number IS NULL, track_number, \
                  lower(title), path, id",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| internal_error(error, "failed to load Album Tracks"))?;

    let artist_rows = sqlx::query_as::<_, (i64, String)>(
        "SELECT ta.track_id, ar.name \
         FROM track_artists ta \
         JOIN tracks t ON t.id = ta.track_id \
         JOIN artists ar ON ar.id = ta.artist_id \
         WHERE t.album_id = ? \
         ORDER BY ta.track_id, ta.position, ar.name",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| internal_error(error, "failed to load Album Track artists"))?;

    let mut artists_by_track: HashMap<i64, Vec<String>> = HashMap::new();
    for (track_id, name) in artist_rows {
        artists_by_track.entry(track_id).or_default().push(name);
    }

    let tracks = track_rows
        .into_iter()
        .map(|row| AlbumTrackView {
            id: row.id,
            title: row.title,
            disc_number: row.disc_number,
            track_number: row.track_number,
            duration_ms: row.duration_ms,
            duration_display: format_duration(row.duration_ms),
            artist_names: artists_by_track
                .get(&row.id)
                .map(|names| names.join(", "))
                .unwrap_or_default(),
        })
        .collect();

    let template = AlbumTracksTemplate {
        host_name: &host.display_name,
        htmx: is_htmx(&headers),
        album,
        tracks,
    };
    render_template(&template)
}

async fn track_page(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Html<String>, Response> {
    let host = load_host(&state.pool).await?;
    let track = sqlx::query_as::<_, TrackDetailRow>(
        "SELECT t.id, t.title, t.path, t.album_id, a.title AS album_title, \
                ar.id AS album_artist_id, ar.name AS album_artist_name, \
                t.disc_number, t.track_number, t.year, t.genre, t.duration_ms \
         FROM tracks t \
         JOIN albums a ON a.id = t.album_id \
         JOIN artists ar ON ar.id = a.album_artist_id \
         WHERE t.id = ?",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| internal_error(error, "failed to load Track"))?
    .ok_or_else(not_found)?;

    let artists = sqlx::query_as::<_, ArtistBasic>(
        "SELECT ar.id, ar.name FROM track_artists ta \
         JOIN artists ar ON ar.id = ta.artist_id \
         WHERE ta.track_id = ? ORDER BY ta.position, ar.name",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| internal_error(error, "failed to load Track artist credits"))?;

    let duration_display = format_duration(track.duration_ms);
    let artist_names = artists
        .iter()
        .map(|artist| artist.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let template = TrackTemplate {
        host_name: &host.display_name,
        htmx: is_htmx(&headers),
        track,
        duration_display,
        artists,
        artist_names,
    };
    render_template(&template)
}

async fn track_audio(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let relative_path = sqlx::query_scalar::<_, String>("SELECT path FROM tracks WHERE id = ?")
        .bind(id)
        .fetch_optional(&state.pool)
        .await
        .map_err(|error| internal_error(error, "failed to load Track path"))?
        .ok_or_else(not_found)?;

    let relative = FilePath::new(&relative_path);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(not_found());
    }

    let music_dir = tokio::fs::canonicalize(&state.music_dir)
        .await
        .map_err(|error| internal_error(error, "failed to resolve Music folder"))?;
    let audio_path = match tokio::fs::canonicalize(music_dir.join(relative)).await {
        Ok(path) => path,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(not_found());
        }
        Err(error) => {
            return Err(internal_error(error, "failed to resolve Track Media File"));
        }
    };
    if !audio_path.starts_with(&music_dir) {
        return Err(not_found());
    }

    let metadata = match tokio::fs::metadata(&audio_path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(not_found()),
        Err(error) => return Err(internal_error(error, "failed to read Track Media File")),
    };
    if !metadata.is_file() {
        return Err(not_found());
    }

    let total_len = metadata.len();
    let content_type = audio_content_type(&audio_path);

    let range_header = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok());

    let (status, start, end) = match range_header {
        None => {
            if total_len == 0 {
                (StatusCode::OK, 0, 0)
            } else {
                (StatusCode::OK, 0, total_len - 1)
            }
        }
        Some(value) => match parse_byte_range(value, total_len) {
            Some((start, end)) => (StatusCode::PARTIAL_CONTENT, start, end),
            None => {
                return Ok(Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{total_len}"))
                    .body(Body::empty())
                    .map_err(|error| internal_error(error, "failed to build range response"))?);
            }
        },
    };

    let length = if total_len == 0 { 0 } else { end - start + 1 };
    let mut file = tokio::fs::File::open(&audio_path)
        .await
        .map_err(|error| internal_error(error, "failed to open Track Media File"))?;
    if start > 0 {
        file.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(|error| internal_error(error, "failed to seek Track Media File"))?;
    }

    let stream = ReaderStream::new(file.take(length));
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, length.to_string());
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{total_len}"),
        );
    }

    builder
        .body(Body::from_stream(stream))
        .map_err(|error| internal_error(error, "failed to build audio response"))
}

fn parse_byte_range(value: &str, total_len: u64) -> Option<(u64, u64)> {
    if total_len == 0 {
        return None;
    }
    let spec = value.strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start_str, end_str) = spec.split_once('-')?;
    if start_str.is_empty() {
        let suffix = end_str.parse::<u64>().ok()?;
        if suffix == 0 {
            return None;
        }
        return Some((total_len.saturating_sub(suffix), total_len - 1));
    }

    let start = start_str.parse::<u64>().ok()?;
    if start >= total_len {
        return None;
    }
    let end = if end_str.is_empty() {
        total_len - 1
    } else {
        end_str.parse::<u64>().ok()?.min(total_len - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

fn audio_content_type(path: &FilePath) -> &'static str {
    match path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("mp3") => "audio/mpeg",
        Some("flac") => "audio/flac",
        Some("m4a") => "audio/mp4",
        Some("aac") => "audio/aac",
        Some("ogg") | Some("oga") | Some("opus") => "audio/ogg",
        Some("wav") => "audio/wav",
        Some("aiff") | Some("aif") => "audio/aiff",
        _ => "application/octet-stream",
    }
}

fn render_template<T: Template>(template: &T) -> Result<Html<String>, Response> {
    template
        .render()
        .map(Html)
        .map_err(|error| internal_error(error, "failed to render page template"))
}

fn is_htmx(headers: &HeaderMap) -> bool {
    headers
        .get("HX-Request")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

fn format_duration(duration_ms: i64) -> String {
    let total_seconds = duration_ms.max(0) / 1000;
    let minutes = total_seconds / 60;
    let seconds = total_seconds % 60;
    format!("{minutes}:{seconds:02}")
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "not found").into_response()
}

#[derive(Deserialize)]
struct PlayEventRequest {
    track_id: i64,
    event_type: String,
    position_ms: i64,
    duration_ms: i64,
}

#[derive(sqlx::FromRow)]
struct PlayEventTrackIdentity {
    id: i64,
    title: String,
    path: String,
    duration_ms: i64,
}

#[derive(sqlx::FromRow)]
struct PlayEventRow {
    id: i64,
    user_id: i64,
    track_id: i64,
    track_title: String,
    track_path: String,
    event_type: String,
    recorded_at: String,
    position_ms: i64,
    duration_ms: i64,
    full_listen: i64,
    display_name: String,
    role: String,
}

#[derive(Serialize)]
struct PlayEventUserSummary {
    id: i64,
    display_name: String,
    role: String,
}

#[derive(Serialize)]
struct PlayEventTrackSummary {
    id: i64,
    title: String,
    path: String,
}

#[derive(Serialize)]
struct PlayEventResponse {
    id: i64,
    event_type: String,
    user_id: i64,
    track_id: i64,
    user: PlayEventUserSummary,
    track: PlayEventTrackSummary,
    timestamp: String,
    position_ms: i64,
    duration_ms: i64,
    full_listen: bool,
}

impl From<PlayEventRow> for PlayEventResponse {
    fn from(row: PlayEventRow) -> Self {
        Self {
            id: row.id,
            event_type: row.event_type,
            user_id: row.user_id,
            track_id: row.track_id,
            user: PlayEventUserSummary {
                id: row.user_id,
                display_name: row.display_name,
                role: row.role,
            },
            track: PlayEventTrackSummary {
                id: row.track_id,
                title: row.track_title,
                path: row.track_path,
            },
            timestamp: row.recorded_at,
            position_ms: row.position_ms,
            duration_ms: row.duration_ms,
            full_listen: row.full_listen == 1,
        }
    }
}

async fn play_events(
    State(state): State<Arc<AppState>>,
) -> Result<Json<Vec<PlayEventResponse>>, Response> {
    let rows = sqlx::query_as::<_, PlayEventRow>(
        "SELECT pe.id, pe.user_id, pe.track_id, pe.track_title, pe.track_path, \
                pe.event_type, pe.recorded_at, pe.position_ms, pe.duration_ms, \
                pe.full_listen, u.display_name, u.role \
         FROM play_events pe JOIN users u ON u.id = pe.user_id \
         ORDER BY pe.id",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(|error| internal_error(error, "failed to list Play Events"))?;

    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

async fn record_play_event(
    State(state): State<Arc<AppState>>,
    Json(request): Json<PlayEventRequest>,
) -> Result<(StatusCode, Json<PlayEventResponse>), Response> {
    if request.position_ms < 0 || request.duration_ms < 0 {
        return Err((
            StatusCode::BAD_REQUEST,
            "position_ms and duration_ms must be non-negative",
        )
            .into_response());
    }
    if !matches!(
        request.event_type.as_str(),
        "started" | "progress" | "completed" | "skipped"
    ) {
        return Err((StatusCode::BAD_REQUEST, "invalid Play Event type").into_response());
    }

    let host = load_host(&state.pool).await?;
    let track = sqlx::query_as::<_, PlayEventTrackIdentity>(
        "SELECT id, title, path, duration_ms FROM tracks WHERE id = ?",
    )
    .bind(request.track_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| internal_error(error, "failed to load Track for Play Event"))?
    .ok_or_else(not_found)?;
    let duration_ms = if track.duration_ms > 0 {
        track.duration_ms
    } else {
        request.duration_ms
    };
    let reaches_full_listen =
        duration_ms > 0 && request.position_ms.saturating_mul(2) >= duration_ms;

    let mut tx = state
        .pool
        .begin()
        .await
        .map_err(|error| internal_error(error, "failed to start Play Event transaction"))?;
    let event_id = sqlx::query(
        "INSERT INTO play_events \
         (user_id, track_id, track_title, track_path, event_type, position_ms, duration_ms, full_listen) \
         VALUES (?, ?, ?, ?, ?, ?, ?, 0)",
    )
    .bind(host.id)
    .bind(track.id)
    .bind(&track.title)
    .bind(&track.path)
    .bind(&request.event_type)
    .bind(request.position_ms)
    .bind(duration_ms)
    .execute(&mut *tx)
    .await
    .map_err(|error| internal_error(error, "failed to record Play Event"))?
    .last_insert_rowid();

    if reaches_full_listen {
        sqlx::query(
            "UPDATE play_events SET full_listen = 1 \
             WHERE id = ? AND NOT EXISTS ( \
                 SELECT 1 FROM play_events AS other \
                 WHERE other.user_id = ? AND other.track_id = ? AND other.full_listen = 1 \
             )",
        )
        .bind(event_id)
        .bind(host.id)
        .bind(track.id)
        .execute(&mut *tx)
        .await
        .map_err(|error| internal_error(error, "failed to mark Full Listen"))?;
    }

    let row = sqlx::query_as::<_, PlayEventRow>(
        "SELECT pe.id, pe.user_id, pe.track_id, pe.track_title, pe.track_path, \
                pe.event_type, pe.recorded_at, pe.position_ms, pe.duration_ms, \
                pe.full_listen, u.display_name, u.role \
         FROM play_events pe JOIN users u ON u.id = pe.user_id \
         WHERE pe.id = ?",
    )
    .bind(event_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| internal_error(error, "failed to load recorded Play Event"))?;
    tx.commit()
        .await
        .map_err(|error| internal_error(error, "failed to commit Play Event"))?;

    Ok((StatusCode::CREATED, Json(row.into())))
}

#[derive(Serialize)]
struct StatusResponse {
    host: Host,
    user_count: i64,
}

async fn status(State(state): State<Arc<AppState>>) -> Result<Json<StatusResponse>, Response> {
    let host = load_host(&state.pool).await?;
    let user_count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users")
        .fetch_one(&state.pool)
        .await
        .map_err(|error| internal_error(error, "failed to count Users"))?;

    Ok(Json(StatusResponse { host, user_count }))
}

async fn load_host(pool: &SqlitePool) -> Result<Host, Response> {
    sqlx::query_as::<_, Host>(
        "SELECT id, display_name, role, created_at FROM users WHERE role = ? LIMIT 1",
    )
    .bind(HOST_ROLE)
    .fetch_one(pool)
    .await
    .map_err(|error| internal_error(error, "failed to load the Host User"))
}

fn internal_error(error: impl Display, context: &'static str) -> Response {
    tracing::error!(%error, "{context}");
    (StatusCode::INTERNAL_SERVER_ERROR, "internal server error").into_response()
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
