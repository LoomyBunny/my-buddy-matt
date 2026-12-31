use std::collections::HashMap;
use std::fmt::Display;
use std::path::{Component, Path as FilePath, PathBuf};
use std::sync::{Arc, Mutex};

use askama::Template;
use axum::body::Body;
use axum::extract::{FromRequest, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post, put};
use axum::{Form, Json, Router};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use crate::artwork;
use crate::db::HOST_ROLE;
use crate::enrichment;
use crate::feedback;
use crate::genre_continuation;
use crate::metadata_coverage::corrections;
use crate::mixes::{self, MixCache, MixKind, MixWeights};
use crate::musicbrainz::{self, MusicBrainzService};
use crate::placeholder::Placeholder;
use crate::playback::{self, FullListenRequest};
use crate::scan_lifecycle;
use crate::search;
use crate::up_next;

const HTMX_JS: &[u8] = include_bytes!("../static/htmx.min.js");
const APP_JS: &[u8] = include_bytes!("../static/app.js");
const STYLES_CSS: &[u8] = include_bytes!("../static/styles.css");

pub struct AppState {
    pub pool: SqlitePool,
    pub music_dir: PathBuf,
    pub scan_scheduler: scan_lifecycle::ScanScheduler,
    pub mix_cache: Arc<MixCache>,
    pub daily_artists_cache: Arc<DailyArtistsCache>,
    pub mix_weights: MixWeights,
    pub musicbrainz: Arc<MusicBrainzService>,
    pub expected_authorities: Arc<[String]>,
}

#[derive(Debug)]
pub struct DailyArtistsCache {
    inner: Mutex<DailyArtistsCacheInner>,
}

#[derive(Debug)]
struct DailyArtistsCacheInner {
    day: String,
    user_id: i64,
    artist_ids: Vec<i64>,
}

impl DailyArtistsCache {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(DailyArtistsCacheInner {
                day: String::new(),
                user_id: 0,
                artist_ids: Vec::new(),
            }),
        }
    }
}

impl Default for DailyArtistsCache {
    fn default() -> Self {
        Self::new()
    }
}

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/", get(dashboard_page))
        .route("/search", get(search_page))
        .route("/library", get(library_page))
        .route(
            "/metadata",
            get(crate::metadata_coverage::page).layer(axum::Extension(state.pool.clone())),
        )
        .route(
            "/metadata/corrections/:track_id",
            get(corrections::correction_page)
                .post(submit_metadata_correction)
                .layer(axum::Extension(state.pool.clone())),
        )
        .route("/artists", get(artists_page))
        .route("/albums", get(albums_page))
        .route("/library/fragment", get(library_fragment))
        .route("/scan/status", get(library_fragment))
        .route("/rescan", post(rescan))
        .route("/artists/:id", get(artist_page))
        .route("/albums/:id", get(album_page))
        .route("/albums/:id/musicbrainz", get(album_musicbrainz_page))
        .route(
            "/albums/:id/musicbrainz/verify",
            post(verify_album_musicbrainz),
        )
        .route(
            "/albums/:id/musicbrainz/search",
            post(search_album_musicbrainz),
        )
        .route(
            "/albums/:id/musicbrainz/confirm",
            post(confirm_album_musicbrainz),
        )
        .route(
            "/albums/:id/musicbrainz/candidates/:mbid/reject",
            post(reject_album_musicbrainz_candidate),
        )
        .route(
            "/albums/:id/musicbrainz/refresh",
            post(refresh_album_musicbrainz),
        )
        .route(
            "/albums/:id/musicbrainz/purge",
            post(purge_album_musicbrainz),
        )
        .route(
            "/albums/:id/musicbrainz/supplementary",
            post(cache_album_musicbrainz_supplementary),
        )
        .route(
            "/api/musicbrainz/albums/:id/baseline",
            get(album_musicbrainz_baseline),
        )
        .route("/host-tools", get(host_tools_page))
        .route("/credits", get(credits_page))
        .route("/tracks/:id", get(track_page))
        .route("/tracks/:id/audio", get(track_audio))
        .route("/tracks/:id/artwork", get(track_artwork))
        .route("/albums/:id/artwork", get(album_artwork))
        .route("/artists/:id/artwork", get(artist_artwork))
        .route("/api/status", get(status))
        .route("/api/playback-sessions", get(list_playback_sessions))
        .route(
            "/api/playback-sessions/:session_id",
            get(get_playback_session),
        )
        .route(
            "/api/playback-sessions/:session_id/track-playbacks/:track_playback_id/full-listen",
            put(record_full_listen),
        )
        .route("/api/full-listens", get(list_full_listens))
        .route("/api/recommendations/local", post(local_recommendations))
        .route("/api/up-next/status", get(up_next_status))
        .route("/api/tracks/:id/up-next", get(prepared_up_next))
        .route(
            "/api/tracks/:id/genre-continuation",
            post(genre_continuation::continuation_handler),
        )
        .route(
            "/api/playback-sessions/:session_id/up-next/refill",
            post(up_next::refill_handler),
        )
        .route("/api/mix-candidates/save", post(save_mix_candidate))
        .route(
            "/api/tracks/:id/listening-stats",
            get(track_listening_stats),
        )
        .route(
            "/api/albums/:id/listening-stats",
            get(album_listening_stats),
        )
        .route("/api/mixes/:id/play-stats", get(mix_play_stats))
        .route("/feedback", post(feedback::submit_form))
        .route("/api/feedback", post(feedback::submit_json))
        .route("/api/enrichment/import", post(import_enrichment))
        .route("/mixes", get(mixes_page))
        .route("/mixes/refresh", post(refresh_mixes))
        .route("/mixes/:id", get(mix_detail_page))
        .route("/recent", get(recent_page))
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
    track_count: i64,
    media_file_count: i64,
}

impl ScanStatus {
    fn is_scanning(&self) -> bool {
        self.state == "scanning"
    }

    fn is_failed(&self) -> bool {
        self.state == "failed"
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
    music_dir: &'a str,
    htmx: bool,
    scan_state: &'a str,
    scanning: bool,
    artists: Vec<ArtistRow>,
    artist_total: usize,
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
    artist_total: usize,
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

const LIBRARY_ARTIST_PREVIEW_COUNT: usize = 25;

fn library_artist_preview(artists: &mut Vec<ArtistRow>) -> usize {
    let total = artists.len();
    artists.truncate(LIBRARY_ARTIST_PREVIEW_COUNT);
    total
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

impl AlbumSummary {
    fn placeholder_svg(&self) -> String {
        Placeholder::from_name(&self.title).svg()
    }
}

#[derive(Template)]
#[template(path = "artist_albums.html")]
struct ArtistAlbumsTemplate {
    htmx: bool,
    artist: ArtistBasic,
    artist_placeholder_svg: String,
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
    media_file_count: i64,
}

struct AlbumTrackView {
    id: i64,
    title: String,
    disc_number: Option<i64>,
    track_number: Option<i64>,
    duration_ms: i64,
    media_file_count: i64,
    duration_display: String,
    artist_names: String,
}

/// A card view for Artist grids and the dashboard.
struct ArtistCard {
    id: i64,
    name: String,
    album_count: i64,
    track_count: i64,
    placeholder_svg: String,
}

/// A lightweight Mix preview card for the dashboard.
struct MixPreview {
    kind: MixKind,
    kind_label: String,
    description: String,
    url: String,
}

#[derive(Debug, Clone)]
struct SearchFormView {
    action: &'static str,
    query: String,
    label: &'static str,
    input_id: &'static str,
    required: bool,
}

impl SearchFormView {
    fn new(
        action: &'static str,
        query: &str,
        label: &'static str,
        input_id: &'static str,
        required: bool,
    ) -> Self {
        Self {
            action,
            query: query.to_string(),
            label,
            input_id,
            required,
        }
    }
}

#[derive(Template)]
#[template(path = "dashboard.html")]
struct DashboardTemplate {
    htmx: bool,
    search: SearchFormView,
    full_listens: Vec<playback::FullListenResponse>,
    mix_previews: Vec<MixPreview>,
    random_artists: Vec<ArtistCard>,
}

#[derive(Template)]
#[template(path = "artists.html")]
struct ArtistsPageTemplate {
    htmx: bool,
    search: SearchFormView,
    results: search::BrowseResults<search::ArtistMatch>,
    pagination_label: &'static str,
}

#[derive(Template)]
#[template(path = "albums.html")]
struct AlbumsPageTemplate {
    htmx: bool,
    search: SearchFormView,
    results: search::BrowseResults<search::AlbumMatch>,
    pagination_label: &'static str,
}

#[derive(Template)]
#[template(path = "search.html")]
struct SearchTemplate {
    htmx: bool,
    search: SearchFormView,
    results: search::Results,
}

#[derive(Debug, Deserialize)]
struct SearchQuery {
    q: Option<String>,
    artist_page: Option<String>,
    album_page: Option<String>,
    track_page: Option<String>,
}

#[derive(Debug, Deserialize)]
struct BrowseQuery {
    q: Option<String>,
    page: Option<String>,
}

#[derive(Template)]
#[template(path = "album_tracks.html")]
struct AlbumTracksTemplate {
    htmx: bool,
    album_id: i64,
    album: AlbumHeader,
    album_placeholder_svg: String,
    tracks: Vec<AlbumTrackView>,
}

#[derive(sqlx::FromRow)]
struct TrackDetailRow {
    id: i64,
    title: String,
    normalized_identity_key: Option<String>,
    preferred_media_file_id: Option<i64>,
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

#[derive(sqlx::FromRow)]
struct MediaFileRow {
    id: i64,
    path: String,
    file_size: i64,
    identity_diagnostic: Option<String>,
}

struct MediaFileView {
    path: String,
    file_size: i64,
    preferred: bool,
    identity_diagnostic: Option<String>,
}

struct TrackMetadataView {
    title: String,
    artist_names: String,
    album_title: String,
    genres: String,
    artists_corrected: bool,
}

#[derive(Template)]
#[template(path = "track.html")]
struct TrackTemplate {
    htmx: bool,
    track: TrackDetailRow,
    metadata: TrackMetadataView,
    feedback: feedback::FeedbackView,
    album_placeholder_svg: String,
    duration_display: String,
    artists: Vec<ArtistBasic>,
    artist_names: String,
    media_files: Vec<MediaFileView>,
    available: bool,
}

/// Build an ArtistCard from an ArtistRow, computing the placeholder SVG.
fn artist_card(row: &ArtistRow) -> ArtistCard {
    let placeholder = Placeholder::from_name(&row.name);
    ArtistCard {
        id: row.id,
        name: row.name.clone(),
        album_count: row.album_count,
        track_count: row.track_count,
        placeholder_svg: placeholder.svg(),
    }
}

const DASHBOARD_ARTIST_COUNT: usize = 8;

/// Pick up to eight random Artists using a date-seeded ordering. Artist IDs
/// keep the ordering deterministic even when a name is edited or non-ASCII.
fn random_artist_ids_for_day(artists: &[ArtistRow], user_id: i64, day: &str) -> Vec<i64> {
    let seed = format!("random-artists:{user_id}:{day}");
    let mut scored: Vec<(&ArtistRow, u64)> = artists
        .iter()
        .map(|artist| {
            let input = format!("{seed}:{}", artist.id);
            let hash = Sha256::digest(input.as_bytes());
            let score = u64::from_be_bytes([
                hash[0], hash[1], hash[2], hash[3], hash[4], hash[5], hash[6], hash[7],
            ]);
            (artist, score)
        })
        .collect();

    scored.sort_by_key(|(artist, score)| (*score, artist.id));
    scored
        .into_iter()
        .take(DASHBOARD_ARTIST_COUNT)
        .map(|(artist, _)| artist.id)
        .collect()
}

impl DailyArtistsCache {
    /// Return the cached selection for this User and local day. As with Mix
    /// candidates, additions do not reshuffle an existing daily selection.
    /// Removed Artists are omitted rather than leaving broken links. Vacancies
    /// are filled without reordering retained IDs, so a dashboard opened during
    /// a partial scan can still reach eight Artists when the scan completes.
    fn artists_for_day(&self, artists: &[ArtistRow], user_id: i64, day: &str) -> Vec<ArtistCard> {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner.day != day || inner.user_id != user_id {
            inner.day = day.to_string();
            inner.user_id = user_id;
            inner.artist_ids.clear();
        }

        let cards_for_ids = |ids: &[i64]| {
            let artists_by_id: HashMap<i64, &ArtistRow> =
                artists.iter().map(|artist| (artist.id, artist)).collect();
            ids.iter()
                .filter_map(|id| artists_by_id.get(id).map(|artist| artist_card(artist)))
                .collect::<Vec<_>>()
        };

        let mut selected = cards_for_ids(&inner.artist_ids);
        if selected.len() < DASHBOARD_ARTIST_COUNT {
            let retained_ids: std::collections::HashSet<i64> =
                selected.iter().map(|artist| artist.id).collect();
            let vacancies = DASHBOARD_ARTIST_COUNT - selected.len();
            let additions = random_artist_ids_for_day(artists, user_id, day)
                .into_iter()
                .filter(|id| !retained_ids.contains(id))
                .take(vacancies);

            inner.artist_ids = selected.iter().map(|artist| artist.id).collect();
            inner.artist_ids.extend(additions);
            selected = cards_for_ids(&inner.artist_ids);
        }
        selected
    }
}

async fn dashboard_page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Html<String>, Response> {
    let host = load_host(&state.pool).await?;

    // Continue Listening is a compact, reverse-chronological Track preview.
    // Optional Session grouping remains available at /recent?view=sessions.
    let full_listens = playback::recent_full_listens(&state.pool, host.id, 5, None)
        .await
        .map_err(playback::error_response)?
        .full_listens;

    // Preview every Mix kind without generating or saving candidates just to
    // render the dashboard. Each preview deep-links to its stable candidate.
    let mix_previews: Vec<MixPreview> = MixKind::ALL
        .into_iter()
        .map(|kind| MixPreview {
            kind,
            kind_label: kind.label().to_string(),
            description: kind.description().to_string(),
            url: format!("/mixes?candidate={}#{}", kind.as_str(), kind.anchor_id()),
        })
        .collect();

    // Random Artists are cached per User and local day, like Mix candidates.
    let library_data = load_library_data(&state.pool).await?;
    let day = chrono::Local::now().date_naive().to_string();
    let random_artists =
        state
            .daily_artists_cache
            .artists_for_day(&library_data.artists, host.id, &day);

    let template = DashboardTemplate {
        htmx: is_htmx(&headers),
        search: SearchFormView::new(
            "/search",
            "",
            "Search Artists, Albums, and Tracks",
            "library-search",
            true,
        ),
        full_listens,
        mix_previews,
        random_artists,
    };
    render_template(&template)
}

const MAX_SEARCH_QUERY_CHARS: usize = 200;

fn normalize_query(raw: Option<String>) -> Result<String, Response> {
    let query = raw.unwrap_or_default().trim().to_string();
    if query.chars().count() > MAX_SEARCH_QUERY_CHARS {
        return Err((
            StatusCode::BAD_REQUEST,
            "Search query must contain at most 200 characters",
        )
            .into_response());
    }
    Ok(query)
}

async fn search_page(
    State(state): State<Arc<AppState>>,
    Query(params): Query<SearchQuery>,
    headers: HeaderMap,
) -> Result<Html<String>, Response> {
    let query = normalize_query(params.q)?;
    let requested = search::Pages {
        artists: search::page_number(params.artist_page.as_deref()),
        albums: search::page_number(params.album_page.as_deref()),
        tracks: search::page_number(params.track_page.as_deref()),
    };
    let results = search::search(&state.pool, &query, requested)
        .await
        .map_err(|error| internal_error(error, "failed to search the Library"))?;
    let template = SearchTemplate {
        htmx: is_htmx(&headers),
        search: SearchFormView::new(
            "/search",
            &results.query,
            "Search Artists, Albums, and Tracks",
            "library-search",
            true,
        ),
        results,
    };
    render_template(&template)
}

async fn artists_page(
    State(state): State<Arc<AppState>>,
    Query(params): Query<BrowseQuery>,
    headers: HeaderMap,
) -> Result<Html<String>, Response> {
    let query = normalize_query(params.q)?;
    let page = search::page_number(params.page.as_deref());
    let results = search::browse_artists(&state.pool, &query, page)
        .await
        .map_err(|error| internal_error(error, "failed to load Artists"))?;
    let template = ArtistsPageTemplate {
        htmx: is_htmx(&headers),
        search: SearchFormView::new(
            "/artists",
            &results.query,
            "Search Artists",
            "artist-search",
            false,
        ),
        results,
        pagination_label: "Artist pages",
    };
    render_template(&template)
}

async fn albums_page(
    State(state): State<Arc<AppState>>,
    Query(params): Query<BrowseQuery>,
    headers: HeaderMap,
) -> Result<Html<String>, Response> {
    let query = normalize_query(params.q)?;
    let page = search::page_number(params.page.as_deref());
    let results = search::browse_albums(&state.pool, &query, page)
        .await
        .map_err(|error| internal_error(error, "failed to load Albums"))?;
    let template = AlbumsPageTemplate {
        htmx: is_htmx(&headers),
        search: SearchFormView::new(
            "/albums",
            &results.query,
            "Search Albums",
            "album-search",
            false,
        ),
        results,
        pagination_label: "Album pages",
    };
    render_template(&template)
}

async fn library_page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Html<String>, Response> {
    let data = load_library_data(&state.pool).await?;
    let music_dir = state.music_dir.display().to_string();
    let LibraryData {
        mut artists,
        scan,
        scan_errors,
        scanning,
        scan_state,
    } = data;
    let artist_total = library_artist_preview(&mut artists);
    let template = LibraryTemplate {
        music_dir: &music_dir,
        htmx: is_htmx(&headers),
        scan_state: &scan_state,
        scanning,
        artists,
        artist_total,
        scan,
        scan_errors,
    };
    render_template(&template)
}

async fn library_fragment(State(state): State<Arc<AppState>>) -> Result<Html<String>, Response> {
    let data = load_library_data(&state.pool).await?;
    let music_dir = state.music_dir.display().to_string();
    let LibraryData {
        mut artists,
        scan,
        scan_errors,
        scanning,
        scan_state,
    } = data;
    let artist_total = library_artist_preview(&mut artists);
    let template = LibraryLiveTemplate {
        music_dir: &music_dir,
        scan_state: &scan_state,
        scanning,
        artists,
        artist_total,
        scan,
        scan_errors,
    };
    render_template(&template)
}

async fn rescan(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    state
        .scan_scheduler
        .request()
        .await
        .map_err(|error| internal_error(error, "failed to start manual Library scan"))?;

    if is_htmx(&headers) {
        let data = load_library_data(&state.pool).await?;
        let LibraryData {
            mut artists,
            scan,
            scan_errors,
            scanning,
            scan_state,
        } = data;
        let music_dir = state.music_dir.display().to_string();
        let artist_total = library_artist_preview(&mut artists);
        let template = LibraryLiveTemplate {
            music_dir: &music_dir,
            scan_state: &scan_state,
            scanning,
            artists,
            artist_total,
            scan,
            scan_errors,
        };
        let mut response = render_template(&template)?.into_response();
        *response.status_mut() = StatusCode::ACCEPTED;
        Ok(response)
    } else {
        Ok(Redirect::to("/library").into_response())
    }
}

async fn load_library_data(pool: &SqlitePool) -> Result<LibraryData, Response> {
    let artists = sqlx::query_as::<_, ArtistRow>(
        "SELECT ar.id, ar.name, \
                COALESCE(track_counts.track_count, 0) AS track_count, \
                COALESCE(album_counts.album_count, 0) AS album_count \
         FROM artists ar \
         LEFT JOIN ( \
           SELECT ta.artist_id, COUNT(*) AS track_count \
           FROM track_artists ta \
           JOIN tracks t ON t.id = ta.track_id \
           WHERE t.preferred_media_file_id IS NOT NULL \
           GROUP BY ta.artist_id \
         ) track_counts ON track_counts.artist_id = ar.id \
         LEFT JOIN ( \
           SELECT artist_id, COUNT(*) AS album_count \
           FROM ( \
             SELECT a.album_artist_id AS artist_id, a.id AS album_id FROM albums a \
             WHERE EXISTS ( \
               SELECT 1 FROM tracks t \
               WHERE t.album_id = a.id AND t.preferred_media_file_id IS NOT NULL \
             ) \
             UNION \
             SELECT ta.artist_id, t.album_id AS album_id \
             FROM tracks t \
             JOIN track_artists ta ON ta.track_id = t.id \
             WHERE t.preferred_media_file_id IS NOT NULL \
           ) \
           GROUP BY artist_id \
         ) album_counts ON album_counts.artist_id = ar.id \
         WHERE COALESCE(track_counts.track_count, 0) > 0 \
            OR COALESCE(album_counts.album_count, 0) > 0 \
         ORDER BY lower(ar.name), ar.name, ar.id",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| internal_error(error, "failed to load Artists"))?;

    let scan = sqlx::query_as::<_, ScanStatus>(
        "SELECT state, finished_at, discovered, added, updated, unchanged, skipped, \
                removed, failure_message, \
                (SELECT COUNT(*) FROM tracks t WHERE t.preferred_media_file_id IS NOT NULL) AS track_count, \
                (SELECT COUNT(*) FROM media_files) AS media_file_count \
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
    let artist = sqlx::query_as::<_, ArtistBasic>(
        "SELECT ar.id, ar.name FROM artists ar \
         WHERE ar.id = ? AND ( \
           EXISTS ( \
             SELECT 1 FROM albums a JOIN tracks t ON t.album_id = a.id \
             WHERE a.album_artist_id = ar.id AND t.preferred_media_file_id IS NOT NULL \
           ) OR EXISTS ( \
             SELECT 1 FROM track_artists ta JOIN tracks t ON t.id = ta.track_id \
             WHERE ta.artist_id = ar.id AND t.preferred_media_file_id IS NOT NULL \
           ) \
         )",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| internal_error(error, "failed to load Artist"))?
    .ok_or_else(not_found)?;

    let albums = sqlx::query_as::<_, AlbumSummary>(
        "SELECT a.id, a.title, ar.name AS album_artist_name, \
           (SELECT COUNT(*) FROM tracks t \
            WHERE t.album_id = a.id AND t.preferred_media_file_id IS NOT NULL) AS track_count \
         FROM albums a \
         JOIN artists ar ON ar.id = a.album_artist_id \
         WHERE (a.album_artist_id = ? \
            OR a.id IN ( \
              SELECT t.album_id FROM tracks t \
              JOIN track_artists ta ON ta.track_id = t.id \
              WHERE ta.artist_id = ? AND t.preferred_media_file_id IS NOT NULL \
            )) \
           AND EXISTS ( \
             SELECT 1 FROM tracks t \
             WHERE t.album_id = a.id AND t.preferred_media_file_id IS NOT NULL \
           ) \
         ORDER BY lower(a.title), a.title, a.id",
    )
    .bind(id)
    .bind(id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| internal_error(error, "failed to load Artist Albums"))?;

    let artist_placeholder_svg = Placeholder::from_name(&artist.name).svg();
    let template = ArtistAlbumsTemplate {
        htmx: is_htmx(&headers),
        artist,
        artist_placeholder_svg,
        albums,
    };
    render_template(&template)
}

async fn album_page(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Html<String>, Response> {
    let album = sqlx::query_as::<_, AlbumHeader>(
        "SELECT a.title, ar.id AS album_artist_id, ar.name AS album_artist_name \
         FROM albums a JOIN artists ar ON ar.id = a.album_artist_id \
         WHERE a.id = ? AND EXISTS ( \
           SELECT 1 FROM tracks t \
           WHERE t.album_id = a.id AND t.preferred_media_file_id IS NOT NULL \
         )",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| internal_error(error, "failed to load Album"))?
    .ok_or_else(not_found)?;

    let track_rows = sqlx::query_as::<_, AlbumTrackRow>(
        "SELECT t.id, t.title, t.disc_number, t.track_number, t.duration_ms, \
                (SELECT COUNT(*) FROM media_files mf WHERE mf.track_id = t.id) AS media_file_count \
         FROM tracks t \
         WHERE t.album_id = ? AND t.preferred_media_file_id IS NOT NULL \
         ORDER BY COALESCE(t.disc_number, 1), t.track_number IS NULL, t.track_number, \
                  lower(t.title), t.title, t.id",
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
         WHERE t.album_id = ? AND t.preferred_media_file_id IS NOT NULL \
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
            media_file_count: row.media_file_count,
            duration_display: format_duration(row.duration_ms),
            artist_names: artists_by_track
                .get(&row.id)
                .map(|names| names.join(", "))
                .unwrap_or_default(),
        })
        .collect();

    let album_placeholder_svg = Placeholder::from_name(&album.title).svg();
    let template = AlbumTracksTemplate {
        htmx: is_htmx(&headers),
        album_id: id,
        album,
        album_placeholder_svg,
        tracks,
    };
    render_template(&template)
}

#[derive(Template)]
#[template(path = "musicbrainz_album.html")]
struct AlbumMusicBrainzTemplate {
    htmx: bool,
    album_id: i64,
    album: AlbumHeader,
    baseline: musicbrainz::Baseline,
    candidates: Vec<musicbrainz::CandidateView>,
    attributions: Vec<musicbrainz::AttributionView>,
    notice: Option<String>,
}

#[derive(Template)]
#[template(path = "host_tools.html")]
struct HostToolsTemplate {
    htmx: bool,
}

#[derive(Template)]
#[template(path = "credits.html")]
struct CreditsTemplate {
    htmx: bool,
}

#[derive(Debug, Deserialize)]
struct VerifyMusicBrainzForm {
    release_mbid: Option<String>,
}
#[derive(Debug, Deserialize)]
struct SearchMusicBrainzForm {
    query: String,
    refresh: Option<String>,
}
#[derive(Debug, Deserialize)]
struct ConfirmMusicBrainzForm {
    release_mbid: String,
}
#[derive(Debug, Deserialize)]
struct SupplementaryMusicBrainzForm {
    entity_type: Option<String>,
    mbid: String,
    refresh: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PurgeMusicBrainzForm {
    confirmation: Option<String>,
}

async fn album_musicbrainz_page(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    render_album_musicbrainz_page(state, &headers, id, None).await
}

async fn render_album_musicbrainz_page(
    state: Arc<AppState>,
    headers: &HeaderMap,
    album_id: i64,
    notice: Option<String>,
) -> Result<Response, Response> {
    let host = load_host(&state.pool).await?;
    let album = sqlx::query_as::<_, AlbumHeader>(
        "SELECT a.title, ar.id AS album_artist_id, ar.name AS album_artist_name \
         FROM albums a JOIN artists ar ON ar.id = a.album_artist_id WHERE a.id = ?",
    )
    .bind(album_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| internal_error(error, "failed to load Album verification page"))?
    .ok_or_else(not_found)?;
    let baseline = state
        .musicbrainz
        .baseline(album_id, host.id)
        .await
        .map_err(musicbrainz_error_response)?;
    let candidates = state
        .musicbrainz
        .candidates(album_id)
        .await
        .map_err(musicbrainz_error_response)?;
    let attributions = state
        .musicbrainz
        .attributions(album_id)
        .await
        .map_err(musicbrainz_error_response)?;
    render_template(&AlbumMusicBrainzTemplate {
        htmx: is_htmx(headers),
        album_id,
        album,
        baseline,
        candidates,
        attributions,
        notice,
    })
    .map(|html| html.into_response())
}

async fn album_musicbrainz_baseline(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<musicbrainz::Baseline>, Response> {
    let host = load_host(&state.pool).await?;
    Ok(Json(
        state
            .musicbrainz
            .baseline(id, host.id)
            .await
            .map_err(musicbrainz_error_response)?,
    ))
}

async fn verify_album_musicbrainz(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<VerifyMusicBrainzForm>,
) -> Result<Response, Response> {
    require_explicit_instance_action(&headers, &state.expected_authorities)?;
    let host = load_host(&state.pool).await?;
    state
        .musicbrainz
        .verify(id, host.id, form.release_mbid.as_deref(), false)
        .await
        .map_err(musicbrainz_error_response)?;
    render_album_musicbrainz_page(
        state,
        &headers,
        id,
        Some("Explicit one-Album verification finished; review the persisted state below.".into()),
    )
    .await
}

async fn refresh_album_musicbrainz(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    require_explicit_instance_action(&headers, &state.expected_authorities)?;
    let host = load_host(&state.pool).await?;
    let current = state
        .musicbrainz
        .baseline(id, host.id)
        .await
        .map_err(musicbrainz_error_response)?;
    let release_mbid = current
        .verification
        .as_ref()
        .map(|verification| verification.release_mbid.as_str())
        .filter(|mbid| !mbid.is_empty());
    state
        .musicbrainz
        .verify(id, host.id, release_mbid, true)
        .await
        .map_err(musicbrainz_error_response)?;
    render_album_musicbrainz_page(
        state,
        &headers,
        id,
        Some("Explicit refresh of the current verification's core responses finished.".into()),
    )
    .await
}

async fn search_album_musicbrainz(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<SearchMusicBrainzForm>,
) -> Result<Response, Response> {
    require_explicit_instance_action(&headers, &state.expected_authorities)?;
    let host = load_host(&state.pool).await?;
    state
        .musicbrainz
        .search(id, host.id, &form.query, form.refresh.is_some())
        .await
        .map_err(musicbrainz_error_response)?;
    render_album_musicbrainz_page(
        state,
        &headers,
        id,
        Some("Candidates only: no result was automatically selected or confirmed.".into()),
    )
    .await
}

async fn confirm_album_musicbrainz(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<ConfirmMusicBrainzForm>,
) -> Result<Response, Response> {
    require_explicit_instance_action(&headers, &state.expected_authorities)?;
    let host = load_host(&state.pool).await?;
    state
        .musicbrainz
        .confirm(id, host.id, &form.release_mbid)
        .await
        .map_err(musicbrainz_error_response)?;
    render_album_musicbrainz_page(
        state,
        &headers,
        id,
        Some("The explicitly selected candidate underwent exact-entity validation.".into()),
    )
    .await
}

async fn reject_album_musicbrainz_candidate(
    State(state): State<Arc<AppState>>,
    Path((id, mbid)): Path<(i64, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    require_explicit_instance_action(&headers, &state.expected_authorities)?;
    let host = load_host(&state.pool).await?;
    state
        .musicbrainz
        .reject_candidate(id, host.id, &mbid)
        .await
        .map_err(musicbrainz_error_response)?;
    if is_htmx(&headers) {
        render_album_musicbrainz_page(
            state,
            &headers,
            id,
            Some("The explicitly selected candidate was rejected.".into()),
        )
        .await
    } else {
        Ok(Redirect::to(&format!("/albums/{id}/musicbrainz")).into_response())
    }
}

async fn purge_album_musicbrainz(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    request: Request,
) -> Result<Response, Response> {
    // Authority is deliberately checked before any body/form extraction. The
    // extractor still runs below only after this guard, preserving Axum's
    // content-type and malformed-urlencoding rejections without letting them
    // bypass the explicit Instance-action boundary.
    require_explicit_instance_action(&headers, &state.expected_authorities)?;
    let Form(form) = Form::<PurgeMusicBrainzForm>::from_request(request, &())
        .await
        .map_err(IntoResponse::into_response)?;
    if form.confirmation.as_deref() != Some("purge") {
        return Err((
            StatusCode::BAD_REQUEST,
            "explicit purge confirmation is required",
        )
            .into_response());
    }
    state
        .musicbrainz
        .purge(id)
        .await
        .map_err(musicbrainz_error_response)?;
    if is_htmx(&headers) {
        render_album_musicbrainz_page(
            state,
            &headers,
            id,
            Some("This Album's cached responses and verification were purged.".into()),
        )
        .await
    } else {
        Ok(Redirect::to(&format!("/albums/{id}/musicbrainz")).into_response())
    }
}

async fn cache_album_musicbrainz_supplementary(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<SupplementaryMusicBrainzForm>,
) -> Result<Response, Response> {
    require_explicit_instance_action(&headers, &state.expected_authorities)?;
    let host = load_host(&state.pool).await?;
    let entity = match form.entity_type.as_deref().unwrap_or("release") {
        "release" => musicbrainz::SupplementaryEntity::Release,
        "artist" => musicbrainz::SupplementaryEntity::Artist,
        "recording" => musicbrainz::SupplementaryEntity::Recording,
        _ => return Err((StatusCode::BAD_REQUEST, "invalid entity_type").into_response()),
    };
    state
        .musicbrainz
        .cache_supplementary(id, host.id, entity, &form.mbid, form.refresh.is_some())
        .await
        .map_err(musicbrainz_error_response)?;
    render_album_musicbrainz_page(state, &headers, id,
        Some("Supplementary raw response cached with CC BY-NC-SA 3.0 provenance; its fields remain unused and undisplayed.".into())).await
}

async fn host_tools_page(headers: HeaderMap) -> Result<Html<String>, Response> {
    render_template(&HostToolsTemplate {
        htmx: is_htmx(&headers),
    })
}

async fn credits_page(headers: HeaderMap) -> Result<Html<String>, Response> {
    render_template(&CreditsTemplate {
        htmx: is_htmx(&headers),
    })
}

async fn submit_metadata_correction(
    State(state): State<Arc<AppState>>,
    Path(track_id): Path<i64>,
    headers: HeaderMap,
    Form(form): Form<corrections::CorrectionForm>,
) -> Result<Response, Response> {
    require_explicit_instance_action(&headers, &state.expected_authorities)?;
    corrections::submit_correction(
        axum::Extension(state.pool.clone()),
        Path(track_id),
        headers,
        Form(form),
    )
    .await
}

fn require_explicit_instance_action(
    headers: &HeaderMap,
    expected_authorities: &[String],
) -> Result<(), Response> {
    let same_origin = headers
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.eq_ignore_ascii_case("same-origin"))
        .unwrap_or(false);
    let origin = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok());
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok());
    let permitted = origin
        .zip(host)
        .and_then(|(origin, host)| {
            let (scheme, authority) = origin_authority(origin)?;
            (authority_allowed(scheme, authority, expected_authorities)
                && authority_allowed(scheme, host, expected_authorities))
            .then_some(())
        })
        .is_some();
    if !same_origin || !permitted {
        return Err((
            StatusCode::FORBIDDEN,
            "explicit same-origin User action required for an expected Instance authority",
        )
            .into_response());
    }
    Ok(())
}

fn origin_authority(origin: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = origin.split_once("://")?;
    if !matches!(scheme, "http" | "https")
        || rest.contains('@')
        || rest.chars().any(char::is_whitespace)
    {
        return None;
    }
    let mut parts = rest.splitn(2, '/');
    let authority = parts.next().unwrap_or_default();
    if parts.next().is_some_and(|path| !path.is_empty()) || authority.is_empty() {
        return None;
    }
    Some((scheme, authority))
}

fn authority_allowed(scheme: &str, authority: &str, expected: &[String]) -> bool {
    let authority = normalize_authority(scheme, authority);
    expected
        .iter()
        .any(|candidate| normalize_authority(scheme, candidate) == authority)
}

fn normalize_authority(scheme: &str, authority: &str) -> String {
    let authority = authority.to_ascii_lowercase();
    match scheme {
        "http" => authority
            .strip_suffix(":80")
            .unwrap_or(&authority)
            .to_string(),
        "https" => authority
            .strip_suffix(":443")
            .unwrap_or(&authority)
            .to_string(),
        _ => authority,
    }
}

fn musicbrainz_error_response(error: musicbrainz::MusicBrainzError) -> Response {
    match error {
        musicbrainz::MusicBrainzError::Invalid(message) => {
            (StatusCode::BAD_REQUEST, message).into_response()
        }
        musicbrainz::MusicBrainzError::Conflict(message) => {
            (StatusCode::CONFLICT, message).into_response()
        }
        musicbrainz::MusicBrainzError::NotFound(message) => {
            (StatusCode::NOT_FOUND, message).into_response()
        }
        musicbrainz::MusicBrainzError::Transient {
            message,
            retry_after,
        } => {
            let mut response = (StatusCode::SERVICE_UNAVAILABLE, message).into_response();
            response.headers_mut().insert(
                header::RETRY_AFTER,
                header::HeaderValue::from_str(
                    &musicbrainz::retry_delay_seconds(retry_after).to_string(),
                )
                .unwrap_or_else(|_| header::HeaderValue::from_static("1")),
            );
            response
        }
        musicbrainz::MusicBrainzError::Internal(error) => {
            internal_error(error, "MusicBrainz pilot request failed")
        }
    }
}

async fn track_page(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Html<String>, Response> {
    let track = sqlx::query_as::<_, TrackDetailRow>(
        "SELECT t.id, t.title, t.normalized_identity_key, t.preferred_media_file_id, \
                t.album_id, a.title AS album_title, \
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

    if track.preferred_media_file_id.is_none() {
        return Err(not_found());
    }

    let host = load_host(&state.pool).await?;
    let effective = corrections::load_effective_metadata(&state.pool, host.id, id)
        .await
        .map_err(|error| internal_error(error, "failed to load effective Track Metadata"))?
        .ok_or_else(not_found)?;
    let return_to = format!("/tracks/{id}");
    let feedback_view =
        feedback::load_track_view(&state.pool, host.id, id, &format!("track:{id}"), &return_to)
            .await
            .map_err(|error| internal_error(error, "failed to load Track feedback"))?;

    let artists = sqlx::query_as::<_, ArtistBasic>(
        "SELECT ar.id, ar.name FROM track_artists ta \
         JOIN artists ar ON ar.id = ta.artist_id \
         WHERE ta.track_id = ? ORDER BY ta.position, ar.name",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| internal_error(error, "failed to load Track artist credits"))?;

    let media_file_rows = sqlx::query_as::<_, MediaFileRow>(
        "SELECT id, path, file_size, identity_diagnostic FROM media_files \
         WHERE track_id = ? ORDER BY path, id",
    )
    .bind(id)
    .fetch_all(&state.pool)
    .await
    .map_err(|error| internal_error(error, "failed to load Track Media Files"))?;

    let available = track.preferred_media_file_id.is_some();
    let preferred_media_file_id = track.preferred_media_file_id;
    let media_files = media_file_rows
        .into_iter()
        .map(|row| MediaFileView {
            path: row.path,
            file_size: row.file_size,
            preferred: Some(row.id) == preferred_media_file_id,
            identity_diagnostic: row.identity_diagnostic,
        })
        .collect();
    let duration_display = format_duration(track.duration_ms);
    let mut artist_names = artists
        .iter()
        .map(|artist| artist.name.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    if artist_names.is_empty() {
        artist_names = track.album_artist_name.clone();
    }
    let display_value = |value: &str| {
        if value.trim().is_empty() {
            "Unknown".to_string()
        } else {
            value.to_string()
        }
    };
    let metadata = TrackMetadataView {
        title: display_value(&effective.title),
        artist_names: display_value(&effective.artist_names),
        album_title: display_value(&effective.album_title),
        genres: if effective.genres.is_empty() {
            "Unknown / neutral".to_string()
        } else {
            effective.genres.join(", ")
        },
        artists_corrected: effective
            .corrected_fields
            .iter()
            .any(|field| field == "artist_names"),
    };
    let album_placeholder_svg = Placeholder::from_name(&metadata.album_title).svg();
    let template = TrackTemplate {
        htmx: is_htmx(&headers),
        track,
        metadata,
        feedback: feedback_view,
        album_placeholder_svg,
        duration_display,
        artists,
        artist_names,
        media_files,
        available,
    };
    render_template(&template)
}

#[derive(Debug, Deserialize)]
struct TrackArtworkQuery {
    placeholder: Option<String>,
}

async fn track_artwork(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Query(query): Query<TrackArtworkQuery>,
) -> Result<Response, Response> {
    let source = artwork::track_source(&state.pool, id)
        .await
        .map_err(|error| internal_error(error, "failed to resolve Track artwork"))?
        .ok_or_else(not_found)?;
    serve_artwork(&state, source, query.placeholder.as_deref()).await
}

async fn album_artwork(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Response, Response> {
    let source = artwork::album_source(&state.pool, id)
        .await
        .map_err(|error| internal_error(error, "failed to resolve Album artwork"))?
        .ok_or_else(not_found)?;
    serve_artwork(&state, source, None).await
}

async fn artist_artwork(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Response, Response> {
    let source = artwork::artist_source(&state.pool, id)
        .await
        .map_err(|error| internal_error(error, "failed to resolve Artist artwork"))?
        .ok_or_else(not_found)?;
    serve_artwork(&state, source, None).await
}

async fn serve_artwork(
    state: &AppState,
    source: artwork::Source,
    placeholder_override: Option<&str>,
) -> Result<Response, Response> {
    let artwork = match artwork::load(&state.music_dir, &source).await {
        Ok(artwork) => artwork,
        Err(artwork::LoadError::Busy) => {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "1")],
                "artwork resolver busy",
            )
                .into_response());
        }
        Err(error) => {
            return Err(internal_error(error, "failed to read local artwork"));
        }
    };
    let (bytes, content_type) = match artwork {
        Some(artwork) => (artwork.bytes, artwork.content_type),
        None => {
            let placeholder_svg = match placeholder_override {
                Some(name) if !name.is_empty() && name.chars().count() <= 512 => {
                    Placeholder::from_name(name).svg()
                }
                Some(_) => {
                    // Do not cover a caller's corrected inline SVG with the
                    // raw scanner title. The image error path preserves that
                    // inline fallback without weakening the 512-char bound.
                    return Err(
                        (StatusCode::BAD_REQUEST, "invalid artwork placeholder").into_response()
                    );
                }
                None => source.placeholder_svg(),
            };
            (placeholder_svg.into_bytes(), "image/svg+xml; charset=utf-8")
        }
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, bytes.len().to_string())
        .header(header::CACHE_CONTROL, "private, no-cache")
        .header("x-content-type-options", "nosniff")
        .header("content-security-policy", "default-src 'none'; sandbox")
        .body(Body::from(bytes))
        .map_err(|error| internal_error(error, "failed to build artwork response"))
}

async fn track_audio(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let relative_path = sqlx::query_scalar::<_, String>(
        "SELECT mf.path FROM tracks t \
         JOIN media_files mf ON mf.id = t.preferred_media_file_id AND mf.track_id = t.id \
         WHERE t.id = ?",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await
    .map_err(|error| internal_error(error, "failed to load preferred Media File"))?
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
                return Response::builder()
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{total_len}"))
                    .body(Body::empty())
                    .map_err(|error| internal_error(error, "failed to build range response"));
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecentQuery {
    limit: Option<i64>,
    cursor: Option<String>,
}

impl RecentQuery {
    fn limit(&self) -> i64 {
        self.limit.unwrap_or(25)
    }
}

async fn list_playback_sessions(
    State(state): State<Arc<AppState>>,
    Query(query): Query<RecentQuery>,
) -> Result<Json<playback::PlaybackSessionsPage>, Response> {
    let host = load_host(&state.pool).await?;
    let sessions =
        playback::recent_sessions(&state.pool, host.id, query.limit(), query.cursor.as_deref())
            .await
            .map_err(playback::error_response)?;
    Ok(Json(sessions))
}

async fn get_playback_session(
    State(state): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> Result<Json<playback::PlaybackSessionResponse>, Response> {
    let host = load_host(&state.pool).await?;
    let session = playback::recent_session(&state.pool, host.id, &session_id)
        .await
        .map_err(playback::error_response)?;
    Ok(Json(session))
}

async fn record_full_listen(
    State(state): State<Arc<AppState>>,
    Path((session_id, track_playback_id)): Path<(String, String)>,
    Json(request): Json<FullListenRequest>,
) -> Result<(StatusCode, Json<playback::FullListenResponse>), Response> {
    let host = load_host(&state.pool).await?;
    let outcome = playback::record_full_listen(
        &state.pool,
        host.id,
        &session_id,
        &track_playback_id,
        request,
    )
    .await
    .map_err(playback::error_response)?;
    let status = if outcome.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((status, Json(outcome.full_listen)))
}

async fn list_full_listens(
    State(state): State<Arc<AppState>>,
    Query(query): Query<RecentQuery>,
) -> Result<Json<playback::FullListensPage>, Response> {
    let host = load_host(&state.pool).await?;
    let full_listens =
        playback::recent_full_listens(&state.pool, host.id, query.limit(), query.cursor.as_deref())
            .await
            .map_err(playback::error_response)?;
    Ok(Json(full_listens))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LocalRecommendationRequest {
    selection: playback::SelectionRequest,
    current_track_id: i64,
    #[serde(default)]
    exclude_track_ids: Vec<i64>,
    limit: Option<i64>,
}

async fn local_recommendations(
    State(state): State<Arc<AppState>>,
    Json(request): Json<LocalRecommendationRequest>,
) -> Result<Json<mixes::LocalRecommendationResponse>, Response> {
    let host = load_host(&state.pool).await?;
    let selection = match request.selection.kind {
        playback::SelectionKind::Track => {
            mixes::RecommendationSelection::Track(request.selection.id)
        }
        playback::SelectionKind::Album => {
            mixes::RecommendationSelection::Album(request.selection.id)
        }
        playback::SelectionKind::Mix => mixes::RecommendationSelection::Mix(request.selection.id),
    };
    let response = mixes::local_recommendations(
        &state.pool,
        host.id,
        &state.mix_weights,
        selection,
        request.current_track_id,
        &request.exclude_track_ids,
        request.limit,
    )
    .await
    .map_err(mix_error_response)?;
    Ok(Json(response))
}

async fn up_next_status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<up_next::UpNextStatus>, Response> {
    let host = load_host(&state.pool).await?;
    let status = up_next::status(&state.pool, host.id, &state.mix_weights)
        .await
        .map_err(|error| internal_error(error, "failed to load Up Next status"))?;
    Ok(Json(status))
}

async fn prepared_up_next(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Response, Response> {
    let host = load_host(&state.pool).await?;
    let prepared = up_next::get_prepared_up_next(&state.pool, host.id, id, &state.mix_weights)
        .await
        .map_err(|error| internal_error(error, "failed to load prepared Up Next list"))?;
    match prepared {
        Some(prepared) => Ok(Json(prepared).into_response()),
        None => Ok(StatusCode::NOT_FOUND.into_response()),
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveMixCandidateRequest {
    generation_key: String,
    track_id: i64,
}

#[derive(Serialize)]
struct SaveMixCandidateResponse {
    mix_id: i64,
    generation_key: String,
    created: bool,
}

async fn save_mix_candidate(
    State(state): State<Arc<AppState>>,
    Json(request): Json<SaveMixCandidateRequest>,
) -> Result<(StatusCode, Json<SaveMixCandidateResponse>), Response> {
    let host = load_host(&state.pool).await?;
    let outcome = mixes::save_candidate_for_playback(
        &state.pool,
        &state.mix_cache,
        host.id,
        &request.generation_key,
        request.track_id,
    )
    .await
    .map_err(mix_error_response)?;
    let status = if outcome.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(SaveMixCandidateResponse {
            mix_id: outcome.mix_id,
            generation_key: request.generation_key,
            created: outcome.created,
        }),
    ))
}

async fn track_listening_stats(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<playback::TrackListeningStats>, Response> {
    let host = load_host(&state.pool).await?;
    let stats = playback::track_listening_stats(&state.pool, host.id, id)
        .await
        .map_err(playback::error_response)?;
    Ok(Json(stats))
}

async fn album_listening_stats(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<playback::AlbumListeningStats>, Response> {
    let host = load_host(&state.pool).await?;
    let stats = playback::album_listening_stats(&state.pool, host.id, id)
        .await
        .map_err(playback::error_response)?;
    Ok(Json(stats))
}

async fn mix_play_stats(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<playback::MixPlayStats>, Response> {
    let host = load_host(&state.pool).await?;
    let stats = playback::mix_play_stats(&state.pool, host.id, id)
        .await
        .map_err(playback::error_response)?;
    Ok(Json(stats))
}

#[derive(Debug, Deserialize)]
struct MixPageQuery {
    genre: Option<String>,
    candidate: Option<String>,
}

#[derive(Template)]
#[template(path = "mixes.html")]
struct MixesTemplate {
    htmx: bool,
    candidates: Vec<mixes::MixCandidate>,
    selected_candidate: MixKind,
    genre_enabled: bool,
    feedback_views: HashMap<i64, feedback::FeedbackView>,
}

#[derive(Template)]
#[template(path = "mix_detail.html")]
struct MixDetailTemplate {
    htmx: bool,
    mix: mixes::SavedMix,
    feedback_views: HashMap<i64, feedback::FeedbackView>,
}

impl MixesTemplate {
    fn feedback_for(&self, track_id: &i64) -> &feedback::FeedbackView {
        self.feedback_views
            .get(track_id)
            .expect("every rendered Mix Track has a feedback view")
    }
}

impl MixDetailTemplate {
    fn feedback_for(&self, track_id: &i64) -> &feedback::FeedbackView {
        self.feedback_views
            .get(track_id)
            .expect("every rendered saved Mix Track has a feedback view")
    }
}

async fn load_mix_feedback_views(
    state: &AppState,
    user_id: i64,
    tracks: &[mixes::MixTrack],
    context: &str,
    return_to: &str,
) -> Result<HashMap<i64, feedback::FeedbackView>, Response> {
    let mut views = HashMap::new();
    for track in tracks {
        let view = feedback::load_track_view(&state.pool, user_id, track.id, context, return_to)
            .await
            .map_err(|error| internal_error(error, "failed to load Mix Track feedback"))?;
        views.insert(track.id, view);
    }
    Ok(views)
}

struct RecentPagination {
    visible: bool,
    newest_url: Option<String>,
    next_url: Option<String>,
}

#[derive(Template)]
#[template(path = "recent.html")]
struct RecentTemplate {
    htmx: bool,
    recent: Vec<playback::PlaybackSessionResponse>,
    full_listens: Vec<playback::FullListenResponse>,
    show_sessions: bool,
    pagination: RecentPagination,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecentPageQuery {
    limit: Option<i64>,
    cursor: Option<String>,
    view: Option<String>,
}

impl RecentPageQuery {
    fn limit(&self) -> i64 {
        self.limit.unwrap_or(25)
    }
}

fn parse_mix_candidate(value: Option<&str>) -> Result<Option<MixKind>, Response> {
    value
        .map(|value| {
            MixKind::from_str(value)
                .ok_or_else(|| (StatusCode::BAD_REQUEST, "unknown Mix candidate").into_response())
        })
        .transpose()
}

fn mix_return_path(candidate: Option<MixKind>, genre_enabled: bool) -> String {
    let mut parameters = Vec::new();
    if let Some(candidate) = candidate {
        parameters.push(format!("candidate={}", candidate.as_str()));
    }
    if !genre_enabled {
        parameters.push("genre=off".to_string());
    }
    let mut path = if parameters.is_empty() {
        "/mixes".to_string()
    } else {
        format!("/mixes?{}", parameters.join("&"))
    };
    if let Some(candidate) = candidate {
        path.push_str(&format!("#{}", candidate.anchor_id()));
    }
    path
}

fn recent_pagination(
    next_cursor: Option<String>,
    limit: i64,
    has_cursor: bool,
    show_sessions: bool,
) -> RecentPagination {
    let mut newest = format!("/recent?limit={limit}");
    if show_sessions {
        newest.push_str("&view=sessions");
    }
    let next_url = next_cursor.map(|cursor| format!("{newest}&cursor={cursor}"));
    let newest_url = has_cursor.then_some(newest);
    RecentPagination {
        visible: next_url.is_some() || newest_url.is_some(),
        newest_url,
        next_url,
    }
}

fn selected_mix_candidate(
    candidates: &[mixes::MixCandidate],
    requested: Option<MixKind>,
) -> MixKind {
    requested
        .filter(|requested| {
            candidates
                .iter()
                .any(|candidate| candidate.kind == *requested)
        })
        .or_else(|| candidates.first().map(|candidate| candidate.kind))
        .unwrap_or(MixKind::Popular30)
}

async fn mixes_page(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MixPageQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let host = load_host(&state.pool).await?;
    let genre_enabled = query.genre.as_deref() != Some("off");
    let requested_candidate = parse_mix_candidate(query.candidate.as_deref())?;
    let mut weights = state.mix_weights.clone();
    if !genre_enabled {
        weights.genre = 0.0;
    }
    let candidates = mixes::daily_candidates(
        &state.pool,
        &state.mix_cache,
        host.id,
        &weights,
        genre_enabled,
        false,
    )
    .await
    .map_err(mix_error_response)?;
    render_mixes_page(
        &state,
        host.id,
        &headers,
        genre_enabled,
        candidates,
        requested_candidate,
    )
    .await
}

async fn render_mixes_page(
    state: &AppState,
    user_id: i64,
    headers: &HeaderMap,
    genre_enabled: bool,
    candidates: Vec<mixes::MixCandidate>,
    requested_candidate: Option<MixKind>,
) -> Result<Response, Response> {
    let selected_candidate = selected_mix_candidate(&candidates, requested_candidate);
    let context = format!("mix-candidate:{}", selected_candidate.as_str());
    let return_to = mix_return_path(Some(selected_candidate), genre_enabled);
    let feedback_views = match candidates
        .iter()
        .find(|candidate| candidate.kind == selected_candidate)
    {
        Some(candidate) => {
            load_mix_feedback_views(state, user_id, &candidate.tracks, &context, &return_to).await?
        }
        None => HashMap::new(),
    };
    let template = MixesTemplate {
        htmx: is_htmx(headers),
        candidates,
        selected_candidate,
        genre_enabled,
        feedback_views,
    };
    render_template(&template).map(|html| html.into_response())
}

async fn refresh_mixes(
    State(state): State<Arc<AppState>>,
    Query(query): Query<MixPageQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let host = load_host(&state.pool).await?;
    let genre_enabled = query.genre.as_deref() != Some("off");
    let candidate = parse_mix_candidate(query.candidate.as_deref())?;
    let mut weights = state.mix_weights.clone();
    if !genre_enabled {
        weights.genre = 0.0;
    }
    let candidates = mixes::daily_candidates(
        &state.pool,
        &state.mix_cache,
        host.id,
        &weights,
        genre_enabled,
        true,
    )
    .await
    .map_err(mix_error_response)?;
    if is_htmx(&headers) {
        render_mixes_page(
            &state,
            host.id,
            &headers,
            genre_enabled,
            candidates,
            candidate,
        )
        .await
    } else {
        Ok(Redirect::to(&mix_return_path(candidate, genre_enabled)).into_response())
    }
}

async fn mix_detail_page(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Html<String>, Response> {
    let host = load_host(&state.pool).await?;
    let mix = mixes::load_saved_mix(&state.pool, id, host.id)
        .await
        .map_err(mix_error_response)?
        .ok_or_else(not_found)?;
    let context = format!("saved-mix:{id}");
    let return_to = format!("/mixes/{id}");
    let feedback_views =
        load_mix_feedback_views(&state, host.id, &mix.tracks, &context, &return_to).await?;
    let template = MixDetailTemplate {
        htmx: is_htmx(&headers),
        mix,
        feedback_views,
    };
    render_template(&template)
}

async fn recent_page(
    State(state): State<Arc<AppState>>,
    Query(query): Query<RecentPageQuery>,
    headers: HeaderMap,
) -> Result<Html<String>, Response> {
    let host = load_host(&state.pool).await?;
    let show_sessions = match query.view.as_deref() {
        None | Some("tracks") => false,
        Some("sessions") => true,
        Some(_) => {
            return Err(
                (StatusCode::BAD_REQUEST, "view must be tracks or sessions").into_response()
            );
        }
    };
    let (recent, full_listens, pagination) = if show_sessions {
        let page =
            playback::recent_sessions(&state.pool, host.id, query.limit(), query.cursor.as_deref())
                .await
                .map_err(playback::error_response)?;
        let pagination = recent_pagination(
            page.next_cursor,
            page.limit,
            query.cursor.is_some(),
            show_sessions,
        );
        (page.sessions, Vec::new(), pagination)
    } else {
        let page = playback::recent_full_listens(
            &state.pool,
            host.id,
            query.limit(),
            query.cursor.as_deref(),
        )
        .await
        .map_err(playback::error_response)?;
        let pagination = recent_pagination(
            page.next_cursor,
            page.limit,
            query.cursor.is_some(),
            show_sessions,
        );
        (Vec::new(), page.full_listens, pagination)
    };
    let template = RecentTemplate {
        htmx: is_htmx(&headers),
        recent,
        full_listens,
        show_sessions,
        pagination,
    };
    render_template(&template)
}

async fn import_enrichment(
    State(state): State<Arc<AppState>>,
    Json(request): Json<enrichment::ImportRequest>,
) -> Result<(StatusCode, Json<enrichment::ImportSummary>), Response> {
    let summary = enrichment::import_sidecar(&state.pool, &state.music_dir, request)
        .await
        .map_err(enrichment_error_response)?;
    Ok((StatusCode::CREATED, Json(summary)))
}

fn mix_error_response(error: mixes::MixError) -> Response {
    match error {
        mixes::MixError::Invalid(message) => (StatusCode::BAD_REQUEST, message).into_response(),
        mixes::MixError::NotFound(message) => (StatusCode::NOT_FOUND, message).into_response(),
        mixes::MixError::Internal(error) => internal_error(error, "Mix request failed"),
    }
}

fn enrichment_error_response(error: enrichment::ImportError) -> Response {
    match error {
        enrichment::ImportError::Invalid(message) => {
            (StatusCode::BAD_REQUEST, message).into_response()
        }
        enrichment::ImportError::AlreadyPresent(message) => {
            (StatusCode::CONFLICT, message).into_response()
        }
        enrichment::ImportError::Internal(error) => {
            internal_error(error, "Enrichment import failed")
        }
    }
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

#[cfg(test)]
mod tests {
    use askama::Template;
    use axum::http::StatusCode;

    use super::{
        ArtistCard, ArtistRow, DailyArtistsCache, SearchFormView, SearchTemplate,
        library_artist_preview, mix_return_path, normalize_query, parse_mix_candidate,
        recent_pagination,
    };
    use crate::mixes::MixKind;
    use crate::search;

    fn artists(count: i64) -> Vec<ArtistRow> {
        (1..=count)
            .map(|id| ArtistRow {
                id,
                name: format!("Artist {id}"),
                album_count: 1,
                track_count: 1,
            })
            .collect()
    }

    fn ids(cards: &[ArtistCard]) -> Vec<i64> {
        cards.iter().map(|card| card.id).collect()
    }

    #[test]
    fn daily_artist_cache_does_not_reshuffle_when_library_grows() {
        let cache = DailyArtistsCache::new();
        let first = cache.artists_for_day(&artists(12), 1, "2026-12-25");
        assert_eq!(first.len(), 8);

        let second = cache.artists_for_day(&artists(20), 1, "2026-12-25");
        assert_eq!(ids(&second), ids(&first));

        let next_day = cache.artists_for_day(&artists(20), 1, "2026-12-26");
        assert_eq!(next_day.len(), 8);

        let partial_cache = DailyArtistsCache::new();
        let partial = partial_cache.artists_for_day(&artists(2), 1, "2026-12-25");
        let completed = partial_cache.artists_for_day(&artists(12), 1, "2026-12-25");
        assert_eq!(completed.len(), 8);
        assert_eq!(&ids(&completed)[..2], &ids(&partial)[..]);
    }

    #[test]
    fn daily_artist_cache_recovers_from_empty_and_omits_removed_artists() {
        let cache = DailyArtistsCache::new();
        assert!(cache.artists_for_day(&[], 1, "2026-12-25").is_empty());

        let available = artists(3);
        let first = cache.artists_for_day(&available, 1, "2026-12-25");
        assert_eq!(first.len(), 3, "small Libraries show every Artist");

        let remaining: Vec<ArtistRow> = artists(3)
            .into_iter()
            .filter(|artist| artist.id != first[0].id)
            .collect();
        let second = cache.artists_for_day(&remaining, 1, "2026-12-25");
        assert_eq!(second.len(), 2);
        assert!(!ids(&second).contains(&first[0].id));
    }

    #[test]
    fn library_artist_preview_stops_at_twenty_five_and_preserves_the_total() {
        let mut boundary = artists(25);
        assert_eq!(library_artist_preview(&mut boundary), 25);
        assert_eq!(boundary.len(), 25);

        let mut truncated = artists(26);
        assert_eq!(library_artist_preview(&mut truncated), 26);
        assert_eq!(truncated.len(), 25);

        let mut empty = artists(0);
        assert_eq!(library_artist_preview(&mut empty), 0);
        assert!(empty.is_empty());
    }

    #[test]
    fn search_htmx_fragment_keeps_the_shell_and_player_out_of_the_swap() {
        let fragment = SearchTemplate {
            htmx: true,
            search: SearchFormView::new(
                "/search",
                "",
                "Search Artists, Albums, and Tracks",
                "library-search",
                true,
            ),
            results: search::Results::blank(),
        }
        .render()
        .unwrap();
        assert!(fragment.contains("<main id=\"content\" hx-history-elt>"));
        assert!(fragment.contains("data-search-form"));
        assert!(fragment.contains("data-search-results"));
        assert!(fragment.contains("data-search-region-status"));
        assert!(fragment.contains("data-search-region-error"));
        assert!(fragment.contains("for=\"library-search\""));
        assert!(fragment.contains(">Search Artists, Albums, and Tracks</label>"));
        assert!(!fragment.contains("<!doctype html>"));
        assert!(!fragment.contains("id=\"sidebar\""));
        assert!(!fragment.contains("id=\"player\""));

        let full_page = SearchTemplate {
            htmx: false,
            search: SearchFormView::new(
                "/search",
                "",
                "Search Artists, Albums, and Tracks",
                "library-search",
                true,
            ),
            results: search::Results::blank(),
        }
        .render()
        .unwrap();
        assert!(full_page.contains("<!doctype html>"));
        assert!(full_page.contains("id=\"sidebar\""));
        assert!(full_page.contains("id=\"player\""));
    }

    #[test]
    fn search_query_boundaries_are_trimmed_and_bounded() {
        assert_eq!(
            normalize_query(Some("  Needle  ".to_string())).unwrap(),
            "Needle"
        );
        assert_eq!(normalize_query(Some("   ".to_string())).unwrap(), "");
        assert_eq!(normalize_query(Some("x".repeat(200))).unwrap().len(), 200);
        let response = normalize_query(Some("x".repeat(201))).unwrap_err();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn mix_candidate_selection_and_return_links_are_stable() {
        let selected = match parse_mix_candidate(Some("discovery")) {
            Ok(selected) => selected,
            Err(_) => panic!("known candidate should parse"),
        };
        assert_eq!(selected, Some(MixKind::Discovery));
        assert!(parse_mix_candidate(Some("unknown")).is_err());
        assert_eq!(
            mix_return_path(selected, false),
            "/mixes?candidate=discovery&genre=off#mix-candidate-discovery"
        );
        assert_eq!(mix_return_path(None, true), "/mixes");
        assert_eq!(MixKind::Discovery.anchor_id(), "mix-candidate-discovery");
    }

    #[test]
    fn recent_pagination_preserves_the_selected_view() {
        let tracks = recent_pagination(Some("v1.9".to_string()), 25, true, false);
        assert_eq!(tracks.newest_url.as_deref(), Some("/recent?limit=25"));
        assert_eq!(
            tracks.next_url.as_deref(),
            Some("/recent?limit=25&cursor=v1.9")
        );

        let sessions = recent_pagination(Some("v1.9".to_string()), 100, true, true);
        assert_eq!(
            sessions.newest_url.as_deref(),
            Some("/recent?limit=100&view=sessions")
        );
        assert_eq!(
            sessions.next_url.as_deref(),
            Some("/recent?limit=100&view=sessions&cursor=v1.9")
        );
    }
}
