use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use my_buddy_matt::mixes::{
    DailyGenerationTime, MixCache, MixCandidate, MixTrack, MixWeights, SavedMix, daily_candidates,
    daily_candidates_at, load_saved_mix, save_candidate_for_playback,
};
use my_buddy_matt::musicbrainz::{
    Clock, CurlTransport, MIN_REQUEST_INTERVAL, MusicBrainzError, MusicBrainzService,
    MusicBrainzTransport, SupplementaryEntity, TransportRequest, TransportResponse, USER_AGENT,
};
use my_buddy_matt::playback::{self, FullListenRequest};
use my_buddy_matt::routes::{AppState, DailyArtistsCache};
use my_buddy_matt::{db, library, scan_lifecycle, up_next};
use serde_json::{Value, json};
use sqlx::{Row as _, SqlitePool};
use tempfile::TempDir;

const RELEASE: &str = "11111111-1111-4111-8111-111111111111";
const OTHER_RELEASE: &str = "66666666-6666-4666-8666-666666666666";
const RECORDING: &str = "22222222-2222-4222-8222-222222222222";
const OTHER_RECORDING: &str = "99999999-9999-4999-8999-999999999999";
const RELEASE_TRACK: &str = "33333333-3333-4333-8333-333333333333";
const OTHER_RELEASE_TRACK: &str = "88888888-8888-4888-8888-888888888888";
const ARTIST: &str = "44444444-4444-4444-8444-444444444444";
const OTHER_ARTIST: &str = "55555555-5555-4555-8555-555555555555";
const ISRC: &str = "USRC12345678";
const BARCODE: &str = "123456789012";

type MockHandler = dyn Fn(&TransportRequest) -> Result<TransportResponse, String> + Send + Sync;

struct MockTransport {
    requests: Mutex<Vec<TransportRequest>>,
    handler: Box<MockHandler>,
}
impl MockTransport {
    fn new(
        handler: impl Fn(&TransportRequest) -> Result<TransportResponse, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
            handler: Box::new(handler),
        }
    }
    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
    fn requests(&self) -> Vec<TransportRequest> {
        self.requests.lock().unwrap().clone()
    }
}
impl MusicBrainzTransport for MockTransport {
    fn get(&self, request: TransportRequest) -> Result<TransportResponse, String> {
        self.requests.lock().unwrap().push(request.clone());
        (self.handler)(&request)
    }
}

struct FakeClock(Mutex<DateTime<Utc>>);
impl FakeClock {
    fn new() -> Self {
        Self(Mutex::new(
            DateTime::parse_from_rfc3339("2026-12-26T12:00:00Z")
                .unwrap()
                .with_timezone(&Utc),
        ))
    }
    fn advance(&self, duration: Duration) {
        *self.0.lock().unwrap() += chrono::Duration::from_std(duration).unwrap();
    }
}
impl Clock for FakeClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock().unwrap()
    }
}

fn response(request: &TransportRequest, status: u16, body: String) -> TransportResponse {
    TransportResponse {
        status,
        body: body.into_bytes(),
        final_url: request.url.clone(),
        headers: Vec::new(),
        transport_error: None,
        response_started: true,
    }
}
fn credit(id: &str, name: &str) -> Value {
    json!({"name": name, "joinphrase": "", "artist": {"id": id, "name": name}})
}
#[allow(clippy::too_many_arguments)] // Keep each exact-entity fixture field explicit.
fn release_json(
    release_id: &str,
    track_id: &str,
    recording_id: &str,
    title: &str,
    track_title: &str,
    position: i64,
    duration: i64,
    extra_track: bool,
) -> String {
    let mut tracks = vec![json!({
        "id": track_id, "position": position, "title": track_title, "length": duration,
        "artist-credit": [credit(ARTIST, "Artist")],
        "recording": {"id": recording_id, "title": track_title, "length": duration,
            "isrcs": [ISRC], "artist-credit": [credit(ARTIST, "Artist")]}
    })];
    if extra_track {
        tracks.push(json!({
            "id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa", "position": 2,
            "title": "Extra Remote Track", "length": 1000,
            "artist-credit": [credit(ARTIST, "Artist")],
            "recording": {"id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
                "title": "Extra Remote Track", "length": 1000,
                "artist-credit": [credit(ARTIST, "Artist")]}
        }));
    }
    json!({"id": release_id, "title": title, "barcode": BARCODE,
        "artist-credit": [credit(ARTIST, "Artist")],
        "media": [{"position": 1, "tracks": tracks}]})
    .to_string()
}
fn recording_json(id: &str) -> String {
    json!({"id": id, "title": "Song", "length": 180_000, "isrcs": [ISRC],
        "artist-credit": [credit(ARTIST, "Artist")]})
    .to_string()
}
fn artist_json() -> String {
    json!({"id": ARTIST, "name": "Artist"}).to_string()
}
fn search_json() -> String {
    json!({"releases": [
        {"id": OTHER_RELEASE, "title": "Album", "artist-credit": [credit(ARTIST, "Artist")]},
        {"id": RELEASE, "title": "Album", "artist-credit": [credit(ARTIST, "Artist")]}
    ]})
    .to_string()
}
fn supplementary_json(id: &str) -> String {
    json!({"id": id, "title": "Album", "tags": [{"name": "secret-supplementary-tag", "count": 99}],
        "genres": [{"name": "Secret Supplementary Genre", "count": 88}],
        "ratings": [{"value": 4.73, "votes": 918273}],
        "annotation": "secret supplementary annotation"})
    .to_string()
}

fn core_mock() -> Arc<MockTransport> {
    Arc::new(MockTransport::new(|request| {
        let url = request.url.as_str();
        let supplementary = url.contains("inc=tags");
        if url.contains(&format!("/release/{RELEASE}")) {
            Ok(response(
                request,
                200,
                if supplementary {
                    supplementary_json(RELEASE)
                } else {
                    release_json(
                        RELEASE,
                        RELEASE_TRACK,
                        RECORDING,
                        "Album",
                        "Song",
                        1,
                        180_000,
                        false,
                    )
                },
            ))
        } else if url.contains(&format!("/release/{OTHER_RELEASE}")) {
            Ok(response(
                request,
                200,
                if supplementary {
                    supplementary_json(OTHER_RELEASE)
                } else {
                    release_json(
                        OTHER_RELEASE,
                        OTHER_RELEASE_TRACK,
                        OTHER_RECORDING,
                        "Album",
                        "Song",
                        1,
                        180_000,
                        false,
                    )
                },
            ))
        } else if url.contains(&format!("/recording/{RECORDING}")) {
            Ok(response(
                request,
                200,
                if supplementary {
                    supplementary_json(RECORDING)
                } else {
                    recording_json(RECORDING)
                },
            ))
        } else if url.contains(&format!("/recording/{OTHER_RECORDING}")) {
            Ok(response(
                request,
                200,
                if supplementary {
                    supplementary_json(OTHER_RECORDING)
                } else {
                    recording_json(OTHER_RECORDING)
                },
            ))
        } else if url.contains(&format!("/artist/{ARTIST}")) {
            Ok(response(
                request,
                200,
                if supplementary {
                    supplementary_json(ARTIST)
                } else {
                    artist_json()
                },
            ))
        } else if url.contains("/release?query=") {
            Ok(response(request, 200, search_json()))
        } else {
            Ok(response(request, 404, "{\"error\":\"not found\"}".into()))
        }
    }))
}

async fn table_snapshot(pool: &SqlitePool, table: &str) -> Value {
    let info = sqlx::query(&format!("PRAGMA table_info(\"{table}\")"))
        .fetch_all(pool)
        .await
        .unwrap();
    let columns: Vec<String> = info
        .iter()
        .map(|row| row.try_get::<String, _>("name").unwrap())
        .collect();
    let projection = columns
        .iter()
        .map(|column| format!("quote(\"{column}\")"))
        .collect::<Vec<_>>()
        .join(", ");
    let rows = sqlx::query(&format!(
        "SELECT {projection} FROM \"{table}\" ORDER BY rowid"
    ))
    .fetch_all(pool)
    .await
    .unwrap();
    let values: Vec<Vec<Option<String>>> = rows
        .iter()
        .map(|row| {
            (0..columns.len())
                .map(|index| row.try_get::<Option<String>, _>(index).unwrap())
                .collect()
        })
        .collect();
    json!(values)
}

struct PilotFixture {
    _temp: TempDir,
    pool: SqlitePool,
    music_dir: std::path::PathBuf,
    host_id: i64,
    album_id: i64,
    track_id: i64,
    media_file_id: i64,
}

impl PilotFixture {
    async fn new(with_declarations: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let music_dir = temp.path().join("music");
        let data_dir = temp.path().join("data");
        std::fs::create_dir_all(&music_dir).unwrap();
        let pool = db::open(&data_dir).await.unwrap();
        let host_id = sqlx::query_scalar("SELECT id FROM users WHERE role = 'host'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let artist_id = sqlx::query("INSERT INTO artists (name) VALUES ('Artist')")
            .execute(&pool)
            .await
            .unwrap()
            .last_insert_rowid();
        let album_id =
            sqlx::query("INSERT INTO albums (title, album_artist_id) VALUES ('Album', ?)")
                .bind(artist_id)
                .execute(&pool)
                .await
                .unwrap()
                .last_insert_rowid();
        let track_id = sqlx::query(
            "INSERT INTO tracks (preferred_media_file_id, normalized_identity_key, \
            title, album_id, disc_number, track_number, year, genre, duration_ms) \
            VALUES (NULL, 'v1|test-identity', 'Song', ?, 1, 1, 2024, 'Local Genre', 180000)",
        )
        .bind(album_id)
        .execute(&pool)
        .await
        .unwrap()
        .last_insert_rowid();
        let media_file_id = sqlx::query("INSERT INTO media_files (track_id, path, identity_diagnostic, \
            file_size, modified_ns, fidelity_rank, genres_version, identifier_version, content_sha256) \
            VALUES (?, 'song.flac', NULL, 1234, 5678, 1, 1, 1, 'abc123')")
            .bind(track_id).execute(&pool).await.unwrap().last_insert_rowid();
        sqlx::query("UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?")
            .bind(media_file_id)
            .bind(track_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, 0)")
            .bind(track_id)
            .bind(artist_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO media_file_genres (media_file_id, position, raw_value, normalized_value, source) \
            VALUES (?, 0, 'Local Genre', 'local genre', 'embedded-tag')")
            .bind(media_file_id).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO track_genres (track_id, normalized_value, source) VALUES (?, 'local genre', 'embedded-tag')")
            .bind(track_id).execute(&pool).await.unwrap();
        let fixture = Self {
            _temp: temp,
            pool,
            music_dir,
            host_id,
            album_id,
            track_id,
            media_file_id,
        };
        if with_declarations {
            fixture
                .add_default_observations(fixture.media_file_id)
                .await;
        }
        fixture
    }

    async fn add_default_observations(&self, media_file_id: i64) {
        for (order, kind, value) in [
            (0, "release", RELEASE),
            (1, "release_track", RELEASE_TRACK),
            (2, "recording", RECORDING),
            (3, "artist", ARTIST),
            (4, "release_artist", ARTIST),
            (5, "isrc", ISRC),
            (6, "barcode", BARCODE),
        ] {
            self.add_observation(media_file_id, order, kind, value, true)
                .await;
        }
    }

    async fn add_observation(
        &self,
        media_file_id: i64,
        order: i64,
        kind: &str,
        value: &str,
        valid: bool,
    ) {
        sqlx::query("INSERT INTO media_file_identifier_observations \
            (media_file_id, value_order, tag_format, namespace, key, value, value_hex, identifier_kind, \
             is_valid, validation_error, file_size, modified_ns, content_sha256, scanned_at) \
            VALUES (?, ?, 'VorbisComments', 'VorbisComments', ?, ?, ?, ?, ?, ?, 1234, 5678, 'abc123', \
                    '2026-12-26T11:00:00.000Z')")
            .bind(media_file_id).bind(order).bind(kind.to_ascii_uppercase()).bind(value)
            .bind(value.as_bytes().iter().map(|byte| format!("{byte:02x}")).collect::<String>())
            .bind(kind).bind(valid).bind((!valid).then_some("malformed test identifier"))
            .execute(&self.pool).await.unwrap();
    }

    async fn add_second_album(&self) -> (i64, i64, i64) {
        let artist_id = sqlx::query("INSERT INTO artists (name) VALUES ('Second Artist')")
            .execute(&self.pool)
            .await
            .unwrap()
            .last_insert_rowid();
        let album_id =
            sqlx::query("INSERT INTO albums (title, album_artist_id) VALUES ('Second Album', ?)")
                .bind(artist_id)
                .execute(&self.pool)
                .await
                .unwrap()
                .last_insert_rowid();
        let track_id = sqlx::query(
            "INSERT INTO tracks (preferred_media_file_id, normalized_identity_key, \
            title, album_id, disc_number, track_number, duration_ms) \
            VALUES (NULL, 'v1|second-identity', 'Second Song', ?, 1, 1, 200000)",
        )
        .bind(album_id)
        .execute(&self.pool)
        .await
        .unwrap()
        .last_insert_rowid();
        let media_file_id = sqlx::query("INSERT INTO media_files (track_id, path, file_size, modified_ns, \
            fidelity_rank, genres_version, identifier_version) VALUES (?, 'second.flac', 1, 1, 1, 1, 1)")
            .bind(track_id).execute(&self.pool).await.unwrap().last_insert_rowid();
        sqlx::query("UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?")
            .bind(media_file_id)
            .bind(track_id)
            .execute(&self.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, 0)")
            .bind(track_id)
            .bind(artist_id)
            .execute(&self.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO track_genres (track_id, normalized_value, source) VALUES (?, 'second genre', 'embedded-tag')")
            .bind(track_id).execute(&self.pool).await.unwrap();
        (album_id, track_id, media_file_id)
    }

    async fn add_track_to_album(&self, title: &str, position: i64, duration_ms: i64) -> i64 {
        let artist_id =
            sqlx::query_scalar::<_, i64>("SELECT album_artist_id FROM albums WHERE id = ?")
                .bind(self.album_id)
                .fetch_one(&self.pool)
                .await
                .unwrap();
        let track_id = sqlx::query(
            "INSERT INTO tracks (preferred_media_file_id, normalized_identity_key, title, album_id, \
             disc_number, track_number, duration_ms) VALUES (NULL, ?, ?, ?, 1, ?, ?)",
        )
        .bind(format!("v1|{title}"))
        .bind(title)
        .bind(self.album_id)
        .bind(position)
        .bind(duration_ms)
        .execute(&self.pool)
        .await
        .unwrap()
        .last_insert_rowid();
        let media_file_id = sqlx::query(
            "INSERT INTO media_files (track_id, path, file_size, modified_ns, fidelity_rank, \
             genres_version, identifier_version) VALUES (?, ?, 1, 1, 1, 1, 1)",
        )
        .bind(track_id)
        .bind(format!("{title}.flac"))
        .execute(&self.pool)
        .await
        .unwrap()
        .last_insert_rowid();
        sqlx::query("UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?")
            .bind(media_file_id)
            .bind(track_id)
            .execute(&self.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, 0)")
            .bind(track_id)
            .bind(artist_id)
            .execute(&self.pool)
            .await
            .unwrap();
        track_id
    }

    async fn seed_mix_play(&self) -> i64 {
        let cache = MixCache::new();
        let candidates = daily_candidates(
            &self.pool,
            &cache,
            self.host_id,
            &MixWeights::default(),
            true,
            false,
        )
        .await
        .unwrap();
        let candidate = candidates
            .iter()
            .find(|candidate| {
                candidate
                    .tracks
                    .iter()
                    .any(|track| track.id == self.track_id)
            })
            .expect("a playable candidate contains the fixture Track");
        let saved = save_candidate_for_playback(
            &self.pool,
            &cache,
            self.host_id,
            &candidate.generation_key,
            self.track_id,
        )
        .await
        .unwrap();
        let request: FullListenRequest = serde_json::from_value(json!({
            "session": {"selection": {"kind": "mix", "id": saved.mix_id},
                "starting_track_id": self.track_id, "starting_track_playback_id": "mix-starting-playback",
                "started_at": "2026-12-26T10:00:00Z"},
            "track_id": self.track_id, "duration_ms": 180_000, "listened_ms": 90_000,
            "position_ms": 90_000, "crossed_at": "2026-12-26T10:01:30Z"
        })).unwrap();
        playback::record_full_listen(
            &self.pool,
            self.host_id,
            "mix-session-1",
            "mix-starting-playback",
            request,
        )
        .await
        .unwrap();
        saved.mix_id
    }

    async fn product_snapshot(&self) -> Value {
        let mut snapshot = serde_json::Map::new();
        for table in [
            "users",
            "artists",
            "albums",
            "tracks",
            "track_artists",
            "media_files",
            "media_file_genres",
            "track_genres",
            "track_enrichment",
            "playback_sessions",
            "track_full_listens",
            "mixes",
            "mix_tracks",
        ] {
            snapshot.insert(table.into(), table_snapshot(&self.pool, table).await);
        }
        let mix_play_ownership =
            sqlx::query_as::<_, (i64, i64, String, i64, Option<i64>, i64, i64)>(
                "SELECT fl.id, fl.user_id, fl.session_id, fl.track_id, ps.selected_mix_id, \
                    mt.mix_id, mt.position \
             FROM track_full_listens fl \
             JOIN playback_sessions ps ON ps.user_id = fl.user_id AND ps.id = fl.session_id \
             JOIN mix_tracks mt ON mt.mix_id = ps.selected_mix_id AND mt.track_id = fl.track_id \
             ORDER BY fl.id, mt.position",
            )
            .fetch_all(&self.pool)
            .await
            .unwrap();
        snapshot.insert("mix_play_ownership".into(), json!(mix_play_ownership));
        Value::Object(snapshot)
    }

    fn service(
        &self,
        transport: Arc<dyn MusicBrainzTransport>,
        clock: Arc<FakeClock>,
        interval: Duration,
    ) -> MusicBrainzService {
        MusicBrainzService::with_options(
            self.pool.clone(),
            transport,
            clock,
            "https://musicbrainz.test/ws/2".into(),
            USER_AGENT.into(),
            interval,
        )
    }
}

struct RunningApp {
    address: std::net::SocketAddr,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for RunningApp {
    fn drop(&mut self) {
        self.task.abort()
    }
}

async fn start_app(fixture: &PilotFixture, service: MusicBrainzService) -> RunningApp {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let state = Arc::new(AppState {
        pool: fixture.pool.clone(),
        music_dir: fixture.music_dir.clone(),
        scan_scheduler: scan_lifecycle::ScanScheduler::new(
            fixture.pool.clone(),
            fixture.music_dir.clone(),
            library::ScanOptions {
                batch_size: 25,
                batch_delay: Duration::ZERO,
                test_gate_dir: None,
            },
            up_next::UpNextOptions::default(),
            MixWeights::default(),
            Arc::new(library::ScanCoordinator::new(false)),
            scan_lifecycle::ScanSchedule::default(),
        ),
        mix_cache: Arc::new(MixCache::new()),
        daily_artists_cache: Arc::new(DailyArtistsCache::new()),
        mix_weights: MixWeights::default(),
        musicbrainz: Arc::new(service),
        expected_authorities: Arc::from(vec![
            address.to_string(),
            format!("localhost:{}", address.port()),
        ]),
    });
    let task = tokio::spawn(async move {
        axum::serve(listener, my_buddy_matt::routes::router(state))
            .await
            .unwrap();
    });
    RunningApp { address, task }
}

struct TestResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}
impl TestResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}
fn http_request(
    app: &RunningApp,
    method: &str,
    path: &str,
    content_type: Option<&str>,
    body: Option<&str>,
    extra_headers: &[(&str, &str)],
) -> TestResponse {
    let mut stream = TcpStream::connect(app.address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let host_header = extra_headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("host"))
        .map(|(_, value)| (*value).to_string())
        .unwrap_or_else(|| app.address.to_string());
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\n"
    )
    .unwrap();
    if let Some(content_type) = content_type {
        write!(stream, "Content-Type: {content_type}\r\n").unwrap();
    }
    for (name, value) in extra_headers {
        if !name.eq_ignore_ascii_case("host") {
            write!(stream, "{name}: {value}\r\n").unwrap();
        }
    }
    if let Some(body) = body {
        write!(stream, "Content-Length: {}\r\n", body.len()).unwrap();
    }
    write!(stream, "\r\n").unwrap();
    if let Some(body) = body {
        stream.write_all(body.as_bytes()).unwrap();
    }
    stream.flush().unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).unwrap();
    let separator = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap();
    let head = String::from_utf8_lossy(&raw[..separator]);
    let body = String::from_utf8_lossy(&raw[separator + 4..]).into_owned();
    let mut lines = head.lines();
    let status = lines
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|line| {
            line.split_once(':')
                .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        })
        .collect();
    TestResponse {
        status,
        headers,
        body,
    }
}
fn get(app: &RunningApp, path: &str) -> TestResponse {
    http_request(app, "GET", path, None, None, &[])
}
fn post_form(app: &RunningApp, path: &str, body: &str) -> TestResponse {
    post_form_inner(app, path, body, false)
}
fn post_form_htmx(app: &RunningApp, path: &str, body: &str) -> TestResponse {
    post_form_inner(app, path, body, true)
}
fn post_form_inner(app: &RunningApp, path: &str, body: &str, htmx: bool) -> TestResponse {
    let origin = format!("http://{}", app.address);
    let mut headers = vec![
        ("Origin", origin.as_str()),
        ("Sec-Fetch-Site", "same-origin"),
    ];
    if htmx {
        headers.push(("HX-Request", "true"));
    }
    http_request(
        app,
        "POST",
        path,
        Some("application/x-www-form-urlencoded"),
        Some(body),
        &headers,
    )
}
fn post_json(app: &RunningApp, path: &str, body: &str) -> TestResponse {
    http_request(app, "POST", path, Some("application/json"), Some(body), &[])
}

fn track_snapshot(tracks: &[MixTrack]) -> Value {
    Value::Array(
        tracks
            .iter()
            .map(|track| {
                json!({
                    "id": track.id,
                    "title": track.title,
                    "artist_names": track.artist_names,
                    "album_id": track.album_id,
                    "album_title": track.album_title,
                    "duration_ms": track.duration_ms,
                    "duration_display": track.duration_display,
                    "genres_display": track.genres_display,
                    "bpm_display": track.bpm_display,
                    "key_display": track.key_display,
                    "energy_display": track.energy_display,
                    "lufs_display": track.lufs_display,
                    "score": track.score,
                    "score_display": track.score_display,
                    "track_url": track.track_url,
                })
            })
            .collect(),
    )
}

fn candidate_snapshot(candidates: &[MixCandidate]) -> Value {
    Value::Array(
        candidates
            .iter()
            .map(|candidate| {
                let mut inputs: Value =
                    serde_json::from_str(&candidate.selection_inputs_json).unwrap();
                inputs.as_object_mut().unwrap().remove("generated_at");
                json!({
                    "kind": candidate.kind.as_str(),
                    "kind_label": candidate.kind_label,
                    "description": candidate.description,
                    "theme": candidate.theme,
                    "day": candidate.day,
                    "tracks": track_snapshot(&candidate.tracks),
                    "selection_inputs": inputs,
                    "weights": serde_json::from_str::<Value>(&candidate.weights_json).unwrap(),
                })
            })
            .collect(),
    )
}

fn saved_snapshot(mix: &SavedMix) -> Value {
    json!({
        "id": mix.id,
        "generation_key": mix.generation_key,
        "kind_label": mix.kind_label,
        "theme": mix.theme,
        "created_at": mix.created_at,
        "selection_inputs": serde_json::from_str::<Value>(&mix.selection_inputs_json).unwrap(),
        "weights": serde_json::from_str::<Value>(&mix.weights_json).unwrap(),
        "mix_play_count": mix.mix_play_count,
        "tracks": track_snapshot(&mix.tracks),
    })
}

async fn stored_mix_snapshot(pool: &SqlitePool, mix_id: i64) -> Value {
    let mix = sqlx::query_as::<_, (String, String, String)>(
        "SELECT selection_inputs_json, weights_json, created_at FROM mixes WHERE id = ?",
    )
    .bind(mix_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let tracks = sqlx::query_as::<
        _,
        (
            i64,
            i64,
            f64,
            String,
            String,
            String,
            String,
            Option<f64>,
            Option<String>,
            Option<f64>,
            Option<f64>,
            i64,
        ),
    >(
        "SELECT position, track_id, score, snapshot_title, snapshot_artist_names, \
                snapshot_album_title, snapshot_genres_display, snapshot_bpm, snapshot_musical_key, \
                snapshot_energy, snapshot_lufs, snapshot_duration_ms \
         FROM mix_tracks WHERE mix_id = ? ORDER BY position",
    )
    .bind(mix_id)
    .fetch_all(pool)
    .await
    .unwrap();
    json!({"mix": mix, "tracks": tracks})
}

#[tokio::test]
async fn exact_verification_is_complete_cached_offline_and_preserves_history() {
    let fixture = PilotFixture::new(true).await;
    let mix_id = fixture.seed_mix_play().await;
    let before = fixture.product_snapshot().await;
    assert_eq!(
        before["mix_play_ownership"].as_array().map(Vec::len),
        Some(1),
        "zero-change proof must contain a real context-scoped Mix Play"
    );
    assert_eq!(before["mix_play_ownership"][0][5], json!(mix_id));
    let transport = core_mock();
    let service = fixture.service(
        transport.clone(),
        Arc::new(FakeClock::new()),
        Duration::ZERO,
    );
    let verified = service
        .verify(fixture.album_id, fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(verified.state, "confirmed", "{:?}", verified.evidence);
    assert_eq!(verified.tracks[0].state, "confirmed");
    assert!(
        verified
            .core_fields
            .iter()
            .any(|field| field.label == "title" && field.value == "Album")
    );
    assert_eq!(transport.count(), 3, "Release, Recording, Artist");
    assert!(
        transport
            .requests()
            .iter()
            .all(|request| request.user_agent == USER_AGENT)
    );
    assert_eq!(fixture.product_snapshot().await, before);
    let baseline = service
        .baseline(fixture.album_id, fixture.host_id)
        .await
        .unwrap();
    assert_eq!(baseline.advisory_state, "declared");
    assert_eq!(baseline.full_listen_count, 1);
    assert_eq!(
        baseline.playback_session_count, 1,
        "count actual stored Session rows"
    );
    assert_eq!(baseline.mix_play_count, 1);
    assert_eq!(baseline.verification.unwrap().state, "confirmed");
    let offline = service
        .verify(fixture.album_id, fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(offline.state, "confirmed");
    assert_eq!(transport.count(), 3, "linked raw versions work offline");
    assert_eq!(fixture.product_snapshot().await, before);
}

#[tokio::test]
async fn extra_remote_tracks_prevent_incomplete_release_confirmation() {
    let fixture = PilotFixture::new(true).await;
    let transport = Arc::new(MockTransport::new(|request| {
        let url = request.url.as_str();
        if url.contains(&format!("/release/{RELEASE}")) {
            Ok(response(
                request,
                200,
                release_json(
                    RELEASE,
                    RELEASE_TRACK,
                    RECORDING,
                    "Album",
                    "Song",
                    1,
                    180_000,
                    true,
                ),
            ))
        } else if url.contains(&format!("/recording/{RECORDING}")) {
            Ok(response(request, 200, recording_json(RECORDING)))
        } else if url.contains(&format!("/artist/{ARTIST}")) {
            Ok(response(request, 200, artist_json()))
        } else {
            Ok(response(request, 404, "{}".into()))
        }
    }));
    let service = fixture.service(transport, Arc::new(FakeClock::new()), Duration::ZERO);
    let verified = service
        .verify(fixture.album_id, fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(verified.state, "conflict");
    assert!(
        verified
            .evidence
            .iter()
            .any(|issue| issue.contains("Track count mismatch"))
    );
    assert!(
        verified
            .evidence
            .iter()
            .any(|issue| issue.contains("no one-to-one local Track mapping"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conflicting_and_malformed_declarations_stay_offline_and_visible() {
    let fixture = PilotFixture::new(true).await;
    fixture
        .add_observation(fixture.media_file_id, 7, "release", OTHER_RELEASE, true)
        .await;
    fixture
        .add_observation(fixture.media_file_id, 8, "recording", "not-a-uuid", false)
        .await;
    let before = fixture.product_snapshot().await;
    let transport = core_mock();
    let service = fixture.service(
        transport.clone(),
        Arc::new(FakeClock::new()),
        Duration::ZERO,
    );
    let baseline = service
        .baseline(fixture.album_id, fixture.host_id)
        .await
        .unwrap();
    assert!(
        baseline
            .conflicts
            .iter()
            .any(|conflict| conflict.contains("conflicting Release MBIDs"))
    );
    assert!(
        baseline
            .conflicts
            .iter()
            .any(|conflict| conflict.contains("malformed"))
    );
    assert_eq!(baseline.malformed_identifier_count, 1);
    assert_eq!(transport.count(), 0);
    let app = start_app(&fixture, service.clone()).await;
    let api = get(
        &app,
        &format!("/api/musicbrainz/albums/{}/baseline", fixture.album_id),
    );
    assert_eq!(api.status, 200);
    let api_json: Value = serde_json::from_str(&api.body).unwrap();
    assert!(
        api_json["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|conflict| conflict
                .as_str()
                .unwrap()
                .contains("conflicting Release MBIDs"))
    );
    let page = get(&app, &format!("/albums/{}/musicbrainz", fixture.album_id));
    assert_eq!(page.status, 200);
    assert!(page.body.contains("class=\"conflicts\""));
    assert!(page.body.contains("Conflicts requiring User review"));
    assert!(page.body.contains(OTHER_RELEASE));
    let verified = service
        .verify(fixture.album_id, fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(verified.state, "conflict");
    assert_eq!(
        transport.count(),
        0,
        "conflicting Releases are never auto-picked"
    );
    assert_eq!(fixture.product_snapshot().await, before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_candidates_require_membership_explicit_choice_and_exclusive_confirmation() {
    let fixture = PilotFixture::new(false).await;
    let (second_album, _, _) = fixture.add_second_album().await;
    let before = fixture.product_snapshot().await;
    let transport = core_mock();
    let service = fixture.service(
        transport.clone(),
        Arc::new(FakeClock::new()),
        Duration::ZERO,
    );
    let app = start_app(&fixture, service.clone()).await;
    for path in [
        "/credits".to_string(),
        "/mixes".to_string(),
        format!("/albums/{}/musicbrainz", fixture.album_id),
        format!("/api/musicbrainz/albums/{}/baseline", fixture.album_id),
    ] {
        assert_eq!(get(&app, &path).status, 200, "{path}");
    }
    assert_eq!(transport.count(), 0, "GET and Mixes never call MusicBrainz");
    let library = get(&app, "/library");
    assert!(library.body.contains("href=\"/host-tools\""));
    let host_tools = get(&app, "/host-tools");
    assert_eq!(host_tools.status, 200);
    assert!(host_tools.body.contains("href=\"/credits\""));
    assert!(host_tools.body.contains("href=\"/metadata\""));
    let pilot = get(&app, &format!("/albums/{}/musicbrainz", fixture.album_id));
    assert!(
        pilot
            .body
            .contains("refresh current verification's core responses")
    );

    let search = post_form_htmx(
        &app,
        &format!("/albums/{}/musicbrainz/search", fixture.album_id),
        "query=Album",
    );
    assert_eq!(search.status, 200, "{}", search.body);
    assert_eq!(transport.count(), 1);
    let candidates = service.candidates(fixture.album_id).await.unwrap();
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].position, 1, "positions are one-based");
    assert_eq!(candidates[1].position, 2);
    assert!(
        candidates
            .iter()
            .all(|candidate| candidate.state == "candidate")
    );
    assert!(
        service
            .baseline(fixture.album_id, fixture.host_id)
            .await
            .unwrap()
            .verification
            .is_none()
    );
    assert!(service.candidates(second_album).await.unwrap().is_empty());

    let unknown = post_form(
        &app,
        &format!("/albums/{}/musicbrainz/confirm", fixture.album_id),
        &format!("release_mbid={OTHER_ARTIST}"),
    );
    assert_eq!(
        unknown.status, 404,
        "non-member MBID cannot initiate confirmation"
    );
    assert_eq!(transport.count(), 1, "unknown candidate caused no lookup");

    let first = post_form(
        &app,
        &format!("/albums/{}/musicbrainz/confirm", fixture.album_id),
        &format!("release_mbid={OTHER_RELEASE}"),
    );
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(
        service.candidates(fixture.album_id).await.unwrap()[0].state,
        "confirmed"
    );
    let second = post_form(
        &app,
        &format!("/albums/{}/musicbrainz/confirm", fixture.album_id),
        &format!("release_mbid={RELEASE}"),
    );
    assert_eq!(second.status, 200, "{}", second.body);
    let candidates = service.candidates(fixture.album_id).await.unwrap();
    assert_eq!(
        candidates[0].state, "candidate",
        "previous confirmation is demoted"
    );
    assert_eq!(candidates[1].state, "confirmed");
    assert_eq!(
        candidates
            .iter()
            .filter(|candidate| candidate.state == "confirmed")
            .count(),
        1
    );

    let rejected = post_form(
        &app,
        &format!(
            "/albums/{}/musicbrainz/candidates/{OTHER_RELEASE}/reject",
            fixture.album_id
        ),
        "",
    );
    assert_eq!(rejected.status, 303);
    let current = service
        .baseline(fixture.album_id, fixture.host_id)
        .await
        .unwrap()
        .verification
        .unwrap();
    assert_eq!(current.release_mbid, RELEASE);
    assert_eq!(
        current.state, "confirmed",
        "rejecting another candidate preserves current snapshot"
    );
    assert_eq!(current.tracks.len(), 1);
    let raw_albums: Vec<i64> =
        sqlx::query_scalar("SELECT DISTINCT album_id FROM musicbrainz_album_raw_responses")
            .fetch_all(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(raw_albums, vec![fixture.album_id], "one-Album scope");
    assert_eq!(fixture.product_snapshot().await, before);
}

#[tokio::test]
async fn shared_cache_refresh_and_purge_are_isolated_by_album_version_links() {
    let fixture = PilotFixture::new(false).await;
    let (second_album, _, _) = fixture.add_second_album().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let transport = {
        let calls = calls.clone();
        Arc::new(MockTransport::new(move |request| {
            let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(response(request, 200, format!("raw-version-{call}")))
        }))
    };
    let clock = Arc::new(FakeClock::new());
    let service = fixture.service(transport, clock.clone(), Duration::ZERO);
    let first = service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await
        .unwrap();
    assert_eq!(first.version, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let shared = service
        .cache_supplementary(
            second_album,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await
        .unwrap();
    assert_eq!(shared.version, 1, "second Album links the existing version");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    clock.advance(Duration::from_secs(60));
    let refreshed = service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            true,
        )
        .await
        .unwrap();
    assert_eq!(refreshed.version, 2, "refresh creates a new version");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let second_attributions = service.attributions(second_album).await.unwrap();
    assert_eq!(second_attributions.len(), 1);
    assert_eq!(
        second_attributions[0].version, 1,
        "other Album keeps its exact old version"
    );
    let second_body = sqlx::query_scalar::<_, Vec<u8>>(
        "SELECT r.raw_body FROM musicbrainz_raw_responses r \
        JOIN musicbrainz_album_raw_responses ar ON ar.provider = r.provider \
          AND ar.entity_type = r.entity_type AND ar.mbid = r.mbid \
          AND ar.request_variant = r.request_variant AND ar.version = r.version \
        WHERE ar.album_id = ?",
    )
    .bind(second_album)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(String::from_utf8(second_body).unwrap(), "raw-version-1");
    let second_offline = service
        .cache_supplementary(
            second_album,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await
        .unwrap();
    assert_eq!(
        second_offline.version, 1,
        "linked old version wins over newer global version"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let first_offline = service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await
        .unwrap();
    assert_eq!(first_offline.version, 2);

    service.purge(fixture.album_id).await.unwrap();
    assert_eq!(
        service.attributions(second_album).await.unwrap().len(),
        1,
        "first Album purge does not remove second Album attribution"
    );
    let remaining = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM musicbrainz_raw_responses")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(remaining, 1, "only the still-linked version survives");
    service.purge(second_album).await.unwrap();
    let remaining = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM musicbrainz_raw_responses")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(remaining, 0);
}

#[tokio::test]
async fn cached_transient_is_linked_to_every_requesting_album() {
    let fixture = PilotFixture::new(false).await;
    let (second_album, _, _) = fixture.add_second_album().await;
    let transport = Arc::new(MockTransport::new(|request| {
        let mut response = response(request, 429, "slow down".into());
        response.headers.push(("Retry-After".into(), "2".into()));
        Ok(response)
    }));
    let service = fixture.service(
        transport.clone(),
        Arc::new(FakeClock::new()),
        Duration::ZERO,
    );
    let first = service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Artist,
            ARTIST,
            false,
        )
        .await;
    assert!(matches!(first, Err(MusicBrainzError::Transient { .. })));
    assert_eq!(transport.count(), 2, "initial explicit run retries once");
    let second = service
        .cache_supplementary(
            second_album,
            fixture.host_id,
            SupplementaryEntity::Artist,
            ARTIST,
            false,
        )
        .await;
    assert!(matches!(second, Err(MusicBrainzError::Transient { .. })));
    assert_eq!(
        transport.count(),
        2,
        "cached Retry-After prevents another call"
    );
    let links = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(DISTINCT album_id) \
        FROM musicbrainz_album_raw_responses WHERE request_variant = 'artist-supplementary-v1'",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(links, 2, "transient cache hit is linked before returning");
    assert_eq!(service.attributions(second_album).await.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_throttles_retries_and_never_turns_transient_into_not_found() {
    let fixture = PilotFixture::new(true).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let starts = Arc::new(Mutex::new(Vec::<Instant>::new()));
    let transport = {
        let calls = calls.clone();
        let starts = starts.clone();
        Arc::new(MockTransport::new(move |request| {
            starts.lock().unwrap().push(Instant::now());
            let call = calls.fetch_add(1, Ordering::SeqCst);
            if request.url.contains(&format!("/artist/{ARTIST}")) {
                let mut response = response(request, 429, "slow down".into());
                response.headers.push(("Retry-After".into(), "2".into()));
                return Ok(response);
            }
            if call == 0 {
                let mut response = response(request, 503, "try again".into());
                response.headers.push(("Retry-After".into(), "0".into()));
                Ok(response)
            } else {
                Ok(response(request, 200, supplementary_json(RELEASE)))
            }
        }))
    };
    let clock = Arc::new(FakeClock::new());
    let service = fixture.service(transport.clone(), clock.clone(), Duration::from_millis(40));
    let app = start_app(&fixture, service).await;
    let path = format!("/albums/{}/musicbrainz/supplementary", fixture.album_id);
    let retried = post_form(&app, &path, &format!("entity_type=release&mbid={RELEASE}"));
    assert_eq!(retried.status, 200, "{}", retried.body);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let transient = post_form(&app, &path, &format!("entity_type=artist&mbid={ARTIST}"));
    assert_eq!(transient.status, 503, "{}", transient.body);
    assert_eq!(transient.header("retry-after"), Some("2"));
    let before_cached = calls.load(Ordering::SeqCst);
    clock.advance(Duration::from_millis(100));
    let cached = post_form(&app, &path, &format!("entity_type=artist&mbid={ARTIST}"));
    assert_eq!(cached.status, 503);
    assert_eq!(
        cached.header("retry-after"),
        Some("2"),
        "1.9 seconds rounds up, never down"
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        before_cached,
        "early retry honors cached Retry-After"
    );
    let kinds: Vec<String> =
        sqlx::query_scalar("SELECT response_kind FROM musicbrainz_raw_responses ORDER BY version")
            .fetch_all(&fixture.pool)
            .await
            .unwrap();
    assert!(kinds.contains(&"success".to_string()));
    assert!(kinds.contains(&"transient".to_string()));
    assert!(!kinds.contains(&"not_found".to_string()));
    let starts = starts.lock().unwrap();
    assert!(
        starts
            .windows(2)
            .all(|pair| pair[1].duration_since(pair[0]) >= Duration::from_millis(35))
    );
    assert!(starts[3].duration_since(starts[2]) >= Duration::from_millis(1_900));
    assert!(
        transport
            .requests()
            .iter()
            .all(|request| request.user_agent == USER_AGENT)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn http_definitive_negative_expires_after_24_hours() {
    let fixture = PilotFixture::new(true).await;
    let transport = Arc::new(MockTransport::new(|request| {
        Ok(response(request, 404, "{}".into()))
    }));
    let clock = Arc::new(FakeClock::new());
    let service = fixture.service(transport.clone(), clock.clone(), Duration::ZERO);
    let app = start_app(&fixture, service).await;
    let path = format!("/albums/{}/musicbrainz/verify", fixture.album_id);
    let form = format!("release_mbid={RELEASE}");
    assert_eq!(post_form(&app, &path, &form).status, 200);
    assert_eq!(transport.count(), 1);
    assert_eq!(post_form(&app, &path, &form).status, 200);
    assert_eq!(transport.count(), 1);
    clock.advance(Duration::from_secs(23 * 60 * 60 + 59 * 60));
    assert_eq!(post_form(&app, &path, &form).status, 200);
    assert_eq!(transport.count(), 1);
    clock.advance(Duration::from_secs(60));
    assert_eq!(post_form(&app, &path, &form).status, 200);
    assert_eq!(
        transport.count(),
        2,
        "expired negative fetches a new version"
    );
    let versions = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM musicbrainz_raw_responses \
        WHERE response_kind = 'not_found'",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(versions, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn variants_refresh_purge_credits_and_supplementary_non_use_are_enforced() {
    let fixture = PilotFixture::new(true).await;
    fixture.add_second_album().await;
    let before_product = fixture.product_snapshot().await;
    let transport = core_mock();
    let clock = Arc::new(FakeClock::new());
    let service = fixture.service(transport.clone(), clock.clone(), Duration::ZERO);
    let app = start_app(&fixture, service.clone()).await;
    let recommendation_body = json!({
        "selection": {"kind": "track", "id": fixture.track_id},
        "current_track_id": fixture.track_id, "exclude_track_ids": [], "limit": null
    })
    .to_string();
    let before_response = post_json(&app, "/api/recommendations/local", &recommendation_body);
    assert_eq!(before_response.status, 200, "{}", before_response.body);
    let before: Value = serde_json::from_str(&before_response.body).unwrap();
    assert_eq!(before["returned_count"], 1);
    let genres_before = sqlx::query_scalar::<_, String>(
        "SELECT group_concat(normalized_value || ':' || source, ',') FROM \
        (SELECT normalized_value, source FROM track_genres ORDER BY track_id, normalized_value)",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();

    let verify_path = format!("/albums/{}/musicbrainz/verify", fixture.album_id);
    let form = format!("release_mbid={RELEASE}");
    assert_eq!(post_form(&app, &verify_path, &form).status, 200);
    assert_eq!(transport.count(), 3);
    assert_eq!(post_form(&app, &verify_path, &form).status, 200);
    assert_eq!(transport.count(), 3, "successful versions remain offline");
    let supplementary_path = format!("/albums/{}/musicbrainz/supplementary", fixture.album_id);
    for (entity, mbid) in [
        ("release", RELEASE),
        ("artist", ARTIST),
        ("recording", RECORDING),
    ] {
        assert_eq!(
            post_form(
                &app,
                &supplementary_path,
                &format!("entity_type={entity}&mbid={mbid}")
            )
            .status,
            200
        );
        assert_eq!(
            post_form(
                &app,
                &supplementary_path,
                &format!("entity_type={entity}&mbid={mbid}")
            )
            .status,
            200
        );
    }
    assert_eq!(
        transport.count(),
        6,
        "core and supplementary variants fetch independently"
    );
    let variants = sqlx::query_scalar::<_, String>(
        "SELECT group_concat(DISTINCT request_variant) \
        FROM musicbrainz_raw_responses",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    for variant in [
        "release-core-v2",
        "recording-core-v1",
        "artist-core-v1",
        "release-supplementary-v1",
        "artist-supplementary-v1",
        "recording-supplementary-v1",
    ] {
        assert!(variants.contains(variant), "missing {variant}: {variants}");
    }
    assert_eq!(
        service.attributions(fixture.album_id).await.unwrap().len(),
        6
    );
    let supplementary_fetched = sqlx::query_scalar::<_, String>(
        "SELECT fetched_at FROM musicbrainz_raw_responses \
        WHERE request_variant = 'release-supplementary-v1'",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    let bad_provenance = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM musicbrainz_raw_responses \
        WHERE version <= 0 OR source_url = '' OR final_url = '' OR fetched_at = '' OR license_class = '' \
          OR license_url = '' OR modification = '' OR provenance_json NOT LIKE '%user_agent%' \
          OR provenance_json NOT LIKE '%redirected%'")
        .fetch_one(&fixture.pool).await.unwrap();
    assert_eq!(bad_provenance, 0);

    let page = get(&app, &format!("/albums/{}/musicbrainz", fixture.album_id));
    assert_eq!(page.status, 200, "{}", page.body);
    for expected in [
        "Per-Album source and modification attribution",
        "CC0-1.0",
        "CC-BY-NC-SA-3.0",
        "https://creativecommons.org/publicdomain/zero/1.0/",
        "https://creativecommons.org/licenses/by-nc-sa/3.0/",
        "Derived modification",
        "refresh current verification's core responses",
        "Cached responses and destructive Purge",
        "name=\"confirmation\" value=\"purge\" required",
        "This works without JavaScript",
        "Raw Tag observations and file provenance",
        "Optional supplementary raw cache",
    ] {
        assert!(page.body.contains(expected), "missing {expected}");
    }
    for secret in [
        "secret-supplementary-tag",
        "Secret Supplementary Genre",
        "secret supplementary annotation",
        "4.73",
        "918273",
    ] {
        assert!(
            !page.body.contains(secret),
            "supplementary value leaked: {secret}"
        );
    }
    let baseline_api = get(
        &app,
        &format!("/api/musicbrainz/albums/{}/baseline", fixture.album_id),
    );
    assert_eq!(baseline_api.status, 200);
    assert!(!baseline_api.body.contains("4.73"));
    assert!(!baseline_api.body.contains("918273"));
    let credits = get(&app, "/credits");
    assert_eq!(credits.status, 200);
    assert!(credits.body.contains("Core MusicBrainz data — CC0 1.0"));
    assert!(credits.body.contains("CC BY-NC-SA 3.0"));
    assert!(credits.body.contains("unused and undisplayed"));
    assert!(!credits.body.contains("4.73"));
    assert!(!credits.body.contains("918273"));
    assert!(!credits.body.contains("<img"));
    let after_response = post_json(&app, "/api/recommendations/local", &recommendation_body);
    assert!(!after_response.body.contains("4.73"));
    assert!(!after_response.body.contains("918273"));
    let after: Value = serde_json::from_str(&after_response.body).unwrap();
    assert_eq!(
        after, before,
        "core and supplementary cache cannot change recommendations"
    );
    let genres_after = sqlx::query_scalar::<_, String>(
        "SELECT group_concat(normalized_value || ':' || source, ',') FROM \
        (SELECT normalized_value, source FROM track_genres ORDER BY track_id, normalized_value)",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(genres_after, genres_before);

    clock.advance(Duration::from_secs(60));
    let refreshed = post_form(
        &app,
        &format!("/albums/{}/musicbrainz/refresh", fixture.album_id),
        "",
    );
    assert_eq!(refreshed.status, 200, "{}", refreshed.body);
    assert_eq!(transport.count(), 9, "core refresh creates new versions");
    let supplementary_after_core = sqlx::query_scalar::<_, String>(
        "SELECT fetched_at FROM musicbrainz_raw_responses \
        WHERE request_variant = 'release-supplementary-v1'",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(supplementary_after_core, supplementary_fetched);
    clock.advance(Duration::from_secs(60));
    assert_eq!(
        post_form(
            &app,
            &supplementary_path,
            &format!("entity_type=release&mbid={RELEASE}&refresh=true")
        )
        .status,
        200
    );
    assert_eq!(transport.count(), 10);
    let latest_supplementary = sqlx::query_scalar::<_, String>(
        "SELECT fetched_at FROM musicbrainz_raw_responses \
        WHERE request_variant = 'release-supplementary-v1' ORDER BY version DESC LIMIT 1",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_ne!(latest_supplementary, supplementary_fetched);

    let purge_path = format!("/albums/{}/musicbrainz/purge", fixture.album_id);
    let cross_site_purge = http_request(
        &app,
        "POST",
        &purge_path,
        Some("text/plain"),
        Some("not a form"),
        &[
            ("Origin", "https://attacker.example"),
            ("Sec-Fetch-Site", "cross-site"),
        ],
    );
    assert_eq!(
        cross_site_purge.status, 403,
        "authority precedes unsupported form encoding: {}",
        cross_site_purge.body
    );
    let origin = format!("http://{}", app.address);
    let same_origin = [
        ("Origin", origin.as_str()),
        ("Sec-Fetch-Site", "same-origin"),
    ];
    let malformed = http_request(
        &app,
        "POST",
        &purge_path,
        Some("application/x-www-form-urlencoded"),
        Some("confirmation=%ZZ"),
        &same_origin,
    );
    assert_eq!(malformed.status, 400, "{}", malformed.body);
    let unsupported = http_request(
        &app,
        "POST",
        &purge_path,
        Some("text/plain"),
        Some("confirmation=purge"),
        &same_origin,
    );
    assert_eq!(unsupported.status, 415, "{}", unsupported.body);
    let unconfirmed = post_form(&app, &purge_path, "");
    assert_eq!(unconfirmed.status, 400, "{}", unconfirmed.body);
    let remaining = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM musicbrainz_raw_responses")
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert!(remaining > 0, "unconfirmed purge deleted cached responses");
    let unconfirmed_htmx = post_form_htmx(&app, &purge_path, "");
    assert_eq!(unconfirmed_htmx.status, 400, "{}", unconfirmed_htmx.body);
    let incorrect_htmx = post_form_htmx(&app, &purge_path, "confirmation=nope");
    assert_eq!(incorrect_htmx.status, 400, "{}", incorrect_htmx.body);
    let remaining_after_htmx_rejections =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM musicbrainz_raw_responses")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(remaining_after_htmx_rejections, remaining);

    let purged = post_form(&app, &purge_path, "confirmation=purge");
    assert_eq!(purged.status, 303, "{}", purged.body);
    for table in [
        "musicbrainz_raw_responses",
        "musicbrainz_album_verifications",
        "musicbrainz_track_verifications",
        "musicbrainz_release_candidates",
        "musicbrainz_album_raw_responses",
    ] {
        let count = sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
        assert_eq!(count, 0, "purge left rows in {table}");
    }
    let observations =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM media_file_identifier_observations")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(observations, 7, "purge preserves local Tag observations");
    assert_eq!(fixture.product_snapshot().await, before_product);

    let purged_fragment = post_form_htmx(&app, &purge_path, "confirmation=purge");
    assert_eq!(purged_fragment.status, 200, "{}", purged_fragment.body);
    assert!(
        purged_fragment
            .body
            .contains("<main id=\"content\" hx-history-elt>")
    );
    assert!(
        purged_fragment
            .body
            .contains("cached responses and verification were purged")
    );
    assert!(!purged_fragment.body.contains("<!doctype html>"));
    assert!(!purged_fragment.body.contains("id=\"player\""));
}

#[tokio::test]
async fn redirects_are_versioned_conflicts_and_never_followed() {
    let fixture = PilotFixture::new(true).await;
    let transport = Arc::new(MockTransport::new(|request| {
        let mut response = response(request, 302, "redirect".into());
        response
            .headers
            .push(("Location".into(), format!("/ws/2/release/{OTHER_RELEASE}")));
        Ok(response)
    }));
    let service = fixture.service(
        transport.clone(),
        Arc::new(FakeClock::new()),
        Duration::ZERO,
    );
    let first = service
        .verify(fixture.album_id, fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(first.state, "conflict");
    assert_eq!(transport.count(), 1, "no redirect follow-up");
    let second = service
        .verify(fixture.album_id, fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(second.state, "conflict");
    assert_eq!(transport.count(), 1, "redirect cache works offline");
    let (kind, final_url, provenance): (String, String, String) = sqlx::query_as(
        "SELECT response_kind, final_url, provenance_json FROM musicbrainz_raw_responses",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(kind, "redirect");
    assert_eq!(
        final_url,
        format!("https://musicbrainz.test/ws/2/release/{OTHER_RELEASE}")
    );
    let provenance: Value = serde_json::from_str(&provenance).unwrap();
    assert_eq!(provenance["redirected"], true);
    assert_eq!(provenance["version"], 1);
}

#[tokio::test]
async fn scanner_imports_id3_and_vorbis_read_only_with_raw_order_and_provenance() {
    use lofty::config::WriteOptions;
    use lofty::file::{AudioFile, TaggedFileExt};
    use lofty::tag::{ItemKey, ItemValue, Tag, TagItem, TagType};
    use sha2::{Digest, Sha256};

    let temp = tempfile::tempdir().unwrap();
    let music_dir = temp.path().join("music");
    let data_dir = temp.path().join("data");
    std::fs::create_dir_all(&music_dir).unwrap();
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let id3_path = music_dir.join("id3.mp3");
    let vorbis_path = music_dir.join("vorbis.flac");
    std::fs::copy(fixtures.join("track.mp3"), &id3_path).unwrap();
    std::fs::copy(fixtures.join("track.flac"), &vorbis_path).unwrap();
    for (path, tag_type, title, album) in [
        (&id3_path, TagType::Id3v2, "ID3 Song", "ID3 Album"),
        (
            &vorbis_path,
            TagType::VorbisComments,
            "Vorbis Song",
            "Vorbis Album",
        ),
    ] {
        let mut tagged = lofty::read_from_path(path).unwrap();
        tagged.clear();
        let mut tag = Tag::new(tag_type);
        tag.insert_text(ItemKey::TrackTitle, title.into());
        tag.insert_text(ItemKey::TrackArtist, "Artist".into());
        tag.insert_text(ItemKey::AlbumTitle, album.into());
        tag.insert_text(ItemKey::TrackNumber, "1".into());
        tag.insert_text(ItemKey::DiscNumber, "1".into());
        tag.insert_text(ItemKey::MusicBrainzReleaseId, RELEASE.into());
        tag.insert_text(ItemKey::MusicBrainzTrackId, RELEASE_TRACK.into());
        tag.insert_text(ItemKey::MusicBrainzRecordingId, RECORDING.into());
        for artist in [ARTIST, OTHER_ARTIST] {
            tag.push(TagItem::new(
                ItemKey::MusicBrainzArtistId,
                ItemValue::Text(artist.into()),
            ));
        }
        tagged.insert_tag(tag);
        tagged.save_to_path(path, WriteOptions::default()).unwrap();
    }
    let id3_before = std::fs::read(&id3_path).unwrap();
    let vorbis_before = std::fs::read(&vorbis_path).unwrap();
    let pool = db::open(&data_dir).await.unwrap();
    library::begin_scan(&pool).await.unwrap();
    library::run_scan(
        pool.clone(),
        music_dir.clone(),
        library::ScanOptions {
            batch_size: 25,
            batch_delay: Duration::ZERO,
            test_gate_dir: None,
        },
    )
    .await;
    assert_eq!(std::fs::read(&id3_path).unwrap(), id3_before);
    assert_eq!(std::fs::read(&vorbis_path).unwrap(), vorbis_before);

    for (path, format, recording_key, release_track_key) in [
        (
            "id3.mp3",
            "ID3v2",
            "http://musicbrainz.org",
            "MusicBrainz Release Track Id",
        ),
        (
            "vorbis.flac",
            "VorbisComments",
            "MUSICBRAINZ_TRACKID",
            "MUSICBRAINZ_RELEASETRACKID",
        ),
    ] {
        let rows = sqlx::query_as::<_, (String, String, String, String, String, i64)>(
            "SELECT o.tag_format, o.namespace, o.key, o.identifier_kind, o.value, o.is_valid \
             FROM media_file_identifier_observations o JOIN media_files mf ON mf.id = o.media_file_id \
             WHERE mf.path = ? ORDER BY o.value_order")
            .bind(path).fetch_all(&pool).await.unwrap();
        assert!(rows.iter().all(|row| row.0.eq_ignore_ascii_case(format)));
        let recording = rows.iter().find(|row| row.3 == "recording").unwrap();
        assert_eq!(recording.4, RECORDING);
        assert_eq!(recording.2, recording_key);
        let release_track = rows.iter().find(|row| row.3 == "release_track").unwrap();
        assert_eq!(release_track.4, RELEASE_TRACK);
        assert_eq!(release_track.2, release_track_key);
        assert_ne!(recording.2, release_track.2);
        let artists: Vec<&str> = rows
            .iter()
            .filter(|row| row.3 == "artist")
            .map(|row| row.4.as_str())
            .collect();
        assert_eq!(
            artists,
            vec![ARTIST, OTHER_ARTIST],
            "ordered multi-value Artist IDs"
        );
        assert_eq!(rows.len(), 5);
        let orders = sqlx::query_scalar::<_, i64>("SELECT COUNT(DISTINCT value_order) \
            FROM media_file_identifier_observations o JOIN media_files mf ON mf.id = o.media_file_id \
            WHERE mf.path = ?")
            .bind(path).fetch_one(&pool).await.unwrap();
        assert_eq!(orders, 5);
    }
    for (path, expected) in [("id3.mp3", id3_before), ("vorbis.flac", vorbis_before)] {
        let (hash, album_id): (String, i64) = sqlx::query_as(
            "SELECT mf.content_sha256, t.album_id FROM media_files mf JOIN tracks t ON t.id = mf.track_id \
             WHERE mf.path = ?")
            .bind(path).fetch_one(&pool).await.unwrap();
        assert_eq!(hash, format!("{:x}", Sha256::digest(&expected)));
        let transport = Arc::new(MockTransport::new(|_| {
            panic!("offline baseline used transport")
        }));
        let host_id = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = 'host'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let service = MusicBrainzService::with_options(
            pool.clone(),
            transport.clone(),
            Arc::new(FakeClock::new()),
            "https://musicbrainz.test/ws/2".into(),
            USER_AGENT.into(),
            Duration::ZERO,
        );
        let baseline = service.baseline(album_id, host_id).await.unwrap();
        assert_eq!(baseline.advisory_state, "declared");
        assert_eq!(baseline.files[0].observations.len(), 5);
        assert_eq!(transport.count(), 0);
    }
}

#[test]
fn production_contract_is_one_call_per_second() {
    assert_eq!(MIN_REQUEST_INTERVAL, Duration::from_secs(1));
    assert!(USER_AGENT.starts_with("MyBuddyMatt/"));
    assert!(USER_AGENT.ends_with("(https://github.com/LoomyBunny/my-buddy-matt)"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bare_and_cross_site_posts_are_rejected_before_any_transport() {
    let fixture = PilotFixture::new(true).await;
    let transport = core_mock();
    let service = fixture.service(
        transport.clone(),
        Arc::new(FakeClock::new()),
        Duration::ZERO,
    );
    let app = start_app(&fixture, service).await;
    let path = format!("/albums/{}/musicbrainz/verify", fixture.album_id);
    let form = format!("release_mbid={RELEASE}");

    let bare = http_request(
        &app,
        "POST",
        &path,
        Some("application/x-www-form-urlencoded"),
        Some(&form),
        &[],
    );
    assert_eq!(bare.status, 403);
    assert_eq!(transport.count(), 0);

    let cross_site = http_request(
        &app,
        "POST",
        &path,
        Some("application/x-www-form-urlencoded"),
        Some(&form),
        &[
            ("Origin", "https://attacker.example"),
            ("Sec-Fetch-Site", "cross-site"),
        ],
    );
    assert_eq!(cross_site.status, 403);
    assert_eq!(transport.count(), 0);

    let origin = format!("http://{}", app.address);
    let missing_fetch_site = http_request(
        &app,
        "POST",
        &path,
        Some("application/x-www-form-urlencoded"),
        Some(&form),
        &[("Origin", origin.as_str())],
    );
    assert_eq!(missing_fetch_site.status, 403);
    assert_eq!(transport.count(), 0);

    let wrong_authority = http_request(
        &app,
        "POST",
        &path,
        Some("application/x-www-form-urlencoded"),
        Some(&form),
        &[
            ("Origin", "http://attacker.example"),
            ("Sec-Fetch-Site", "same-origin"),
        ],
    );
    assert_eq!(wrong_authority.status, 403);
    assert_eq!(
        transport.count(),
        0,
        "all rejected requests made zero calls"
    );

    let rebinding = http_request(
        &app,
        "POST",
        &path,
        Some("application/x-www-form-urlencoded"),
        Some(&form),
        &[
            ("Host", "attacker.example"),
            ("Origin", "http://attacker.example"),
            ("Sec-Fetch-Site", "same-origin"),
        ],
    );
    assert_eq!(
        rebinding.status, 403,
        "matching reflected Host/Origin is not trusted"
    );
    assert_eq!(
        transport.count(),
        0,
        "DNS rebinding attempt made zero calls"
    );

    let legitimate = post_form(&app, &path, &form);
    assert_eq!(legitimate.status, 200, "{}", legitimate.body);
    assert_eq!(
        transport.count(),
        3,
        "legitimate app form remains functional"
    );
}

#[tokio::test]
async fn expired_refresh_generation_never_resurrects_older_success() {
    let fixture = PilotFixture::new(false).await;
    let (second_album, _, _) = fixture.add_second_album().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let transport = {
        let calls = calls.clone();
        Arc::new(MockTransport::new(move |request| {
            let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
            let status = if call == 2 { 404 } else { 200 };
            Ok(response(request, status, format!("raw-version-{call}")))
        }))
    };
    let clock = Arc::new(FakeClock::new());
    let service = fixture.service(transport, clock.clone(), Duration::ZERO);
    let first = service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await
        .unwrap();
    assert_eq!(first.version, 1);
    let shared = service
        .cache_supplementary(
            second_album,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await
        .unwrap();
    assert_eq!(shared.version, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let rejected = service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            true,
        )
        .await;
    assert!(matches!(rejected, Err(MusicBrainzError::NotFound(_))));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    clock.advance(NEGATIVE_CACHE_TTL_FOR_TEST);
    let refreshed = service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await
        .unwrap();
    assert_eq!(
        refreshed.version, 3,
        "expired v2 fetches v3 instead of resurrecting v1"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    let other = service
        .cache_supplementary(
            second_album,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await
        .unwrap();
    assert_eq!(
        other.version, 1,
        "other Album retains its own successful generation"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

const NEGATIVE_CACHE_TTL_FOR_TEST: Duration = Duration::from_secs(24 * 60 * 60 + 1);

#[tokio::test]
async fn retry_after_is_global_across_albums_and_entities() {
    let fixture = PilotFixture::new(false).await;
    let (second_album, _, _) = fixture.add_second_album().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let transport = {
        let calls = calls.clone();
        Arc::new(MockTransport::new(move |request| {
            let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
            if call == 1 {
                return Ok(response(request, 200, "shared-success".into()));
            }
            let mut response = response(request, 503, "retry".into());
            response.headers.push(("Retry-After".into(), "2".into()));
            Ok(response)
        }))
    };
    let service = fixture.service(transport, Arc::new(FakeClock::new()), Duration::ZERO);
    service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await
        .unwrap();
    service
        .cache_supplementary(
            second_album,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let first = service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            true,
        )
        .await;
    assert!(matches!(first, Err(MusicBrainzError::Transient { .. })));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    let second = service
        .cache_supplementary(
            second_album,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            true,
        )
        .await;
    assert!(
        matches!(second, Err(MusicBrainzError::Transient { .. })),
        "another Album's refresh cannot bypass active Retry-After"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    let other_entity = service
        .search(second_album, fixture.host_id, "Album", false)
        .await;
    assert!(
        matches!(other_entity, Err(MusicBrainzError::Transient { .. })),
        "Retry-After also blocks a different entity and variant"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn retry_after_is_reconstructed_after_service_recreation() {
    let fixture = PilotFixture::new(false).await;
    let (second_album, _, _) = fixture.add_second_album().await;
    let transport = Arc::new(MockTransport::new(|request| {
        let mut response = response(request, 503, "retry".into());
        response.headers.push(("Retry-After".into(), "2".into()));
        Ok(response)
    }));
    let clock = Arc::new(FakeClock::new());
    let first_service = fixture.service(transport.clone(), clock.clone(), Duration::ZERO);
    let first = first_service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await;
    assert!(matches!(first, Err(MusicBrainzError::Transient { .. })));
    assert_eq!(transport.count(), 2);
    drop(first_service);

    let restarted_service = fixture.service(transport.clone(), clock, Duration::ZERO);
    let restarted = restarted_service
        .search(second_album, fixture.host_id, "Album", false)
        .await;
    assert!(matches!(restarted, Err(MusicBrainzError::Transient { .. })));
    assert_eq!(
        transport.count(),
        2,
        "persisted transient expiry blocks transport after restart"
    );
}

#[tokio::test]
async fn lucene_variants_preserve_case_and_search_license_reflects_body() {
    let fixture = PilotFixture::new(false).await;
    let transport = Arc::new(MockTransport::new(|request| {
        if request.url.contains("query=Album+AND+Artist") {
            Ok(response(
                request,
                200,
                json!({
                    "releases": [{"id": RELEASE, "title": "Album", "score": 99,
                        "artist-credit": [credit(ARTIST, "Artist")],
                        "tags": [{"name": "secret-search-tag"}]}],
                })
                .to_string(),
            ))
        } else if request.url.contains("query=Album+and+Artist") {
            Ok(response(
                request,
                200,
                json!({
                    "count": 1, "offset": 0, "created": "2026-12-26T12:00:00Z",
                    "releases": [{"id": OTHER_RELEASE, "title": "Album",
                        "artist-credit": [credit(ARTIST, "Artist")]}],
                })
                .to_string(),
            ))
        } else {
            Ok(response(request, 400, "unexpected query".into()))
        }
    }));
    let service = fixture.service(
        transport.clone(),
        Arc::new(FakeClock::new()),
        Duration::ZERO,
    );
    service
        .search(fixture.album_id, fixture.host_id, "Album AND Artist", false)
        .await
        .unwrap();
    service
        .search(fixture.album_id, fixture.host_id, "Album and Artist", false)
        .await
        .unwrap();
    assert_eq!(
        transport.count(),
        2,
        "case-distinct Lucene searches cannot share a variant"
    );
    let rows = sqlx::query_as::<_, (String, String, String)>(
        "SELECT request_variant, license_class, source_url FROM musicbrainz_raw_responses",
    )
    .fetch_all(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].0, rows[1].0);
    let supplementary = rows.iter().find(|row| row.2.contains("AND")).unwrap();
    assert_eq!(supplementary.1, "CC-BY-NC-SA-3.0");
    let envelope = rows.iter().find(|row| row.2.contains("and")).unwrap();
    assert_eq!(
        envelope.1, "CC-BY-NC-SA-3.0",
        "search-index envelopes are conservatively supplementary"
    );
    let evidence =
        sqlx::query_scalar::<_, String>("SELECT evidence_json FROM musicbrainz_release_candidates")
            .fetch_all(&fixture.pool)
            .await
            .unwrap();
    assert!(
        evidence
            .iter()
            .all(|value| value.contains("Album and Artist"))
    );
    assert!(
        !evidence
            .iter()
            .any(|value| value.contains("secret-search-tag") || value.contains("score"))
    );
}

#[tokio::test]
async fn transport_errors_have_empty_raw_bodies_and_honest_provenance() {
    let fixture = PilotFixture::new(false).await;
    let transport = Arc::new(MockTransport::new(|_| Err("mock network failure".into())));
    let service = fixture.service(
        transport.clone(),
        Arc::new(FakeClock::new()),
        Duration::ZERO,
    );
    let result = service
        .search(fixture.album_id, fixture.host_id, "Album", false)
        .await;
    assert!(matches!(result, Err(MusicBrainzError::Transient { .. })));
    assert_eq!(transport.count(), 2);
    let rows = sqlx::query_as::<_, (i64, Vec<u8>, String, String, String, String, String)>(
        "SELECT http_status, raw_body, modification, provenance_json, response_kind, \
                license_class, license_url FROM musicbrainz_raw_responses",
    )
    .fetch_all(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    for (status, body, modification, provenance, kind, license_class, license_url) in rows {
        assert_eq!(status, 0);
        assert!(
            body.is_empty(),
            "local error text is not an HTTP response body"
        );
        assert!(modification.contains("No HTTP response was received"));
        assert_eq!(kind, "transient");
        assert_eq!(license_class, "NO-HTTP-RESPONSE");
        assert!(
            license_url.is_empty(),
            "no content-derived license link is claimed"
        );
        let provenance: Value = serde_json::from_str(&provenance).unwrap();
        assert_eq!(provenance["transport_error"], "mock network failure");
        assert_eq!(provenance["license_class"], "NO-HTTP-RESPONSE");
    }
}

#[tokio::test]
async fn malformed_release_declaration_blocks_selection_before_transport() {
    let fixture = PilotFixture::new(true).await;
    fixture
        .add_observation(fixture.media_file_id, 7, "release", "not-a-uuid", false)
        .await;
    let transport = core_mock();
    let service = fixture.service(
        transport.clone(),
        Arc::new(FakeClock::new()),
        Duration::ZERO,
    );
    let baseline = service
        .baseline(fixture.album_id, fixture.host_id)
        .await
        .unwrap();
    assert!(
        baseline
            .conflicts
            .iter()
            .any(|issue| issue.contains("malformed"))
    );
    let verified = service
        .verify(fixture.album_id, fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(verified.state, "conflict");
    assert_eq!(
        transport.count(),
        0,
        "a valid-looking survivor is never fetched"
    );
}

#[tokio::test]
async fn remote_malformed_and_duplicate_track_ids_are_rejected() {
    for (mutate, expected) in [(0, "invalid MBID"), (1, "duplicate Release Track MBID")] {
        let fixture = PilotFixture::new(true).await;
        let transport = Arc::new(MockTransport::new(move |request| {
            let url = request.url.as_str();
            if url.contains(&format!("/release/{RELEASE}")) {
                let mut value: Value = serde_json::from_str(&release_json(
                    RELEASE,
                    RELEASE_TRACK,
                    RECORDING,
                    "Album",
                    "Song",
                    1,
                    180_000,
                    true,
                ))
                .unwrap();
                if mutate == 0 {
                    value["media"][0]["tracks"][0]["id"] = Value::String("not-a-uuid".into());
                } else {
                    value["media"][0]["tracks"][1]["id"] = Value::String(RELEASE_TRACK.into());
                }
                Ok(response(request, 200, value.to_string()))
            } else if url.contains(&format!("/recording/{RECORDING}")) {
                Ok(response(request, 200, recording_json(RECORDING)))
            } else if url.contains(&format!("/artist/{ARTIST}")) {
                Ok(response(request, 200, artist_json()))
            } else {
                Ok(response(request, 404, "{}".into()))
            }
        }));
        let service = fixture.service(transport, Arc::new(FakeClock::new()), Duration::ZERO);
        let verified = service
            .verify(fixture.album_id, fixture.host_id, None, false)
            .await
            .unwrap();
        assert_eq!(verified.state, "conflict");
        assert!(
            verified
                .evidence
                .iter()
                .any(|issue| issue.contains(expected)),
            "missing {expected:?} in {:?}",
            verified.evidence
        );
    }
}

#[tokio::test]
async fn missing_position_and_barcode_evidence_cannot_be_invented() {
    let fixture = PilotFixture::new(true).await;
    let transport = Arc::new(MockTransport::new(|request| {
        let url = request.url.as_str();
        if url.contains(&format!("/release/{RELEASE}")) {
            let mut value: Value = serde_json::from_str(&release_json(
                RELEASE,
                RELEASE_TRACK,
                RECORDING,
                "Album",
                "Song",
                1,
                180_000,
                false,
            ))
            .unwrap();
            value["media"][0]
                .as_object_mut()
                .unwrap()
                .remove("position");
            value["media"][0]["tracks"][0]
                .as_object_mut()
                .unwrap()
                .remove("position");
            value.as_object_mut().unwrap().remove("barcode");
            Ok(response(request, 200, value.to_string()))
        } else if url.contains(&format!("/recording/{RECORDING}")) {
            Ok(response(request, 200, recording_json(RECORDING)))
        } else if url.contains(&format!("/artist/{ARTIST}")) {
            Ok(response(request, 200, artist_json()))
        } else {
            Ok(response(request, 404, "{}".into()))
        }
    }));
    let service = fixture.service(transport, Arc::new(FakeClock::new()), Duration::ZERO);
    let verified = service
        .verify(fixture.album_id, fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(verified.state, "conflict");
    assert!(
        verified
            .evidence
            .iter()
            .any(|issue| issue.contains("missing position evidence"))
    );
    assert!(
        verified
            .evidence
            .iter()
            .any(|issue| issue.contains("missing from the exact Release"))
    );

    let local_fixture = PilotFixture::new(true).await;
    sqlx::query("UPDATE tracks SET disc_number = NULL, track_number = NULL WHERE id = ?")
        .bind(local_fixture.track_id)
        .execute(&local_fixture.pool)
        .await
        .unwrap();
    let local_service =
        local_fixture.service(core_mock(), Arc::new(FakeClock::new()), Duration::ZERO);
    let local = local_service
        .verify(local_fixture.album_id, local_fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(local.state, "conflict");
    assert!(
        local.tracks[0]
            .evidence
            .iter()
            .any(|issue| issue.contains("local Track is missing"))
    );
}

#[tokio::test]
async fn isrc_validation_uses_the_fetched_recording_not_embedded_omissions() {
    let fixture = PilotFixture::new(true).await;
    let transport = Arc::new(MockTransport::new(|request| {
        let url = request.url.as_str();
        if url.contains(&format!("/release/{RELEASE}")) {
            let mut value: Value = serde_json::from_str(&release_json(
                RELEASE,
                RELEASE_TRACK,
                RECORDING,
                "Album",
                "Song",
                1,
                180_000,
                false,
            ))
            .unwrap();
            value["media"][0]["tracks"][0]["recording"]["isrcs"] = json!([]);
            Ok(response(request, 200, value.to_string()))
        } else if url.contains(&format!("/recording/{RECORDING}")) {
            Ok(response(request, 200, recording_json(RECORDING)))
        } else if url.contains(&format!("/artist/{ARTIST}")) {
            Ok(response(request, 200, artist_json()))
        } else {
            Ok(response(request, 404, "{}".into()))
        }
    }));
    let service = fixture.service(transport, Arc::new(FakeClock::new()), Duration::ZERO);
    let verified = service
        .verify(fixture.album_id, fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(verified.state, "confirmed", "{:?}", verified.evidence);
    assert!(
        verified.tracks[0]
            .core_fields
            .iter()
            .any(|field| field.label == "isrcs" && field.value.contains(ISRC))
    );

    let missing_fixture = PilotFixture::new(true).await;
    let missing_transport = Arc::new(MockTransport::new(|request| {
        let url = request.url.as_str();
        if url.contains(&format!("/release/{RELEASE}")) {
            Ok(response(
                request,
                200,
                release_json(
                    RELEASE,
                    RELEASE_TRACK,
                    RECORDING,
                    "Album",
                    "Song",
                    1,
                    180_000,
                    false,
                ),
            ))
        } else if url.contains(&format!("/recording/{RECORDING}")) {
            let mut value: Value = serde_json::from_str(&recording_json(RECORDING)).unwrap();
            value["isrcs"] = json!([]);
            Ok(response(request, 200, value.to_string()))
        } else if url.contains(&format!("/artist/{ARTIST}")) {
            Ok(response(request, 200, artist_json()))
        } else {
            Ok(response(request, 404, "{}".into()))
        }
    }));
    let missing_service = missing_fixture.service(
        missing_transport,
        Arc::new(FakeClock::new()),
        Duration::ZERO,
    );
    let missing = missing_service
        .verify(
            missing_fixture.album_id,
            missing_fixture.host_id,
            None,
            false,
        )
        .await
        .unwrap();
    assert_eq!(missing.state, "conflict");
    assert!(
        missing.tracks[0]
            .evidence
            .iter()
            .any(|issue| issue.contains("ISRC evidence is missing"))
    );
}

#[tokio::test]
async fn every_repeated_recording_appearance_is_compared() {
    let fixture = PilotFixture::new(true).await;
    fixture.add_track_to_album("Changed", 2, 1000).await;
    let transport = Arc::new(MockTransport::new(|request| {
        let url = request.url.as_str();
        if url.contains(&format!("/release/{RELEASE}")) {
            let mut value: Value = serde_json::from_str(&release_json(
                RELEASE,
                RELEASE_TRACK,
                RECORDING,
                "Album",
                "Song",
                1,
                180_000,
                true,
            ))
            .unwrap();
            let second = &mut value["media"][0]["tracks"][1];
            second["id"] = Value::String(OTHER_RELEASE_TRACK.into());
            second["position"] = json!(2);
            second["title"] = Value::String("Changed".into());
            second["length"] = json!(1000);
            second["recording"]["id"] = Value::String(RECORDING.into());
            second["recording"]["title"] = Value::String("Changed".into());
            second["recording"]["length"] = json!(1000);
            Ok(response(request, 200, value.to_string()))
        } else if url.contains(&format!("/recording/{RECORDING}")) {
            Ok(response(request, 200, recording_json(RECORDING)))
        } else if url.contains(&format!("/artist/{ARTIST}")) {
            Ok(response(request, 200, artist_json()))
        } else {
            Ok(response(request, 404, "{}".into()))
        }
    }));
    let service = fixture.service(transport, Arc::new(FakeClock::new()), Duration::ZERO);
    let verified = service
        .verify(fixture.album_id, fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(verified.state, "conflict");
    assert!(
        verified
            .evidence
            .iter()
            .any(|issue| issue.contains("Recording title differs between lookups"))
    );
    assert!(
        verified
            .evidence
            .iter()
            .any(|issue| issue.contains("Recording length differs between lookups"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn baseline_marks_pending_imports_and_separates_acoustid_coverage() {
    let pending = PilotFixture::new(false).await;
    sqlx::query("UPDATE media_files SET identifier_version = 0 WHERE id = ?")
        .bind(pending.media_file_id)
        .execute(&pending.pool)
        .await
        .unwrap();
    let pending_service = pending.service(core_mock(), Arc::new(FakeClock::new()), Duration::ZERO);
    let baseline = pending_service
        .baseline(pending.album_id, pending.host_id)
        .await
        .unwrap();
    assert_eq!(baseline.identifier_pending_file_count, 1);
    assert_eq!(baseline.identifier_imported_file_count, 0);
    assert!(baseline.files[0].scanned_at.is_none());
    let app = start_app(&pending, pending_service).await;
    let page = get(&app, &format!("/albums/{}/musicbrainz", pending.album_id));
    assert!(page.body.contains("pending identifier import"));
    assert!(!page.body.contains("No supported identifier Tags declared"));

    let failed = PilotFixture::new(false).await;
    sqlx::query(
        "UPDATE media_files SET identifier_version = 2, updated_at = '2020-01-01T00:00:00.000Z' \
         WHERE id = ?",
    )
    .bind(failed.media_file_id)
    .execute(&failed.pool)
    .await
    .unwrap();
    let failed_service = failed.service(core_mock(), Arc::new(FakeClock::new()), Duration::ZERO);
    let failed_baseline = failed_service
        .baseline(failed.album_id, failed.host_id)
        .await
        .unwrap();
    assert_eq!(failed_baseline.identifier_incomplete_file_count, 1);
    assert!(failed_baseline.files[0].observations.is_empty());
    assert!(
        failed_baseline.files[0].scanned_at.is_none(),
        "failed first import must not inherit the old Library update time"
    );

    let acoustid = PilotFixture::new(false).await;
    acoustid
        .add_observation(acoustid.media_file_id, 0, "acoustid", ARTIST, true)
        .await;
    let service = acoustid.service(core_mock(), Arc::new(FakeClock::new()), Duration::ZERO);
    let baseline = service
        .baseline(acoustid.album_id, acoustid.host_id)
        .await
        .unwrap();
    assert_eq!(
        baseline.mbid_file_coverage, 0,
        "AcoustID is not a MusicBrainz MBID"
    );
    assert_eq!(baseline.acoustid_file_coverage, 1);
}

#[tokio::test]
async fn offline_conflicts_cover_all_identifier_families() {
    let fixture = PilotFixture::new(true).await;
    for (order, kind, value) in [
        (7, "isrc", "GBABC1234567"),
        (8, "barcode", "987654321098"),
        (9, "acoustid", ARTIST),
        (10, "acoustid", OTHER_ARTIST),
        (11, "release_group", RELEASE),
        (12, "release_group", OTHER_RELEASE),
        (13, "work", ARTIST),
        (14, "work", OTHER_ARTIST),
    ] {
        fixture
            .add_observation(fixture.media_file_id, order, kind, value, true)
            .await;
    }
    let service = fixture.service(core_mock(), Arc::new(FakeClock::new()), Duration::ZERO);
    let baseline = service
        .baseline(fixture.album_id, fixture.host_id)
        .await
        .unwrap();
    let conflicts = baseline.conflicts.join("\n");
    for kind in ["isrc", "barcode", "acoustid", "release_group", "work"] {
        assert!(
            conflicts.contains(kind),
            "missing offline {kind} conflict: {conflicts}"
        );
    }
}

fn fixture_frame(id: &str, content: &[u8]) -> Vec<u8> {
    let mut frame = Vec::new();
    frame.extend_from_slice(id.as_bytes());
    let size = content.len() as u32;
    frame.extend_from_slice(&[
        ((size >> 21) & 0x7f) as u8,
        ((size >> 14) & 0x7f) as u8,
        ((size >> 7) & 0x7f) as u8,
        (size & 0x7f) as u8,
        0,
        0,
    ]);
    frame.extend_from_slice(content);
    frame
}

fn fixture_text(id: &str, value: &str) -> Vec<u8> {
    let mut content = vec![3];
    content.extend_from_slice(value.as_bytes());
    fixture_frame(id, &content)
}

fn fixture_txxx(description: &str, value: &[u8]) -> Vec<u8> {
    let mut content = vec![3];
    content.extend_from_slice(description.as_bytes());
    content.push(0);
    content.extend_from_slice(value);
    fixture_frame("TXXX", &content)
}

fn fixture_tag(frames: Vec<Vec<u8>>) -> Vec<u8> {
    let content: Vec<u8> = frames.into_iter().flatten().collect();
    let size = content.len() as u32;
    let mut tag = vec![b'I', b'D', b'3', 4, 0, 0];
    tag.extend_from_slice(&[
        ((size >> 21) & 0x7f) as u8,
        ((size >> 14) & 0x7f) as u8,
        ((size >> 7) & 0x7f) as u8,
        (size & 0x7f) as u8,
    ]);
    tag.extend_from_slice(&content);
    tag
}

fn strip_fixture_id3(bytes: &[u8]) -> &[u8] {
    if bytes.starts_with(b"ID3") && bytes.len() >= 10 {
        let size = bytes[6..10]
            .iter()
            .fold(0usize, |value, byte| (value << 7) | (byte & 0x7f) as usize);
        return &bytes[10 + size..];
    }
    bytes
}

fn fixturize_flac_comments(bytes: &[u8], comments: &[Vec<u8>]) -> Vec<u8> {
    let start = bytes
        .windows(4)
        .position(|window| window == b"fLaC")
        .unwrap();
    let mut cursor = start + 4;
    loop {
        let header = &bytes[cursor..cursor + 4];
        let block_type = header[0] & 0x7f;
        let length = header[1..4]
            .iter()
            .fold(0usize, |value, byte| (value << 8) | *byte as usize);
        let end = cursor + 4 + length;
        if block_type == 4 {
            let mut payload = Vec::new();
            payload.extend_from_slice(&0u32.to_le_bytes());
            payload.extend_from_slice(&(comments.len() as u32).to_le_bytes());
            for comment in comments {
                payload.extend_from_slice(&(comment.len() as u32).to_le_bytes());
                payload.extend_from_slice(comment);
            }
            let mut output = bytes[..cursor].to_vec();
            output.push(header[0]);
            let size = payload.len() as u32;
            output.extend_from_slice(&[(size >> 16) as u8, (size >> 8) as u8, size as u8]);
            output.extend_from_slice(&payload);
            output.extend_from_slice(&bytes[end..]);
            return output;
        }
        cursor = end;
    }
}

fn fixture_vorbis_comment(key: &str, value: &[u8]) -> Vec<u8> {
    let mut comment = key.as_bytes().to_vec();
    comment.push(b'=');
    comment.extend_from_slice(value);
    comment
}

#[tokio::test]
async fn unclassifiable_tag_is_logged_and_ignored_for_verification() {
    let temp = tempfile::tempdir().unwrap();
    let music_dir = temp.path().join("music");
    let data_dir = temp.path().join("data");
    std::fs::create_dir_all(&music_dir).unwrap();
    let original = std::fs::read(fixture_path("track.mp3")).unwrap();
    let mut ufid = b"http://musicbrainz.org\0".to_vec();
    ufid.extend_from_slice(RECORDING.as_bytes());
    let unknown_content = [3, b'u', b'n', b'r', b'e', b'l', b'a', b't', b'e', b'd'];
    let unknown = fixture_frame("TXXX", &unknown_content);
    let mut tag = fixture_tag(vec![
        fixture_text("TIT2", "Song"),
        fixture_text("TPE1", "Artist"),
        fixture_text("TALB", "Album"),
        fixture_text("TRCK", "1"),
        fixture_text("TPOS", "1"),
        fixture_txxx("MusicBrainz Album Id", RELEASE.as_bytes()),
        fixture_txxx("MusicBrainz Release Track Id", RELEASE_TRACK.as_bytes()),
        fixture_frame("UFID", &ufid),
        fixture_txxx("MusicBrainz Artist Id", ARTIST.as_bytes()),
        fixture_txxx("MusicBrainz Album Artist Id", ARTIST.as_bytes()),
        fixture_text("TSRC", ISRC),
        fixture_txxx("BARCODE", BARCODE.as_bytes()),
        unknown,
    ]);
    tag.extend_from_slice(strip_fixture_id3(&original));
    std::fs::write(music_dir.join("owned.mp3"), tag).unwrap();
    let pool = db::open(&data_dir).await.unwrap();
    library::begin_scan(&pool).await.unwrap();
    library::run_scan(
        pool.clone(),
        music_dir,
        library::ScanOptions {
            batch_size: 25,
            batch_delay: Duration::ZERO,
            test_gate_dir: None,
        },
    )
    .await;

    let diagnostics = sqlx::query_scalar::<_, String>("SELECT message FROM scan_errors")
        .fetch_all(&pool)
        .await
        .unwrap();
    let version = sqlx::query_scalar::<_, i64>("SELECT identifier_version FROM media_files")
        .fetch_optional(&pool)
        .await
        .unwrap();
    assert!(
        version.is_some(),
        "scan produced no Media File row; scan diagnostics: {diagnostics:?}"
    );
    assert_eq!(
        version,
        Some(1),
        "unclassifiable tag must be logged and ignored"
    );
    assert!(
        diagnostics.join("\n").contains("could not be classified"),
        "unreadable tag must be written to the app error log: {diagnostics:?}"
    );
    let raw_observations =
        sqlx::query_scalar::<_, String>("SELECT value_hex FROM media_file_identifier_observations")
            .fetch_all(&pool)
            .await
            .unwrap();
    let unknown_hex = unknown_content
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    assert!(!raw_observations.contains(&unknown_hex));

    let host_id = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = 'host'")
        .fetch_one(&pool)
        .await
        .unwrap();
    let album_id = sqlx::query_scalar::<_, i64>("SELECT album_id FROM tracks LIMIT 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let transport = core_mock();
    let service = MusicBrainzService::with_options(
        pool,
        transport.clone(),
        Arc::new(FakeClock::new()),
        "https://musicbrainz.test/ws/2".into(),
        USER_AGENT.into(),
        Duration::ZERO,
    );
    let baseline = service.baseline(album_id, host_id).await.unwrap();
    assert_eq!(baseline.identifier_imported_file_count, 1);
    assert!(
        baseline
            .diagnostics
            .join("\n")
            .contains("could not be classified"),
        "the app error log must remain visible in the offline baseline"
    );
    let verified = service
        .verify(album_id, host_id, None, false)
        .await
        .unwrap();
    assert!(
        transport.count() > 0,
        "ignored unclassifiable tag must not block explicit verification"
    );
    assert!(!verified.evidence.join("\n").contains("quarantined"));
}

#[cfg(unix)]
#[tokio::test]
async fn io_errors_preserve_existing_library_and_quarantine_identifiers() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let music_dir = temp.path().join("music");
    let data_dir = temp.path().join("data");
    std::fs::create_dir_all(&music_dir).unwrap();
    std::fs::copy(fixture_path("track.flac"), music_dir.join("track.flac")).unwrap();
    let pool = db::open(&data_dir).await.unwrap();
    library::begin_scan(&pool).await.unwrap();
    library::run_scan(
        pool.clone(),
        music_dir.clone(),
        library::ScanOptions {
            batch_size: 25,
            batch_delay: Duration::ZERO,
            test_gate_dir: None,
        },
    )
    .await;
    let (media_file_id, preferred): (i64, Option<i64>) = sqlx::query_as(
        "SELECT mf.id, t.preferred_media_file_id FROM media_files mf \
         JOIN tracks t ON t.id = mf.track_id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(preferred.is_some());

    // Listing still works without traverse permission, but metadata on the child
    // fails with EACCES. This must not look like a confirmed NotFound removal.
    let mut permissions = std::fs::metadata(&music_dir).unwrap().permissions();
    permissions.set_mode(0o400);
    std::fs::set_permissions(&music_dir, permissions).unwrap();
    library::begin_scan(&pool).await.unwrap();
    library::run_scan(
        pool.clone(),
        music_dir.clone(),
        library::ScanOptions {
            batch_size: 25,
            batch_delay: Duration::ZERO,
            test_gate_dir: None,
        },
    )
    .await;
    let mut restore = std::fs::metadata(&music_dir).unwrap().permissions();
    restore.set_mode(0o700);
    std::fs::set_permissions(&music_dir, restore).unwrap();

    let preserved = sqlx::query_as::<_, (i64, Option<i64>, i64)>(
        "SELECT mf.id, t.preferred_media_file_id, mf.identifier_version \
         FROM media_files mf JOIN tracks t ON t.id = mf.track_id",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(
        preserved,
        Some((media_file_id, Some(media_file_id), 2)),
        "transient metadata I/O errors must preserve and quarantine the row"
    );
    let diagnostics = sqlx::query_scalar::<_, String>("SELECT message FROM scan_errors")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(!diagnostics.is_empty());

    sqlx::query("UPDATE media_files SET identifier_version = 1 WHERE id = ?")
        .bind(media_file_id)
        .execute(&pool)
        .await
        .unwrap();
    let mut permissions = std::fs::metadata(&music_dir).unwrap().permissions();
    permissions.set_mode(0o000);
    std::fs::set_permissions(&music_dir, permissions).unwrap();
    library::begin_scan(&pool).await.unwrap();
    library::run_scan(
        pool.clone(),
        music_dir.clone(),
        library::ScanOptions {
            batch_size: 25,
            batch_delay: Duration::ZERO,
            test_gate_dir: None,
        },
    )
    .await;
    let mut restore = std::fs::metadata(&music_dir).unwrap().permissions();
    restore.set_mode(0o700);
    std::fs::set_permissions(&music_dir, restore).unwrap();

    let preserved = sqlx::query_as::<_, (i64, Option<i64>, i64)>(
        "SELECT mf.id, t.preferred_media_file_id, mf.identifier_version \
         FROM media_files mf JOIN tracks t ON t.id = mf.track_id",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert_eq!(
        preserved,
        Some((media_file_id, Some(media_file_id), 2)),
        "directory I/O errors must also preserve and quarantine existing rows"
    );
}

#[tokio::test]
async fn malformed_id3_fixture_preserves_valid_evidence_and_existing_rows() {
    let temp = tempfile::tempdir().unwrap();
    let music_dir = temp.path().join("music");
    let data_dir = temp.path().join("data");
    std::fs::create_dir_all(&music_dir).unwrap();
    let original = std::fs::read(fixture_path("track.mp3")).unwrap();
    let mut ufid = b"http://musicbrainz.org\0".to_vec();
    ufid.extend_from_slice(RECORDING.as_bytes());
    let mut tag = fixture_tag(vec![
        fixture_text("TIT2", "Malformed ID3"),
        fixture_text("TPE1", "Artist"),
        fixture_text("TALB", "Album"),
        fixture_text("TRCK", "1"),
        fixture_text("TPOS", "1"),
        fixture_txxx("MusicBrainz Artist Id", ARTIST.as_bytes()),
        fixture_txxx("MusicBrainz Artist Id", OTHER_ARTIST.as_bytes()),
        fixture_txxx("MusicBrainz Album Id", b"not-a-uuid"),
        fixture_txxx("MusicBrainz Album Id", OTHER_RELEASE.as_bytes()),
        fixture_frame("UFID", &ufid),
        fixture_txxx("MusicBrainz Release Track Id", RELEASE_TRACK.as_bytes()),
        fixture_txxx("MusicBrainz Album Id", RELEASE.as_bytes()),
    ]);
    tag.extend_from_slice(strip_fixture_id3(&original));
    let path = music_dir.join("malformed.mp3");
    std::fs::write(&path, &tag).unwrap();
    let pool = db::open(&data_dir).await.unwrap();
    library::begin_scan(&pool).await.unwrap();
    library::run_scan(
        pool.clone(),
        music_dir.clone(),
        library::ScanOptions {
            batch_size: 25,
            batch_delay: Duration::ZERO,
            test_gate_dir: None,
        },
    )
    .await;
    let state = sqlx::query_scalar::<_, String>("SELECT state FROM scan_status WHERE id = 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(state, "completed");
    let (media_file_id, preferred): (i64, Option<i64>) = sqlx::query_as(
        "SELECT mf.id, t.preferred_media_file_id FROM media_files mf JOIN tracks t ON t.id = mf.track_id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(preferred.is_some());
    let observations = sqlx::query_as::<_, (String, String, i64, String)>(
        "SELECT identifier_kind, value, is_valid, value_hex FROM media_file_identifier_observations \
         WHERE media_file_id = ? ORDER BY value_order",
    )
    .bind(media_file_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        observations
            .iter()
            .any(|row| row.0 == "recording" && row.1 == RECORDING)
    );
    assert!(
        observations
            .iter()
            .any(|row| row.0 == "release_track" && row.1 == RELEASE_TRACK)
    );
    assert!(
        observations
            .iter()
            .any(|row| row.0 == "release" && row.1 == "not-a-uuid" && row.2 == 0)
    );
    let artists: Vec<&str> = observations
        .iter()
        .filter(|row| row.0 == "artist")
        .map(|row| row.1.as_str())
        .collect();
    assert_eq!(artists, vec![ARTIST, OTHER_ARTIST]);
    assert!(
        observations
            .iter()
            .any(|row| row.0 == "release" && row.1 == RELEASE && row.2 == 1)
    );
    assert!(
        observations
            .iter()
            .any(|row| row.0 == "release" && row.1 == OTHER_RELEASE && row.2 == 1)
    );
    {
        let host_id = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = 'host'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let album_id = sqlx::query_scalar::<_, i64>("SELECT album_id FROM tracks LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
        let service = MusicBrainzService::with_options(
            pool.clone(),
            core_mock(),
            Arc::new(FakeClock::new()),
            "https://musicbrainz.test/ws/2".into(),
            USER_AGENT.into(),
            Duration::ZERO,
        );
        let baseline = service.baseline(album_id, host_id).await.unwrap();
        let conflicts = baseline.conflicts.join("\n");
        assert!(conflicts.contains("conflicting Release MBIDs"));
        assert!(conflicts.contains(RELEASE));
        assert!(conflicts.contains(OTHER_RELEASE));
    }

    // A catastrophic frame-size error must not delete or replace the prior snapshot.
    let previous_observations = observations.clone();
    std::thread::sleep(Duration::from_millis(20));
    let mut corrupted = std::fs::read(&path).unwrap();
    corrupted[14..18].fill(0x7f);
    std::fs::write(&path, corrupted).unwrap();
    library::begin_scan(&pool).await.unwrap();
    library::run_scan(
        pool.clone(),
        music_dir.clone(),
        library::ScanOptions {
            batch_size: 25,
            batch_delay: Duration::ZERO,
            test_gate_dir: None,
        },
    )
    .await;
    let (preserved_id, preserved_preferred): (i64, Option<i64>) = sqlx::query_as(
        "SELECT mf.id, t.preferred_media_file_id FROM media_files mf JOIN tracks t ON t.id = mf.track_id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(preserved_id, media_file_id);
    assert!(preserved_preferred.is_some());
    let preserved_observations = sqlx::query_as::<_, (String, String, i64, String)>(
        "SELECT identifier_kind, value, is_valid, value_hex FROM media_file_identifier_observations \
         WHERE media_file_id = ? ORDER BY value_order",
    )
    .bind(media_file_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(preserved_observations, previous_observations);
    let version =
        sqlx::query_scalar::<_, i64>("SELECT identifier_version FROM media_files WHERE id = ?")
            .bind(media_file_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        version, 2,
        "partial import is distinct from completed import"
    );
    let host_id = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = 'host'")
        .fetch_one(&pool)
        .await
        .unwrap();
    let album_id = sqlx::query_scalar::<_, i64>("SELECT album_id FROM tracks LIMIT 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let service = MusicBrainzService::with_options(
        pool.clone(),
        core_mock(),
        Arc::new(FakeClock::new()),
        "https://musicbrainz.test/ws/2".into(),
        USER_AGENT.into(),
        Duration::ZERO,
    );
    let baseline = service.baseline(album_id, host_id).await.unwrap();
    assert_eq!(baseline.identifier_incomplete_file_count, 1);
    assert!(
        baseline.diagnostics.join("\n").contains("ID3 frame"),
        "new structural diagnostics must persist visibly: {:?}",
        baseline.diagnostics
    );
}

#[tokio::test]
async fn malformed_vorbis_fixture_preserves_raw_diagnostics_and_quarantines_import() {
    let temp = tempfile::tempdir().unwrap();
    let music_dir = temp.path().join("music");
    let data_dir = temp.path().join("data");
    std::fs::create_dir_all(&music_dir).unwrap();
    let original = std::fs::read(fixture_path("track.flac")).unwrap();
    let comments = vec![
        fixture_vorbis_comment("TITLE", b"Malformed Vorbis"),
        fixture_vorbis_comment("ARTIST", b"Artist"),
        fixture_vorbis_comment("ALBUM", b"Album"),
        fixture_vorbis_comment("TRACKNUMBER", b"1"),
        fixture_vorbis_comment("DISCNUMBER", b"1"),
        fixture_vorbis_comment("MUSICBRAINZ_TRACKID", RECORDING.as_bytes()),
        fixture_vorbis_comment("MUSICBRAINZ_RELEASETRACKID", RELEASE_TRACK.as_bytes()),
        fixture_vorbis_comment("MUSICBRAINZ_ARTISTID", ARTIST.as_bytes()),
        fixture_vorbis_comment("MUSICBRAINZ_ARTISTID", OTHER_ARTIST.as_bytes()),
        fixture_vorbis_comment("MUSICBRAINZ_ALBUMID", RELEASE.as_bytes()),
        fixture_vorbis_comment("MUSICBRAINZ_ALBUMID", OTHER_RELEASE.as_bytes()),
        fixture_vorbis_comment("MUSICBRAINZ_ALBUMID", b"not-a-uuid"),
        fixture_vorbis_comment("MUSICBRAINZ_WORKID", OTHER_ARTIST.as_bytes()),
        fixture_vorbis_comment("MUSICBRAINZ_WORKID", b"bad\xff"),
        b"MUSICBRAINZ_ALBUMID".to_vec(),
        b"MUSICBRAINZ_\xff=secret".to_vec(),
    ];
    let path = music_dir.join("malformed.flac");
    std::fs::write(&path, fixturize_flac_comments(&original, &comments)).unwrap();
    let pool = db::open(&data_dir).await.unwrap();
    library::begin_scan(&pool).await.unwrap();
    library::run_scan(
        pool.clone(),
        music_dir.clone(),
        library::ScanOptions {
            batch_size: 25,
            batch_delay: Duration::ZERO,
            test_gate_dir: None,
        },
    )
    .await;
    let observations = sqlx::query_as::<_, (String, String, i64, String, String)>(
        "SELECT identifier_kind, value, is_valid, value_hex, validation_error \
         FROM media_file_identifier_observations ORDER BY value_order",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        observations
            .iter()
            .any(|row| row.0 == "recording" && row.1 == RECORDING && row.2 == 1)
    );
    let malformed = observations
        .iter()
        .find(|row| row.0 == "work" && row.3.ends_with("ff"))
        .expect("non-UTF-8 raw observation");
    assert_eq!(malformed.2, 0);
    assert!(malformed.4.contains("non-UTF-8"));
    assert!(
        observations
            .iter()
            .any(|row| row.0 == "release" && row.1 == RELEASE && row.2 == 1)
    );
    assert!(
        observations
            .iter()
            .any(|row| row.0 == "release" && row.1 == OTHER_RELEASE && row.2 == 1)
    );
    assert!(
        observations
            .iter()
            .any(|row| { row.0 == "release" && row.1.is_empty() && row.4.contains("separator") }),
        "missing separator must retain a malformed identifier observation"
    );
    assert!(
        observations.iter().any(|row| {
            row.0 == "unparsed" && row.3.contains("ff") && row.4.contains("non-UTF-8")
        }),
        "non-UTF-8 key must retain its raw field as a diagnostic"
    );
    let host_id = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = 'host'")
        .fetch_one(&pool)
        .await
        .unwrap();
    let album_id = sqlx::query_scalar::<_, i64>("SELECT album_id FROM tracks LIMIT 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let transport = core_mock();
    let service = MusicBrainzService::with_options(
        pool.clone(),
        transport.clone(),
        Arc::new(FakeClock::new()),
        "https://musicbrainz.test/ws/2".into(),
        USER_AGENT.into(),
        Duration::ZERO,
    );
    let baseline = service.baseline(album_id, host_id).await.unwrap();
    assert_eq!(baseline.identifier_incomplete_file_count, 1);
    let conflicts = baseline.conflicts.join("\n");
    assert!(conflicts.contains("malformed.flac") && conflicts.contains("quarantined"));
    assert!(
        !conflicts.contains("conflicting Release MBIDs"),
        "quarantined declarations are not current conflicts: {conflicts}"
    );
    let diagnostics = baseline.diagnostics.join("\n");
    assert!(diagnostics.contains("non-UTF-8"), "{diagnostics}");
    assert!(diagnostics.contains("separator"), "{diagnostics}");
    let verified = service
        .verify(album_id, host_id, None, false)
        .await
        .unwrap();
    assert_eq!(verified.state, "conflict");
    assert_eq!(transport.count(), 0);
}

#[tokio::test]
async fn complete_vorbis_valid_conflicting_releases_are_visible() {
    let temp = tempfile::tempdir().unwrap();
    let music_dir = temp.path().join("music");
    let data_dir = temp.path().join("data");
    std::fs::create_dir_all(&music_dir).unwrap();
    let original = std::fs::read(fixture_path("track.flac")).unwrap();
    let comments = vec![
        fixture_vorbis_comment("TITLE", b"Song"),
        fixture_vorbis_comment("ARTIST", b"Artist"),
        fixture_vorbis_comment("ALBUM", b"Album"),
        fixture_vorbis_comment("TRACKNUMBER", b"1"),
        fixture_vorbis_comment("DISCNUMBER", b"1"),
        fixture_vorbis_comment("MUSICBRAINZ_ALBUMID", RELEASE.as_bytes()),
        fixture_vorbis_comment("MUSICBRAINZ_ALBUMID", OTHER_RELEASE.as_bytes()),
    ];
    std::fs::write(
        music_dir.join("conflict.flac"),
        fixturize_flac_comments(&original, &comments),
    )
    .unwrap();
    let pool = db::open(&data_dir).await.unwrap();
    library::begin_scan(&pool).await.unwrap();
    library::run_scan(
        pool.clone(),
        music_dir,
        library::ScanOptions {
            batch_size: 25,
            batch_delay: Duration::ZERO,
            test_gate_dir: None,
        },
    )
    .await;
    let host_id = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = 'host'")
        .fetch_one(&pool)
        .await
        .unwrap();
    let album_id = sqlx::query_scalar::<_, i64>("SELECT album_id FROM tracks LIMIT 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let service = MusicBrainzService::with_options(
        pool,
        core_mock(),
        Arc::new(FakeClock::new()),
        "https://musicbrainz.test/ws/2".into(),
        USER_AGENT.into(),
        Duration::ZERO,
    );
    let baseline = service.baseline(album_id, host_id).await.unwrap();
    assert_eq!(baseline.identifier_imported_file_count, 1);
    assert_eq!(baseline.identifier_incomplete_file_count, 0);
    let conflicts = baseline.conflicts.join("\n");
    assert!(
        conflicts.contains("conflicting Release MBIDs"),
        "{conflicts}"
    );
    assert!(conflicts.contains(RELEASE));
    assert!(conflicts.contains(OTHER_RELEASE));
}

#[tokio::test]
async fn supplementary_is_unused_in_mix_candidates_explanations_and_saved_contents() {
    let fixture = PilotFixture::new(true).await;
    fixture.add_second_album().await;
    let mix_id = fixture.seed_mix_play().await;
    let weights = MixWeights::default();
    let cache = MixCache::new();
    let generation = DailyGenerationTime {
        day: "2026-12-26".to_string(),
        now: DateTime::parse_from_rfc3339("2026-12-26T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc),
    };
    let before = daily_candidates_at(
        &fixture.pool,
        &cache,
        fixture.host_id,
        &weights,
        true,
        false,
        &generation,
    )
    .await
    .unwrap();
    assert_eq!(before.len(), 4);
    assert!(before.iter().all(|candidate| !candidate.tracks.is_empty()));
    let saved_before = load_saved_mix(&fixture.pool, mix_id, fixture.host_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved_before.mix_play_count, 1);
    let stored_before = stored_mix_snapshot(&fixture.pool, mix_id).await;
    let product_before = fixture.product_snapshot().await;
    assert!(
        product_before["mix_play_ownership"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row[5] == json!(mix_id))),
        "supplementary non-use proof must include the saved Mix's actual Mix Play"
    );

    let service = fixture.service(core_mock(), Arc::new(FakeClock::new()), Duration::ZERO);
    service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await
        .unwrap();

    // A fresh cache forces actual recalculation; this is not a cache-hit comparison.
    let after = daily_candidates_at(
        &fixture.pool,
        &MixCache::new(),
        fixture.host_id,
        &weights,
        true,
        false,
        &generation,
    )
    .await
    .unwrap();
    assert_eq!(
        candidate_snapshot(&after),
        candidate_snapshot(&before),
        "supplementary data changed Mix ranking, candidates, or explanations"
    );
    let saved_after = load_saved_mix(&fixture.pool, mix_id, fixture.host_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved_snapshot(&saved_after), saved_snapshot(&saved_before));
    let stored_after = stored_mix_snapshot(&fixture.pool, mix_id).await;
    assert_eq!(
        stored_after, stored_before,
        "supplementary data changed immutable saved-Mix contents"
    );
    assert_eq!(
        fixture.product_snapshot().await,
        product_before,
        "supplementary caching changed identity, listening, Mix Play ownership, or saved Mixes"
    );
    let saved_rendered = saved_snapshot(&saved_after).to_string();
    assert!(!saved_rendered.contains("4.73"));
    assert!(!saved_rendered.contains("918273"));
    let stored_rendered = stored_after.to_string();
    assert!(!stored_rendered.contains("4.73"));
    assert!(!stored_rendered.contains("918273"));
    let rendered = candidate_snapshot(&after).to_string();
    assert!(!rendered.contains("secret-supplementary-tag"));
    assert!(!rendered.contains("Secret Supplementary Genre"));
    assert!(!rendered.contains("secret supplementary annotation"));
    assert!(!rendered.contains("4.73"));
    assert!(!rendered.contains("918273"));
}

#[tokio::test]
async fn expired_transient_generation_also_fetches_instead_of_resurrecting_success() {
    let fixture = PilotFixture::new(false).await;
    let (second_album, _, _) = fixture.add_second_album().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let transport = {
        let calls = calls.clone();
        Arc::new(MockTransport::new(move |request| {
            let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
            if matches!(call, 2 | 3) {
                let mut response = response(request, 503, format!("transient-{call}"));
                response.headers.push(("Retry-After".into(), "0".into()));
                Ok(response)
            } else {
                Ok(response(request, 200, format!("raw-version-{call}")))
            }
        }))
    };
    let service = fixture.service(transport, Arc::new(FakeClock::new()), Duration::ZERO);
    service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await
        .unwrap();
    service
        .cache_supplementary(
            second_album,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await
        .unwrap();
    let failed = service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            true,
        )
        .await;
    assert!(matches!(failed, Err(MusicBrainzError::Transient { .. })));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    let refreshed = service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await
        .unwrap();
    assert_eq!(
        refreshed.version, 4,
        "expired transient generation fetches a new version"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    let other = service
        .cache_supplementary(
            second_album,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await
        .unwrap();
    assert_eq!(other.version, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}

fn fixture_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unrelated_diagnostics_do_not_block_verification() {
    let fixture = PilotFixture::new(true).await;
    fixture
        .add_observation(
            fixture.media_file_id,
            20,
            "unparsed",
            "unrelated diagnostic",
            false,
        )
        .await;
    let service = fixture.service(core_mock(), Arc::new(FakeClock::new()), Duration::ZERO);
    let baseline = service
        .baseline(fixture.album_id, fixture.host_id)
        .await
        .unwrap();
    assert!(
        !baseline
            .conflicts
            .join("\n")
            .contains("unrelated diagnostic")
    );
    let verified = service
        .verify(fixture.album_id, fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(verified.state, "confirmed");
    let app = start_app(&fixture, service).await;
    let page = get(&app, &format!("/albums/{}/musicbrainz", fixture.album_id));
    assert_eq!(page.status, 200);
    assert!(page.body.contains("diagnostic"));
    assert!(page.body.contains("data-state=\"confirmed\""));
}

#[tokio::test]
async fn incomplete_identifier_snapshots_are_quarantined_and_block_verification() {
    let fixture = PilotFixture::new(true).await;
    let incomplete_media_file_id = sqlx::query(
        "INSERT INTO media_files (track_id, path, identity_diagnostic, file_size, modified_ns, \
         fidelity_rank, genres_version, identifier_version, content_sha256) \
         VALUES (?, 'partial.flac', 'malformed supported identifier', 1234, 5678, 1, 1, 2, 'partial')",
    )
    .bind(fixture.track_id)
    .execute(&fixture.pool)
    .await
    .unwrap()
    .last_insert_rowid();
    fixture
        .add_observation(incomplete_media_file_id, 0, "release", OTHER_RELEASE, true)
        .await;
    fixture
        .add_observation(incomplete_media_file_id, 1, "release", "not-a-uuid", false)
        .await;

    let transport = core_mock();
    let service = fixture.service(
        transport.clone(),
        Arc::new(FakeClock::new()),
        Duration::ZERO,
    );
    let baseline = service
        .baseline(fixture.album_id, fixture.host_id)
        .await
        .unwrap();
    let conflicts = baseline.conflicts.join("\n");
    assert!(
        conflicts.contains("partial.flac") && conflicts.contains("quarantined"),
        "incomplete import must be visible: {conflicts}"
    );
    assert!(
        !conflicts.contains("conflicting Release MBIDs"),
        "quarantined snapshots must not drive current conflicts: {conflicts}"
    );
    assert_eq!(baseline.mbid_file_coverage, 1);
    assert_eq!(baseline.malformed_identifier_count, 0);
    let partial = baseline
        .files
        .iter()
        .find(|file| file.media_file_id == incomplete_media_file_id)
        .unwrap();
    assert!(
        partial
            .observations
            .iter()
            .all(|observation| observation.state == "quarantined")
    );
    assert!(
        partial.scanned_at.is_none(),
        "incomplete imports must not inherit a fabricated identifier scan time"
    );

    let verified = service
        .verify(fixture.album_id, fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(verified.state, "conflict");
    assert!(
        verified.evidence.join("\n").contains("partial.flac")
            && verified.evidence.join("\n").contains("quarantined")
    );
    assert_eq!(
        transport.count(),
        0,
        "incomplete evidence must not select or fetch a Release"
    );
}

#[tokio::test]
async fn exact_duration_and_credit_evidence_is_independent_and_required() {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Mutation {
        Control,
        MissingReleaseTrackDuration,
        NonPositiveReleaseTrackDuration,
        MissingFetchedRecordingDuration,
        NonPositiveFetchedRecordingDuration,
        MissingReleaseTrackCredits,
        MissingFetchedRecordingCredits,
        MismatchedReleaseTrackDuration,
        MismatchedFetchedRecordingDuration,
        MismatchedReleaseTrackCredits,
        MismatchedFetchedRecordingCredits,
    }

    let cases = [
        (Mutation::Control, "confirmed", ""),
        (
            Mutation::MissingReleaseTrackDuration,
            "conflict",
            "Release Track duration evidence is missing",
        ),
        (
            Mutation::NonPositiveReleaseTrackDuration,
            "conflict",
            "Release Track duration evidence is not positive",
        ),
        (
            Mutation::MissingFetchedRecordingDuration,
            "conflict",
            "fetched Recording duration evidence is missing",
        ),
        (
            Mutation::NonPositiveFetchedRecordingDuration,
            "conflict",
            "fetched Recording duration evidence is not positive",
        ),
        (
            Mutation::MissingReleaseTrackCredits,
            "conflict",
            "Release Track credit evidence is missing",
        ),
        (
            Mutation::MissingFetchedRecordingCredits,
            "conflict",
            "fetched Recording credit evidence is missing",
        ),
        (
            Mutation::MismatchedReleaseTrackDuration,
            "conflict",
            "Release Track duration mismatch",
        ),
        (
            Mutation::MismatchedFetchedRecordingDuration,
            "conflict",
            "fetched Recording duration mismatch",
        ),
        (
            Mutation::MismatchedReleaseTrackCredits,
            "conflict",
            "Release Track ordered Artist credits mismatch",
        ),
        (
            Mutation::MismatchedFetchedRecordingCredits,
            "conflict",
            "fetched Recording ordered Artist credits mismatch",
        ),
    ];

    for (mutation, expected_state, expected_evidence) in cases {
        let fixture = PilotFixture::new(true).await;
        let transport = Arc::new(MockTransport::new(move |request| {
            let url = request.url.as_str();
            if url.contains(&format!("/release/{RELEASE}")) {
                let mut value: Value = serde_json::from_str(&release_json(
                    RELEASE,
                    RELEASE_TRACK,
                    RECORDING,
                    "Album",
                    "Song",
                    1,
                    180_000,
                    false,
                ))
                .unwrap();
                let track = &mut value["media"][0]["tracks"][0];
                match mutation {
                    Mutation::MissingReleaseTrackDuration => {
                        track.as_object_mut().unwrap().remove("length");
                    }
                    Mutation::NonPositiveReleaseTrackDuration => track["length"] = json!(0),
                    Mutation::MissingReleaseTrackCredits => {
                        track["artist-credit"] = json!([]);
                    }
                    Mutation::MismatchedReleaseTrackDuration => {
                        track["length"] = json!(190_000);
                    }
                    Mutation::MismatchedReleaseTrackCredits => {
                        track["artist-credit"][0]["name"] =
                            Value::String("Release Track Credit".into());
                    }
                    Mutation::NonPositiveFetchedRecordingDuration => {
                        track["recording"]["length"] = json!(0);
                    }
                    Mutation::MismatchedFetchedRecordingDuration => {
                        track["recording"]["length"] = json!(190_000);
                    }
                    Mutation::MismatchedFetchedRecordingCredits => {
                        track["recording"]["artist-credit"][0]["name"] =
                            Value::String("Fetched Recording Credit".into());
                    }
                    _ => {}
                }
                Ok(response(request, 200, value.to_string()))
            } else if url.contains(&format!("/recording/{RECORDING}")) {
                let mut value: Value = serde_json::from_str(&recording_json(RECORDING)).unwrap();
                match mutation {
                    Mutation::MissingFetchedRecordingDuration => {
                        value.as_object_mut().unwrap().remove("length");
                    }
                    Mutation::NonPositiveFetchedRecordingDuration => {
                        value["length"] = json!(0);
                    }
                    Mutation::MissingFetchedRecordingCredits => {
                        value["artist-credit"] = json!([]);
                    }
                    Mutation::MismatchedFetchedRecordingDuration => {
                        value["length"] = json!(190_000);
                    }
                    Mutation::MismatchedFetchedRecordingCredits => {
                        value["artist-credit"][0]["name"] =
                            Value::String("Fetched Recording Credit".into());
                    }
                    _ => {}
                }
                Ok(response(request, 200, value.to_string()))
            } else if url.contains(&format!("/artist/{ARTIST}")) {
                Ok(response(request, 200, artist_json()))
            } else {
                Ok(response(request, 404, "{}".into()))
            }
        }));
        let service = fixture.service(transport, Arc::new(FakeClock::new()), Duration::ZERO);
        let verified = service
            .verify(fixture.album_id, fixture.host_id, None, false)
            .await
            .unwrap();
        assert_eq!(
            verified.state, expected_state,
            "{mutation:?}: {:?}",
            verified.evidence
        );

        if mutation == Mutation::Control {
            let core = &verified.tracks[0].core_fields;
            for (label, value) in [
                ("duration ms", "180000"),
                ("recording duration ms", "180000"),
                ("artist credits", "Artist"),
                ("recording artist credits", "Artist"),
            ] {
                assert!(
                    core.iter()
                        .any(|field| field.label == label && field.value == value),
                    "missing direct core field {label}={value}: {core:?}"
                );
            }
            assert!(
                core.iter().all(|field| !field.value.contains("supporting")),
                "supporting evidence must not replace direct evidence: {core:?}"
            );
        } else {
            assert_eq!(verified.tracks[0].state, "conflict", "{mutation:?}");
            assert!(
                verified.tracks[0]
                    .evidence
                    .iter()
                    .any(|issue| issue.contains(expected_evidence)),
                "{mutation:?} lacked {expected_evidence:?}: {:?}",
                verified.tracks[0].evidence
            );
        }
    }
}

#[tokio::test]
async fn recording_credit_names_and_joinphrases_are_compared() {
    for (field, changed, expected) in [
        ("joinphrase", " & ", "joinphrases"),
        ("name", "Different Credited Name", "credited names"),
    ] {
        let fixture = PilotFixture::new(true).await;
        let transport = Arc::new(MockTransport::new(move |request| {
            let url = request.url.as_str();
            if url.contains(&format!("/release/{RELEASE}")) {
                Ok(response(
                    request,
                    200,
                    release_json(
                        RELEASE,
                        RELEASE_TRACK,
                        RECORDING,
                        "Album",
                        "Song",
                        1,
                        180_000,
                        false,
                    ),
                ))
            } else if url.contains(&format!("/recording/{RECORDING}")) {
                let mut value: Value = serde_json::from_str(&recording_json(RECORDING)).unwrap();
                value["artist-credit"][0][field] = Value::String(changed.into());
                Ok(response(request, 200, value.to_string()))
            } else if url.contains(&format!("/artist/{ARTIST}")) {
                Ok(response(request, 200, artist_json()))
            } else {
                Ok(response(request, 404, "{}".into()))
            }
        }));
        let service = fixture.service(transport, Arc::new(FakeClock::new()), Duration::ZERO);
        let verified = service
            .verify(fixture.album_id, fixture.host_id, None, false)
            .await
            .unwrap();
        assert_eq!(verified.state, "conflict", "field {field}");
        assert!(
            verified
                .evidence
                .iter()
                .any(|issue| issue.contains(expected)),
            "field {field} lacked {expected:?}: {:?}",
            verified.evidence
        );
    }
}

#[tokio::test]
async fn malformed_remote_ids_store_visible_conflict_and_demote_tracks() {
    let fixture = PilotFixture::new(true).await;
    let valid_service = fixture.service(core_mock(), Arc::new(FakeClock::new()), Duration::ZERO);
    let confirmed = valid_service
        .verify(fixture.album_id, fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(confirmed.state, "confirmed");

    let malformed_transport = Arc::new(MockTransport::new(|request| {
        let url = request.url.as_str();
        if url.contains(&format!("/release/{RELEASE}")) {
            let mut value: Value = serde_json::from_str(&release_json(
                RELEASE,
                RELEASE_TRACK,
                RECORDING,
                "Album",
                "Song",
                1,
                180_000,
                false,
            ))
            .unwrap();
            value["media"][0]["tracks"][0]["recording"]["id"] =
                Value::String("bad-recording".into());
            value["media"][0]["tracks"][0]["recording"]["artist-credit"][0]["artist"]["id"] =
                Value::String("bad-artist".into());
            value["artist-credit"][0]["artist"]["id"] = Value::String("bad-artist".into());
            Ok(response(request, 200, value.to_string()))
        } else {
            Ok(response(request, 404, "{}".into()))
        }
    }));
    let malformed_service = fixture.service(
        malformed_transport.clone(),
        Arc::new(FakeClock::new()),
        Duration::ZERO,
    );
    let conflict = malformed_service
        .verify(fixture.album_id, fixture.host_id, None, true)
        .await
        .unwrap();
    assert_eq!(conflict.state, "conflict");
    assert!(
        conflict
            .tracks
            .iter()
            .all(|track| track.state == "conflict")
    );
    assert_eq!(malformed_transport.count(), 3);
    assert!(
        malformed_transport
            .requests()
            .iter()
            .all(|request| !request.url.contains("bad-recording")
                && !request.url.contains("bad-artist")),
        "malformed related IDs are never fetched"
    );
    let run_state = sqlx::query_scalar::<_, String>(
        "SELECT state FROM musicbrainz_verification_runs ORDER BY id DESC LIMIT 1",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(run_state, "conflict");
}

#[tokio::test]
async fn repeated_recording_with_unique_positions_can_form_one_to_one_mapping() {
    let fixture = PilotFixture::new(true).await;
    let second_track_id = fixture.add_track_to_album("Song", 2, 180_000).await;
    let second_media_file_id =
        sqlx::query_scalar::<_, i64>("SELECT id FROM media_files WHERE track_id = ?")
            .bind(second_track_id)
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    sqlx::query(
        "DELETE FROM media_file_identifier_observations \
         WHERE media_file_id = ? AND identifier_kind = 'release_track'",
    )
    .bind(fixture.media_file_id)
    .execute(&fixture.pool)
    .await
    .unwrap();
    fixture
        .add_observation(second_media_file_id, 0, "recording", RECORDING, true)
        .await;
    let release_track_declarations = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM media_file_identifier_observations o \
         JOIN media_files mf ON mf.id = o.media_file_id \
         WHERE mf.track_id IN (?, ?) AND o.identifier_kind = 'release_track'",
    )
    .bind(fixture.track_id)
    .bind(second_track_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        release_track_declarations, 0,
        "fixture must exercise Recording-only selection"
    );
    let transport = Arc::new(MockTransport::new(|request| {
        let url = request.url.as_str();
        if url.contains(&format!("/release/{RELEASE}")) {
            let mut value: Value = serde_json::from_str(&release_json(
                RELEASE,
                RELEASE_TRACK,
                RECORDING,
                "Album",
                "Song",
                1,
                180_000,
                true,
            ))
            .unwrap();
            let second = &mut value["media"][0]["tracks"][1];
            second["id"] = Value::String(OTHER_RELEASE_TRACK.into());
            second["position"] = json!(2);
            second["title"] = Value::String("Song".into());
            second["length"] = json!(180_000);
            second["recording"]["id"] = Value::String(RECORDING.into());
            second["recording"]["title"] = Value::String("Song".into());
            second["recording"]["length"] = json!(180_000);
            second["recording"]["isrcs"] = json!([ISRC]);
            Ok(response(request, 200, value.to_string()))
        } else if url.contains(&format!("/recording/{RECORDING}")) {
            Ok(response(request, 200, recording_json(RECORDING)))
        } else if url.contains(&format!("/artist/{ARTIST}")) {
            Ok(response(request, 200, artist_json()))
        } else {
            Ok(response(request, 404, "{}".into()))
        }
    }));
    let service = fixture.service(transport, Arc::new(FakeClock::new()), Duration::ZERO);
    let verified = service
        .verify(fixture.album_id, fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(verified.state, "confirmed", "{:?}", verified.evidence);
    assert_eq!(verified.tracks.len(), 2);
    assert!(
        verified.tracks.iter().all(|track| {
            track.state == "confirmed" && track.recording_mbid.as_deref() == Some(RECORDING)
        }),
        "each Recording-only declaration must map by its own exact position: {:?}",
        verified.tracks
    );
}

#[tokio::test]
async fn duplicate_medium_and_nonpositive_positions_are_rejected() {
    let fixture = PilotFixture::new(true).await;
    fixture.add_track_to_album("Song", 2, 180_000).await;
    let transport = Arc::new(MockTransport::new(|request| {
        let url = request.url.as_str();
        if url.contains(&format!("/release/{RELEASE}")) {
            let mut value: Value = serde_json::from_str(&release_json(
                RELEASE,
                RELEASE_TRACK,
                RECORDING,
                "Album",
                "Song",
                1,
                180_000,
                false,
            ))
            .unwrap();
            let mut second_medium = value["media"][0].clone();
            second_medium["tracks"][0]["id"] = Value::String(OTHER_RELEASE_TRACK.into());
            second_medium["tracks"][0]["position"] = json!(2);
            second_medium["tracks"][0]["recording"]["id"] = Value::String(OTHER_RECORDING.into());
            value["media"].as_array_mut().unwrap().push(second_medium);
            Ok(response(request, 200, value.to_string()))
        } else if url.contains(&format!("/recording/{RECORDING}")) {
            Ok(response(request, 200, recording_json(RECORDING)))
        } else if url.contains(&format!("/recording/{OTHER_RECORDING}")) {
            Ok(response(request, 200, recording_json(OTHER_RECORDING)))
        } else if url.contains(&format!("/artist/{ARTIST}")) {
            Ok(response(request, 200, artist_json()))
        } else {
            Ok(response(request, 404, "{}".into()))
        }
    }));
    let service = fixture.service(transport, Arc::new(FakeClock::new()), Duration::ZERO);
    let duplicate = service
        .verify(fixture.album_id, fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(duplicate.state, "conflict");
    assert!(
        duplicate
            .evidence
            .iter()
            .any(|issue| issue.contains("duplicate Release medium position"))
    );

    let zero_fixture = PilotFixture::new(true).await;
    sqlx::query("UPDATE tracks SET disc_number = 0, track_number = 0 WHERE id = ?")
        .bind(zero_fixture.track_id)
        .execute(&zero_fixture.pool)
        .await
        .unwrap();
    let zero_transport = Arc::new(MockTransport::new(|request| {
        let url = request.url.as_str();
        if url.contains(&format!("/release/{RELEASE}")) {
            let mut value: Value = serde_json::from_str(&release_json(
                RELEASE,
                RELEASE_TRACK,
                RECORDING,
                "Album",
                "Song",
                0,
                180_000,
                false,
            ))
            .unwrap();
            value["media"][0]["position"] = json!(0);
            Ok(response(request, 200, value.to_string()))
        } else if url.contains(&format!("/recording/{RECORDING}")) {
            Ok(response(request, 200, recording_json(RECORDING)))
        } else if url.contains(&format!("/artist/{ARTIST}")) {
            Ok(response(request, 200, artist_json()))
        } else {
            Ok(response(request, 404, "{}".into()))
        }
    }));
    let zero_service =
        zero_fixture.service(zero_transport, Arc::new(FakeClock::new()), Duration::ZERO);
    let zero = zero_service
        .verify(zero_fixture.album_id, zero_fixture.host_id, None, false)
        .await
        .unwrap();
    assert_eq!(zero.state, "conflict");
    assert!(
        zero.evidence
            .iter()
            .any(|issue| issue.contains("not positive"))
    );
}

#[tokio::test]
async fn multiple_valid_catalog_numbers_are_compared_not_automatic_conflicts() {
    for (remote_catalogs, expected_state) in [
        (vec!["CAT-A", "CAT-B"], "confirmed"),
        (vec!["CAT-A"], "conflict"),
    ] {
        let fixture = PilotFixture::new(true).await;
        fixture
            .add_observation(fixture.media_file_id, 20, "catalog_number", "CAT-A", true)
            .await;
        fixture
            .add_observation(fixture.media_file_id, 21, "catalog_number", "CAT-B", true)
            .await;
        let remote_catalogs = remote_catalogs.clone();
        let transport = Arc::new(MockTransport::new(move |request| {
            let url = request.url.as_str();
            if url.contains(&format!("/release/{RELEASE}")) {
                let mut value: Value = serde_json::from_str(&release_json(
                    RELEASE,
                    RELEASE_TRACK,
                    RECORDING,
                    "Album",
                    "Song",
                    1,
                    180_000,
                    false,
                ))
                .unwrap();
                value["labels"] = Value::Array(
                    remote_catalogs
                        .iter()
                        .map(|catalog| {
                            json!({"catalog-number": catalog,
                                "label": {"id": ARTIST, "name": "Label"}})
                        })
                        .collect(),
                );
                Ok(response(request, 200, value.to_string()))
            } else if url.contains(&format!("/recording/{RECORDING}")) {
                Ok(response(request, 200, recording_json(RECORDING)))
            } else if url.contains(&format!("/artist/{ARTIST}")) {
                Ok(response(request, 200, artist_json()))
            } else {
                Ok(response(request, 404, "{}".into()))
            }
        }));
        let service = fixture.service(transport, Arc::new(FakeClock::new()), Duration::ZERO);
        let verified = service
            .verify(fixture.album_id, fixture.host_id, None, false)
            .await
            .unwrap();
        assert_eq!(verified.state, expected_state, "{:?}", verified.evidence);
    }
}

#[tokio::test]
async fn provider_cooldown_survives_purge_and_restart() {
    let fixture = PilotFixture::new(false).await;
    let (second_album, _, _) = fixture.add_second_album().await;
    let transport = Arc::new(MockTransport::new(|request| {
        let mut response = response(request, 503, "retry".into());
        response.headers.push(("Retry-After".into(), "2".into()));
        Ok(response)
    }));
    let clock = Arc::new(FakeClock::new());
    let first_service = fixture.service(transport.clone(), clock.clone(), Duration::ZERO);
    let failed = first_service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await;
    assert!(matches!(failed, Err(MusicBrainzError::Transient { .. })));
    assert_eq!(transport.count(), 2);
    first_service.purge(fixture.album_id).await.unwrap();
    drop(first_service);

    let restarted = fixture.service(transport.clone(), clock, Duration::ZERO);
    let blocked = restarted
        .search(second_album, fixture.host_id, "Album", false)
        .await;
    assert!(matches!(blocked, Err(MusicBrainzError::Transient { .. })));
    assert_eq!(
        transport.count(),
        2,
        "purge/restart cannot reset provider cooldown"
    );
    let durable =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM musicbrainz_provider_retry_state")
            .fetch_one(&fixture.pool)
            .await
            .unwrap();
    assert_eq!(durable, 1);
}

#[cfg(unix)]
#[tokio::test]
async fn partial_curl_response_preserves_status_body_and_truthful_provenance() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let script = temp.path().join("partial-curl.sh");
    std::fs::write(
        &script,
        r#"#!/bin/sh
header=
body=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --dump-header) header=$2; shift 2;;
    --output) body=$2; shift 2;;
    *) shift;;
  esac
done
printf 'HTTP/1.1 200 OK\r\nRetry-After: 2\r\n\r\n' > "$header"
printf '{"id":"partial"' > "$body"
printf '200\nhttps://musicbrainz.test/partial\n'
exit 28
"#,
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&script).unwrap().permissions();
    permissions.set_mode(0o700);
    std::fs::set_permissions(&script, permissions).unwrap();
    let transport = Arc::new(CurlTransport::new(script.to_string_lossy().into_owned()));
    let request = TransportRequest {
        url: "https://musicbrainz.test/partial".into(),
        user_agent: USER_AGENT.into(),
    };
    let partial = transport.get(request).unwrap();
    assert_eq!(partial.status, 200);
    assert!(partial.response_started);
    assert!(partial.transport_error.is_some());
    assert_eq!(partial.body, br#"{"id":"partial""#);
    assert_eq!(partial.header("Retry-After"), Some("2"));

    let fixture = PilotFixture::new(false).await;
    let service = fixture.service(transport, Arc::new(FakeClock::new()), Duration::ZERO);
    let result = service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await;
    assert!(matches!(result, Err(MusicBrainzError::Transient { .. })));
    let row = sqlx::query_as::<_, (i64, Vec<u8>, String, String, String, String)>(
        "SELECT http_status, raw_body, license_class, modification, provenance_json, response_kind \
         FROM musicbrainz_raw_responses ORDER BY version DESC LIMIT 1",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(row.0, 200);
    assert_eq!(row.1, br#"{"id":"partial""#);
    assert_eq!(row.2, "CC-BY-NC-SA-3.0");
    assert!(row.3.contains("response began"));
    assert_eq!(row.5, "transient");
    let license_url = sqlx::query_scalar::<_, String>(
        "SELECT license_url FROM musicbrainz_raw_responses ORDER BY version DESC LIMIT 1",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(
        license_url,
        "https://creativecommons.org/licenses/by-nc-sa/3.0/"
    );
    let provenance: Value = serde_json::from_str(&row.4).unwrap();
    assert_eq!(provenance["response_started"], true);
    assert!(
        provenance["headers"]
            .as_array()
            .is_some_and(|headers| headers.contains(&json!(["Retry-After", "2"]))),
        "partial response headers must persist: {provenance}"
    );
    assert!(
        provenance["transport_error"]
            .as_str()
            .unwrap()
            .contains("curl failed")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn curl_dump_and_metadata_failures_are_never_successful_responses() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempfile::tempdir().unwrap();
    let script = temp.path().join("missing-body-curl.sh");
    std::fs::write(
        &script,
        r#"#!/bin/sh
header=
body=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --dump-header) header=$2; shift 2;;
    --output) body=$2; shift 2;;
    *) shift;;
  esac
done
printf 'HTTP/1.1 200 OK\r\nRetry-After: 0\r\n\r\n' > "$header"
printf '200\nhttps://musicbrainz.test/missing-body\n'
exit 0
"#,
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&script).unwrap().permissions();
    permissions.set_mode(0o700);
    std::fs::set_permissions(&script, permissions).unwrap();
    let transport = Arc::new(CurlTransport::new(script.to_string_lossy().into_owned()));
    let fixture = PilotFixture::new(false).await;
    let service = fixture.service(
        transport.clone(),
        Arc::new(FakeClock::new()),
        Duration::ZERO,
    );
    let result = service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await;
    assert!(
        matches!(result, Err(MusicBrainzError::Transient { .. })),
        "an unreadable body dump became a successful response: {result:?}"
    );
    let row = sqlx::query_as::<_, (i64, String, String, String, String)>(
        "SELECT http_status, response_kind, license_class, license_url, provenance_json \
         FROM musicbrainz_raw_responses ORDER BY version DESC LIMIT 1",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(row.0, 200);
    assert_eq!(row.1, "transient");
    assert_eq!(row.2, "CC-BY-NC-SA-3.0");
    assert_eq!(row.3, "https://creativecommons.org/licenses/by-nc-sa/3.0/");
    let provenance: Value = serde_json::from_str(&row.4).unwrap();
    assert!(
        provenance["transport_error"]
            .as_str()
            .unwrap()
            .contains("body"),
        "{provenance}"
    );

    let request = TransportRequest {
        url: "https://musicbrainz.test/missing-body".into(),
        user_agent: USER_AGENT.into(),
    };
    let direct = transport.get(request.clone()).unwrap();
    assert!(direct.response_started);
    assert!(
        direct
            .transport_error
            .as_deref()
            .unwrap_or_default()
            .contains("body")
    );

    let invalid_script = temp.path().join("invalid-status-curl.sh");
    std::fs::write(
        &invalid_script,
        r#"#!/bin/sh
header=
body=
while [ "$#" -gt 0 ]; do
  case "$1" in
    --dump-header) header=$2; shift 2;;
    --output) body=$2; shift 2;;
    *) shift;;
  esac
done
printf 'HTTP/1.1 200 OK\r\nRetry-After: 0\r\n\r\n' > "$header"
printf '{}' > "$body"
printf 'not-a-status\nhttps://musicbrainz.test/invalid-status\n'
exit 0
"#,
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&invalid_script).unwrap().permissions();
    permissions.set_mode(0o700);
    std::fs::set_permissions(&invalid_script, permissions).unwrap();
    let invalid_transport = Arc::new(CurlTransport::new(
        invalid_script.to_string_lossy().into_owned(),
    ));
    let invalid = invalid_transport.get(request).unwrap();
    assert_eq!(
        invalid.status, 200,
        "available header status must survive invalid write-out metadata"
    );
    assert!(
        invalid
            .transport_error
            .as_deref()
            .unwrap_or_default()
            .contains("status"),
        "invalid curl status metadata was silently accepted: {invalid:?}"
    );

    let invalid_service = fixture.service(
        invalid_transport,
        Arc::new(FakeClock::new()),
        Duration::ZERO,
    );
    let invalid_result = invalid_service
        .cache_supplementary(
            fixture.album_id,
            fixture.host_id,
            SupplementaryEntity::Release,
            RELEASE,
            false,
        )
        .await;
    assert!(matches!(
        invalid_result,
        Err(MusicBrainzError::Transient { .. })
    ));
    let stored = sqlx::query_as::<_, (i64, String, String)>(
        "SELECT http_status, response_kind, provenance_json \
         FROM musicbrainz_raw_responses ORDER BY version DESC LIMIT 1",
    )
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(stored.0, 200, "stored response lost the available status");
    assert_eq!(stored.1, "transient");
    let stored_provenance: Value = serde_json::from_str(&stored.2).unwrap();
    assert!(
        stored_provenance["transport_error"]
            .as_str()
            .unwrap()
            .contains("status"),
        "{stored_provenance}"
    );
}
