use std::fs;
use std::io::{Read, Seek, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tempfile::tempdir;

const BIN: &str = env!("CARGO_BIN_EXE_my-buddy-matt");

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
    raw_body: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

struct TestFixture {
    _temp: tempfile::TempDir,
    music_dir: PathBuf,
    data_dir: PathBuf,
}

impl TestFixture {
    fn new() -> Self {
        let temp = tempdir().expect("temp dir");
        let music_dir = temp.path().join("music");
        let data_dir = temp.path().join("data");
        fs::create_dir_all(&music_dir).unwrap();
        fs::create_dir_all(&data_dir).unwrap();
        Self {
            _temp: temp,
            music_dir,
            data_dir,
        }
    }
}

async fn app_database(data_dir: &Path) -> sqlx::SqlitePool {
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(data_dir.join("app.db"))
        .foreign_keys(true);
    sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap()
}

struct TestApp {
    child: Option<Child>,
    port: u16,
}

impl TestApp {
    fn start(data_dir: &Path, music_dir: &Path) -> Self {
        Self::start_with_env(data_dir, music_dir, &[])
    }

    fn start_with_env(data_dir: &Path, music_dir: &Path, envs: &[(&str, &str)]) -> Self {
        let port = free_port();
        let mut command = Command::new(BIN);
        command
            .env("DATA_DIR", data_dir)
            .env("MUSIC_DIR", music_dir)
            .env("PORT", port.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());
        for (key, value) in envs {
            command.env(key, value);
        }
        let child = command.spawn().expect("app binary should start");

        let app = Self {
            child: Some(child),
            port,
        };
        app.wait_until_ready();
        app
    }

    fn wait_until_ready(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(response) = http_get(self.port, "/healthz")
                && response.status == 200
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("app did not become ready on port {}", self.port);
    }

    fn wait_until_scan_state(&self, state: &str) {
        self.wait_until_scan_state_within(state, Duration::from_secs(15));
    }

    fn wait_until_scan_state_within(&self, state: &str, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let marker = format!("data-scan-state=\"{state}\"");
        while Instant::now() < deadline {
            if let Ok(response) = http_get(self.port, "/library/fragment")
                && response.status == 200
                && response.body.contains(&marker)
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let last = http_get(self.port, "/library")
            .map(|r| r.body)
            .unwrap_or_default();
        panic!("scan did not reach state {state:?}; last page:\n{last}");
    }

    fn wait_until_scan_completed(&self) {
        self.wait_until_scan_state("completed");
    }

    /// Mix generation fences on both the filesystem scan and the derived Up Next
    /// preparation state. Wait for both before exercising /mixes, but do not
    /// change wait_until_scan_completed: other tests intentionally inspect the
    /// interval between those two phases.
    fn wait_until_mixes_ready(&self) {
        self.wait_until_scan_completed();
        self.wait_until_up_next_completed();
    }

    fn wait_until_library_text(&self, text: &str, present: bool) -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut last = String::new();
        while Instant::now() < deadline {
            if let Ok(response) = http_get(self.port, "/library")
                && response.status == 200
            {
                last = response.body;
                if last.contains(text) == present {
                    return last;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("Library text {text:?} did not reach presence={present}; last page:\n{last}");
    }

    fn wait_until_up_next_completed(&self) {
        self.wait_until_up_next_completed_within(Duration::from_secs(30));
    }

    fn wait_until_up_next_completed_within(&self, timeout: Duration) {
        self.wait_until_up_next_completed_with_poll(timeout, Duration::from_millis(20));
    }

    fn wait_until_up_next_completed_with_poll(&self, timeout: Duration, poll: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(response) = http_get(self.port, "/api/up-next/status")
                && response.status == 200
                && response.body.contains("\"state\":\"completed\"")
            {
                return;
            }
            std::thread::sleep(poll);
        }
        let last = http_get(self.port, "/api/up-next/status")
            .map(|response| response.body)
            .unwrap_or_default();
        panic!("Up Next preparation did not complete; last status:\n{last}");
    }

    fn wait_until_up_next_started(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(response) = http_get(self.port, "/api/up-next/status")
                && response.status == 200
            {
                let status: serde_json::Value = serde_json::from_str(&response.body).unwrap();
                match status["state"].as_str() {
                    Some("processing") | Some("completed") => return,
                    Some("failed") => panic!("Up Next preparation failed: {}", response.body),
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let last = http_get(self.port, "/api/up-next/status")
            .map(|response| response.body)
            .unwrap_or_default();
        panic!("Up Next preparation did not start; last status:\n{last}");
    }

    fn wait_until_up_next_track_count(&self, expected: i64) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Ok(response) = http_get(self.port, "/api/up-next/status")
                && response.status == 200
            {
                let status: serde_json::Value = serde_json::from_str(&response.body).unwrap();
                if status["completed_tracks"].as_i64() == Some(expected) {
                    return;
                }
                assert_ne!(
                    status["state"].as_str(),
                    Some("failed"),
                    "{}",
                    response.body
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("Up Next did not reach {expected} completed Tracks");
    }

    fn get(&self, path: &str) -> HttpResponse {
        http_get(self.port, path).expect("HTTP request should succeed")
    }
}

fn wait_for_test_gate_prefix(gate_dir: &Path, prefix: &str, index: usize) {
    let waiting = gate_dir.join(format!("{prefix}waiting-{index}"));
    let deadline = Instant::now() + Duration::from_secs(15);
    while !waiting.exists() {
        assert!(
            Instant::now() < deadline,
            "scan did not reach test gate {prefix}{index}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_test_gate(gate_dir: &Path, index: usize) {
    wait_for_test_gate_prefix(gate_dir, "", index);
}

fn release_test_gate_prefix(gate_dir: &Path, prefix: &str, index: usize) {
    wait_for_test_gate_prefix(gate_dir, prefix, index);
    let release = gate_dir.join(format!("{prefix}release-{index}"));
    fs::write(release, b"release").expect("release test gate");
}

fn release_scan_gate(gate_dir: &Path, index: usize) {
    release_test_gate_prefix(gate_dir, "", index);
}

fn wait_for_prepare_token(gate_dir: &Path, exclude: &str) -> String {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        if let Ok(entries) = fs::read_dir(gate_dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if let Some(token) = name.strip_prefix("prepare-waiting-")
                    && token != exclude
                {
                    return token.to_string();
                }
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("prepare gate did not appear in {}", gate_dir.display());
}

fn release_prepare_gate(gate_dir: &Path, worker_token: &str) {
    fs::write(
        gate_dir.join(format!("prepare-release-{worker_token}")),
        b"release",
    )
    .unwrap();
}

fn wait_for_prepare_finished(gate_dir: &Path, worker_token: &str) {
    let finished = gate_dir.join(format!("prepare-finished-{worker_token}"));
    let deadline = Instant::now() + Duration::from_secs(15);
    while !finished.exists() {
        assert!(Instant::now() < deadline, "prepare attempt did not finish");
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Drop for TestApp {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local addr")
        .port()
}

fn http_get(port: u16, path: &str) -> std::io::Result<HttpResponse> {
    http_get_with_headers(port, path, &[])
}

fn http_get_hx(port: u16, path: &str) -> std::io::Result<HttpResponse> {
    http_get_with_headers(port, path, &[("HX-Request", "true")])
}

fn http_get_with_headers(
    port: u16,
    path: &str,
    headers: &[(&str, &str)],
) -> std::io::Result<HttpResponse> {
    http_request(port, "GET", path, headers, None)
}

fn http_post_json(port: u16, path: &str, body: &str) -> std::io::Result<HttpResponse> {
    http_request(
        port,
        "POST",
        path,
        &[("Content-Type", "application/json")],
        Some(body),
    )
}

fn http_put_json(port: u16, path: &str, body: &str) -> std::io::Result<HttpResponse> {
    http_request(
        port,
        "PUT",
        path,
        &[("Content-Type", "application/json")],
        Some(body),
    )
}

#[allow(clippy::too_many_arguments)]
fn full_listen_body(
    track_id: i64,
    selection_kind: &str,
    selection_id: i64,
    starting_track_id: i64,
    starting_track_playback_id: &str,
    started_at: &str,
    crossed_at: &str,
    listened_ms: i64,
    duration_ms: i64,
) -> String {
    serde_json::json!({
        "session": {
            "selection": { "kind": selection_kind, "id": selection_id },
            "starting_track_id": starting_track_id,
            "starting_track_playback_id": starting_track_playback_id,
            "started_at": started_at,
        },
        "track_id": track_id,
        "duration_ms": duration_ms,
        "listened_ms": listened_ms,
        "position_ms": listened_ms.min(duration_ms),
        "crossed_at": crossed_at,
    })
    .to_string()
}

fn manual_track_full_listen_body(
    track_id: i64,
    track_playback_id: &str,
    crossed_at: &str,
    listened_ms: i64,
    duration_ms: i64,
) -> String {
    full_listen_body(
        track_id,
        "track",
        track_id,
        track_id,
        track_playback_id,
        crossed_at,
        crossed_at,
        listened_ms,
        duration_ms,
    )
}

fn put_full_listen(
    port: u16,
    session_id: &str,
    track_playback_id: &str,
    body: &str,
) -> std::io::Result<HttpResponse> {
    http_put_json(
        port,
        &format!(
            "/api/playback-sessions/{session_id}/track-playbacks/{track_playback_id}/full-listen"
        ),
        body,
    )
}

fn local_recommendation_body(
    selection_kind: &str,
    selection_id: i64,
    current_track_id: i64,
    exclude_track_ids: &[i64],
    limit: Option<i64>,
) -> String {
    serde_json::json!({
        "selection": { "kind": selection_kind, "id": selection_id },
        "current_track_id": current_track_id,
        "exclude_track_ids": exclude_track_ids,
        "limit": limit,
    })
    .to_string()
}

fn post_local_recommendation(port: u16, body: &str) -> std::io::Result<HttpResponse> {
    http_post_json(port, "/api/recommendations/local", body)
}

fn recommendation_ids(response: &serde_json::Value) -> Vec<i64> {
    response["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|track| track["id"].as_i64().unwrap())
        .collect()
}

fn http_request(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> std::io::Result<HttpResponse> {
    let mut stream = TcpStream::connect_timeout(
        &format!("127.0.0.1:{port}").parse().unwrap(),
        Duration::from_secs(2),
    )?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n"
    )?;
    for (name, value) in headers {
        write!(stream, "{name}: {value}\r\n")?;
    }
    if let Some(body) = body {
        write!(stream, "Content-Length: {}\r\n", body.len())?;
    }
    write!(stream, "\r\n")?;
    if let Some(body) = body {
        stream.write_all(body.as_bytes())?;
    }
    stream.flush()?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let separator = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("HTTP response should have header separator");
    let head = String::from_utf8_lossy(&raw[..separator]).into_owned();
    let raw_body = raw[separator + 4..].to_vec();
    let body = String::from_utf8_lossy(&raw_body).into_owned();
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("HTTP response should have status code");
    let headers = lines
        .filter_map(|line| {
            line.split_once(':')
                .map(|(name, value)| (name.trim().to_string(), value.trim().to_string()))
        })
        .collect();

    Ok(HttpResponse {
        status,
        headers,
        body,
        raw_body,
    })
}

#[test]
fn serves_empty_library_shell_and_creates_database() {
    let fixture = TestFixture::new();
    let sentinel = fixture.music_dir.join("untouched.txt");
    fs::write(&sentinel, "original contents").unwrap();

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();

    let page = app.get("/library");
    assert_eq!(page.status, 200);
    assert!(page.body.contains("Your Library is empty"));
    assert!(page.body.contains("No playable Tracks"));
    assert!(page.body.contains("Library scan completed"));
    assert!(!page.body.contains("hx-trigger=\"every"));
    assert!(page.body.contains("id=\"player\""));
    assert!(page.body.contains("id=\"player-seek\""));
    assert!(page.body.contains("type=\"range\""));
    assert!(page.body.contains("id=\"player-time\""));
    assert!(page.body.contains("id=\"player-error\""));
    assert!(page.body.contains("role=\"alert\""));
    assert!(page.body.contains("/static/htmx.min.js"));
    assert!(page.body.contains("/static/app.js"));
    assert!(page.body.contains("href=\"/host-tools\""));
    assert!(!page.body.contains("data-nav=\"metadata\""));
    assert!(!page.body.contains("data-nav=\"credits\""));

    let metadata = app.get("/metadata");
    assert_eq!(metadata.status, 200);
    assert!(metadata.body.contains("Metadata Coverage"));
    assert!(metadata.body.contains("No playable Tracks are present"));
    assert!(metadata.body.contains("performs no network requests"));
    assert!(metadata.body.contains("class=\"metadata-review-list\""));
    assert!(!metadata.body.contains("<table"));
    assert!(!metadata.body.contains("id=\"details\""));
    assert_eq!(app.get("/metadata?issue=unknown").status, 400);
    assert!(
        !page.body.contains("http://") && !page.body.contains("https://"),
        "page must not reference outbound network resources"
    );

    for asset in [
        "/static/htmx.min.js",
        "/static/app.js",
        "/static/styles.css",
    ] {
        assert_eq!(app.get(asset).status, 200, "asset {asset} should load");
    }

    assert_eq!(app.get("/healthz").status, 200);
    assert!(fixture.data_dir.join("app.db").exists());

    let music_entries: Vec<_> = fs::read_dir(&fixture.music_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(
        music_entries,
        vec![std::ffi::OsString::from("untouched.txt")]
    );
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "original contents");
}

#[test]
fn default_host_user_and_data_persist_across_restart() {
    let fixture = TestFixture::new();

    let first_status = {
        let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
        app.wait_until_scan_completed();
        let status = app.get("/api/status");
        assert_eq!(status.status, 200);
        assert!(status.body.contains("\"display_name\":\"Host\""));
        assert!(status.body.contains("\"role\":\"host\""));
        assert!(status.body.contains("\"user_count\":1"));
        status.body
    };

    let database_path = fixture.data_dir.join("app.db");
    assert!(database_path.exists());
    let database_header = fs::read(&database_path).unwrap();
    assert_eq!(
        (database_header[18], database_header[19]),
        (2, 2),
        "SQLite database should use WAL journal mode"
    );

    let second_app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    second_app.wait_until_scan_completed();
    let second_status = second_app.get("/api/status");
    assert_eq!(second_status.status, 200);
    assert_eq!(
        second_status.body, first_status,
        "the same default Host User should be reused after restart"
    );
    assert_eq!(second_app.get("/library").status, 200);
}

#[test]
fn starts_against_a_read_only_music_folder() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = TestFixture::new();
    let sentinel = fixture.music_dir.join("song.txt");
    fs::write(&sentinel, "original contents").unwrap();
    fs::set_permissions(&sentinel, fs::Permissions::from_mode(0o444)).unwrap();
    fs::set_permissions(&fixture.music_dir, fs::Permissions::from_mode(0o555)).unwrap();

    {
        let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
        app.wait_until_scan_completed();
        let page = app.get("/library");
        assert_eq!(page.status, 200);
    }

    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "original contents");
    let music_entries: Vec<_> = fs::read_dir(&fixture.music_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(music_entries, vec![std::ffi::OsString::from("song.txt")]);

    fs::set_permissions(&fixture.music_dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&sentinel, fs::Permissions::from_mode(0o644)).unwrap();
}

fn fixture_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn copy_fixture(music_dir: &Path, fixture: &str, destination: &str) {
    let destination = music_dir.join(destination);
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::copy(fixture_path(fixture), destination).unwrap();
}

fn link_to(body: &str, text: &str) -> String {
    let needle = format!(">{text}</a>");
    let index = body
        .find(&needle)
        .unwrap_or_else(|| panic!("could not find link with text {text:?} in:\n{body}"));
    let before = &body[..index];
    let href_start = before.rfind("href=\"").expect("link should have href") + 6;
    let href_end = body[href_start..].find('"').unwrap();
    body[href_start..href_start + href_end].to_string()
}

fn track_audio_url(body: &str) -> String {
    let audio_marker = "data-track-url=\"";
    let audio_start = body
        .find(audio_marker)
        .expect("Track view should expose an audio URL")
        + audio_marker.len();
    let audio_end = body[audio_start..].find('"').unwrap();
    body[audio_start..audio_start + audio_end].to_string()
}

fn track_page_for(app: &TestApp, artist: &str, album: &str, title: &str) -> (i64, String) {
    let index = app.get("/library");
    let artist_href = link_to(&index.body, artist);
    let artist_page = app.get(&artist_href);
    let album_href = link_to(&artist_page.body, album);
    let album_page = app.get(&album_href);
    let track_href = link_to(&album_page.body, title);
    let track_id = track_href
        .strip_prefix("/tracks/")
        .expect("Track link should use the canonical Track path")
        .parse()
        .unwrap();
    let track_page = app.get(&track_href);
    (track_id, track_page.body)
}

fn track_audio_url_for(app: &TestApp, artist: &str, album: &str, title: &str) -> String {
    let (_, body) = track_page_for(app, artist, album, title);
    track_audio_url(&body)
}

fn track_id_for(app: &TestApp, artist: &str, album: &str, title: &str) -> i64 {
    track_page_for(app, artist, album, title).0
}

fn track_duration_ms_for(app: &TestApp, artist: &str, album: &str, title: &str) -> i64 {
    let (_, body) = track_page_for(app, artist, album, title);
    const MARKER: &str = "data-track-duration-ms=\"";
    let start = body.find(MARKER).expect("Track duration marker") + MARKER.len();
    let end = body[start..].find('"').unwrap();
    body[start..start + end].parse().unwrap()
}

fn track_id_from_audio_url(url: &str) -> i64 {
    url.strip_prefix("/tracks/")
        .and_then(|rest| rest.split('/').next())
        .expect("audio URL should contain a Track ID")
        .parse()
        .unwrap()
}

fn play_trigger_tags(body: &str) -> Vec<&str> {
    body.match_indices("<button")
        .filter_map(|(index, _)| {
            let button = &body[index..];
            let end = button.find('>').expect("play button should be closed");
            let tag = &button[..=end];
            tag.contains("data-play-track").then_some(tag)
        })
        .collect()
}

fn assert_play_triggers_expose_identity(body: &str) {
    let tags = play_trigger_tags(body);
    assert!(!tags.is_empty(), "page should contain playback triggers");
    for tag in tags {
        for attribute in [
            "data-track-id=",
            "data-track-url=",
            "data-track-title=",
            "data-track-artists=",
            "data-track-album=",
            "data-track-duration-ms=",
            "data-album-placeholder=",
            "aria-label=",
        ] {
            assert!(
                tag.contains(attribute),
                "playback trigger is missing {attribute}: {tag}"
            );
        }
    }
}

fn count_occurrences(body: &str, needle: &str) -> usize {
    body.match_indices(needle).count()
}

fn recent_session_ids(body: &str) -> Vec<&str> {
    const MARKER: &str = "data-session-id=\"";
    body.match_indices(MARKER)
        .map(|(index, _)| {
            let value = &body[index + MARKER.len()..];
            let end = value.find('"').expect("Session ID attribute should end");
            &value[..end]
        })
        .collect()
}

fn recent_full_listen_ids(body: &str) -> Vec<i64> {
    const MARKER: &str = "data-full-listen-id=\"";
    body.match_indices(MARKER)
        .map(|(index, _)| {
            let value = &body[index + MARKER.len()..];
            let end = value
                .find('"')
                .expect("Full Listen ID attribute should end");
            value[..end]
                .parse()
                .expect("Full Listen ID should be numeric")
        })
        .collect()
}

fn recent_session_section<'a>(body: &'a str, session_id: &str) -> &'a str {
    let marker = format!(
        "<li class=\"recent-session\" id=\"recent-session-{session_id}\" data-session-id=\"{session_id}\""
    );
    let start = body
        .find(&marker)
        .unwrap_or_else(|| panic!("could not find Recent Session {session_id:?} in:\n{body}"));
    let section = &body[start..];
    let end = section[1..]
        .find("<li class=\"recent-session\"")
        .map(|index| index + 1)
        .or_else(|| section.find("</section>"))
        .unwrap_or(section.len());
    &section[..end]
}

fn recent_full_listen_titles(section: &str) -> Vec<&str> {
    const MARKER: &str = "<li class=\"recent-full-listen\"";
    section
        .match_indices(MARKER)
        .map(|(index, _)| {
            let row = &section[index..];
            let link = row.find("<a ").expect("Full Listen should link its Track");
            let text_start = link + row[link..].find('>').unwrap() + 1;
            let text_end = text_start + row[text_start..].find("</a>").unwrap();
            &row[text_start..text_end]
        })
        .collect()
}

fn recent_full_listen_crossings(section: &str) -> Vec<&str> {
    const ROW_MARKER: &str = "<li class=\"recent-full-listen\"";
    const TIME_MARKER: &str = "<time datetime=\"";
    section
        .match_indices(ROW_MARKER)
        .map(|(index, _)| {
            let row = &section[index..];
            let time = row
                .find(TIME_MARKER)
                .expect("Full Listen should have a time");
            let value = &row[time + TIME_MARKER.len()..];
            let end = value.find('"').expect("Full Listen time should end");
            &value[..end]
        })
        .collect()
}

fn track_ids(body: &str) -> Vec<i64> {
    const MARKER: &str = "data-play-track data-track-id=\"";
    body.match_indices(MARKER)
        .map(|(index, _)| {
            let value = &body[index + MARKER.len()..];
            let end = value.find('"').expect("Track ID attribute should end");
            value[..end].parse().expect("Track ID should be numeric")
        })
        .collect()
}

fn music_snapshot(dir: &Path) -> Vec<(String, Vec<u8>, std::time::SystemTime)> {
    fn visit(
        root: &Path,
        dir: &Path,
        snapshot: &mut Vec<(String, Vec<u8>, std::time::SystemTime)>,
    ) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(root, &path, snapshot);
            } else {
                let metadata = fs::metadata(&path).unwrap();
                snapshot.push((
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    fs::read(&path).unwrap(),
                    metadata.modified().unwrap(),
                ));
            }
        }
    }

    let mut snapshot = Vec::new();
    visit(dir, dir, &mut snapshot);
    snapshot.sort_by(|left, right| left.0.cmp(&right.0));
    snapshot
}

#[allow(clippy::too_many_arguments)]
fn write_tagged_flac(
    destination: &Path,
    title: &str,
    artists: &[&str],
    album: Option<&str>,
    album_artist: Option<&str>,
    track: Option<u32>,
    disc: Option<u32>,
    year: Option<u32>,
    genre: Option<&str>,
) {
    use lofty::config::WriteOptions;
    use lofty::file::{AudioFile, TaggedFileExt};
    use lofty::tag::{ItemKey, ItemValue, Tag, TagItem, TagType};

    fs::copy(fixture_path("track.flac"), destination).unwrap();
    let mut tagged = lofty::read_from_path(destination).unwrap();
    tagged.clear();

    let mut tag = Tag::new(TagType::VorbisComments);
    tag.insert_text(ItemKey::TrackTitle, title.to_string());
    for artist in artists {
        tag.push(TagItem::new(
            ItemKey::TrackArtist,
            ItemValue::Text((*artist).to_string()),
        ));
    }
    if let Some(album) = album {
        tag.insert_text(ItemKey::AlbumTitle, album.to_string());
    }
    if let Some(album_artist) = album_artist {
        tag.insert_text(ItemKey::AlbumArtist, album_artist.to_string());
    }
    if let Some(track) = track {
        tag.insert_text(ItemKey::TrackNumber, track.to_string());
    }
    if let Some(disc) = disc {
        tag.insert_text(ItemKey::DiscNumber, disc.to_string());
    }
    if let Some(year) = year {
        tag.insert_text(ItemKey::RecordingDate, year.to_string());
    }
    if let Some(genre) = genre {
        tag.insert_text(ItemKey::Genre, genre.to_string());
    }

    tagged.insert_tag(tag);
    tagged
        .save_to_path(destination, WriteOptions::default())
        .unwrap();
}

fn write_tagged_flac_with_genres(
    destination: &Path,
    title: &str,
    artist: &str,
    album: &str,
    genres: &[&str],
) {
    use lofty::config::WriteOptions;
    use lofty::file::{AudioFile, TaggedFileExt};
    use lofty::tag::{ItemKey, ItemValue, Tag, TagItem, TagType};

    fs::copy(fixture_path("track.flac"), destination).unwrap();
    let mut tagged = lofty::read_from_path(destination).unwrap();
    tagged.clear();
    let mut tag = Tag::new(TagType::VorbisComments);
    tag.insert_text(ItemKey::TrackTitle, title.to_string());
    tag.insert_text(ItemKey::TrackArtist, artist.to_string());
    tag.insert_text(ItemKey::AlbumTitle, album.to_string());
    for genre in genres {
        tag.push(TagItem::new(
            ItemKey::Genre,
            ItemValue::Text((*genre).to_string()),
        ));
    }
    tagged.insert_tag(tag);
    tagged
        .save_to_path(destination, WriteOptions::default())
        .unwrap();
}

fn write_untagged_flac(destination: &Path) {
    use lofty::config::WriteOptions;
    use lofty::tag::TagType;

    fs::copy(fixture_path("track.flac"), destination).unwrap();
    TagType::VorbisComments
        .remove_from_path(destination, WriteOptions::default())
        .unwrap();
}

fn hx_get_library_fragment(body: &str) -> String {
    let marker = body
        .find("id=\"library-live\"")
        .expect("page should contain the live library wrapper");
    let tag_start = body[..marker].rfind('<').expect("wrapper tag start");
    let tag_end = body[marker..]
        .find('>')
        .map(|offset| marker + offset)
        .expect("wrapper tag end");
    let tag = &body[tag_start..=tag_end];
    let attr = "hx-get=\"";
    let start = tag.find(attr).expect("wrapper should expose hx-get") + attr.len();
    let end = tag[start..].find('"').expect("hx-get value end");
    tag[start..start + end].to_string()
}

#[test]
fn scans_supported_formats_and_browses_library_via_htmx() {
    let fixture = TestFixture::new();

    for extension in ["mp3", "flac", "m4a", "ogg", "opus", "wav", "aiff", "aac"] {
        copy_fixture(
            &fixture.music_dir,
            &format!("track.{extension}"),
            &format!("track.{extension}"),
        );
    }
    copy_fixture(&fixture.music_dir, "corrupt.mp3", "corrupt.mp3");
    copy_fixture(&fixture.music_dir, "notes.txt", "notes.txt");
    fs::create_dir_all(fixture.music_dir.join("nested")).unwrap();
    copy_fixture(&fixture.music_dir, "track.flac", "nested/nested.flac");

    let snapshot_before = music_snapshot(&fixture.music_dir);
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();

    let index = app.get("/library");
    assert_eq!(index.status, 200);
    assert!(index.body.contains("Library scan completed"));
    assert!(index.body.contains("10 Media Files discovered"));
    assert!(index.body.contains("1 skipped"));
    assert!(index.body.contains("corrupt.mp3"));
    assert!(!index.body.contains("notes.txt"));
    assert!(index.body.contains("Unknown Artist"));
    for artist in [
        "Artist flac",
        "Artist m4a",
        "Artist mp3",
        "Artist ogg",
        "Artist opus",
        "Artist wav",
    ] {
        assert!(index.body.contains(artist), "index should list {artist}");
    }
    assert!(
        !index.body.contains("http://") && !index.body.contains("https://"),
        "page must not reference outbound network resources"
    );
    assert!(index.body.contains("hx-get="));

    let artist_href = link_to(&index.body, "Artist flac");
    let artist_page = app.get(&artist_href);
    assert_eq!(artist_page.status, 200);
    assert!(artist_page.body.contains("Album flac"));
    assert!(artist_page.body.contains("Album Artist flac"));

    let htmx_artist_page = http_get_hx(app.port, &artist_href).unwrap();
    assert_eq!(htmx_artist_page.status, 200);
    assert!(
        htmx_artist_page
            .body
            .contains("<main id=\"content\" hx-history-elt>")
    );
    assert!(!htmx_artist_page.body.contains("<!doctype html>"));
    assert!(htmx_artist_page.body.contains("Album flac"));

    let album_href = link_to(&artist_page.body, "Album flac");
    let album_page = app.get(&album_href);
    assert_eq!(album_page.status, 200);
    assert!(album_page.body.contains("Title flac"));
    assert!(album_page.body.contains("Disc 1"));
    assert!(album_page.body.contains("Track 2"));
    assert!(album_page.body.contains("Artist flac"));

    let track_href = link_to(&album_page.body, "Title flac");
    let track_page = app.get(&track_href);
    assert_eq!(track_page.status, 200);
    for expected in [
        "Title flac",
        "Artist flac",
        "Album flac",
        "Album Artist flac",
        "Genre flac",
        "<dd>2</dd>",
        "<dd>1</dd>",
        "<dd>2024</dd>",
        "data-duration-ms=",
    ] {
        assert!(
            track_page.body.contains(expected),
            "Track view should contain {expected:?}"
        );
    }

    let untagged_href = link_to(&track_page.body, "Album flac");
    assert_eq!(app.get(&untagged_href).status, 200);
    assert_eq!(app.get("/tracks/999999").status, 404);
    assert_eq!(app.get("/artists/999999").status, 404);
    assert_eq!(app.get("/albums/999999").status, 404);

    assert_eq!(music_snapshot(&fixture.music_dir), snapshot_before);

    let nested_album_page = app.get(&album_href);
    assert_eq!(
        count_occurrences(&nested_album_page.body, ">Title flac</a>"),
        1,
        "identical normalized Metadata should form one logical Track"
    );
    assert!(nested_album_page.body.contains("2 Media Files"));
}

#[test]
fn groups_albums_by_album_artist_orders_tracks_and_is_idempotent() {
    let fixture = TestFixture::new();

    write_tagged_flac(
        &fixture.music_dir.join("disc1_track2.flac"),
        "Second on Disc One",
        &["Artist One", "Artist Two"],
        Some("Shared Album"),
        Some("Album Boss"),
        Some(2),
        Some(1),
        Some(2020),
        Some("Rock"),
    );
    write_tagged_flac(
        &fixture.music_dir.join("disc1_track1.flac"),
        "First on Disc One",
        &["Artist One"],
        Some("Shared Album"),
        Some("Album Boss"),
        Some(1),
        Some(1),
        Some(2020),
        Some("Rock"),
    );
    write_tagged_flac(
        &fixture.music_dir.join("disc2_track1.flac"),
        "First on Disc Two",
        &["Album Boss"],
        Some("Shared Album"),
        Some("Album Boss"),
        Some(1),
        Some(2),
        Some(2020),
        Some("Rock"),
    );
    write_tagged_flac(
        &fixture.music_dir.join("fallback.flac"),
        "Fallback Track",
        &["Solo Artist"],
        Some("Fallback Album"),
        None,
        None,
        None,
        Some(1999),
        Some("Jazz"),
    );
    write_untagged_flac(&fixture.music_dir.join("raw.flac"));

    let snapshot_before = music_snapshot(&fixture.music_dir);
    let first_body = {
        let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
        app.wait_until_scan_completed();

        let index = app.get("/library");
        assert_eq!(index.status, 200);
        assert!(index.body.contains("5 added"));
        assert!(index.body.contains("Unknown Artist"));
        assert!(index.body.contains("Solo Artist"));
        assert!(index.body.contains("Album Boss"));

        for artist_name in ["Artist One", "Artist Two", "Album Boss"] {
            let artist_href = link_to(&index.body, artist_name);
            let artist_page = app.get(&artist_href);
            assert_eq!(artist_page.status, 200);
            assert!(
                artist_page.body.contains("Shared Album"),
                "{artist_name} should list the Shared Album"
            );
        }

        let solo_href = link_to(&index.body, "Solo Artist");
        let solo_page = app.get(&solo_href);
        assert_eq!(solo_page.status, 200);
        assert!(solo_page.body.contains("Fallback Album"));

        let fallback_album_href = link_to(&solo_page.body, "Fallback Album");
        let fallback_album_page = app.get(&fallback_album_href);
        assert_eq!(fallback_album_page.status, 200);
        assert!(fallback_album_page.body.contains("Album Artist:"));
        assert!(fallback_album_page.body.contains(">Solo Artist</a>"));
        assert!(fallback_album_page.body.contains("Fallback Track"));

        let unknown_href = link_to(&index.body, "Unknown Artist");
        let unknown_artist_page = app.get(&unknown_href);
        assert_eq!(unknown_artist_page.status, 200);
        assert!(unknown_artist_page.body.contains("Unknown Album"));

        let unknown_album_href = link_to(&unknown_artist_page.body, "Unknown Album");
        let unknown_album_page = app.get(&unknown_album_href);
        assert_eq!(unknown_album_page.status, 200);
        assert!(unknown_album_page.body.contains("raw"));

        let album_boss_href = link_to(&index.body, "Album Boss");
        let album_boss_page = app.get(&album_boss_href);
        assert_eq!(album_boss_page.status, 200);
        let shared_album_href = link_to(&album_boss_page.body, "Shared Album");
        let shared_album_page = app.get(&shared_album_href);
        assert_eq!(shared_album_page.status, 200);
        let first = shared_album_page
            .body
            .find("First on Disc One")
            .expect("disc 1 track 1 should be listed");
        let second = shared_album_page
            .body
            .find("Second on Disc One")
            .expect("disc 1 track 2 should be listed");
        let disc_two = shared_album_page
            .body
            .find("First on Disc Two")
            .expect("disc 2 track 1 should be listed");
        assert!(first < second && second < disc_two);

        let multi_href = link_to(&shared_album_page.body, "Second on Disc One");
        let multi_page = app.get(&multi_href);
        assert_eq!(multi_page.status, 200);
        assert!(multi_page.body.contains("Artist One"));
        assert!(multi_page.body.contains("Artist Two"));
        assert!(multi_page.body.contains("Album Boss"));
        assert!(multi_page.body.contains("Shared Album"));
        assert!(multi_page.body.contains("<dd>2020</dd>"));
        assert!(multi_page.body.contains("<dd>Rock</dd>"));

        let fallback_track_href = link_to(&fallback_album_page.body, "Fallback Track");
        let fallback_track_page = app.get(&fallback_track_href);
        assert_eq!(fallback_track_page.status, 200);
        assert!(fallback_track_page.body.contains("<dd>1999</dd>"));
        assert!(fallback_track_page.body.contains("<dd>Jazz</dd>"));

        let raw_track_href = link_to(&unknown_album_page.body, "raw");
        let raw_track_page = app.get(&raw_track_href);
        assert_eq!(raw_track_page.status, 200);
        assert!(raw_track_page.body.contains("Unknown Artist"));
        assert!(raw_track_page.body.contains("Unknown Album"));

        index.body
    };

    assert_eq!(music_snapshot(&fixture.music_dir), snapshot_before);

    let second_app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    second_app.wait_until_scan_completed();
    let second_index = second_app.get("/library");
    assert_eq!(second_index.status, 200);
    assert!(second_index.body.contains("0 added"));
    assert!(second_index.body.contains("0 updated"));
    assert!(second_index.body.contains("5 unchanged"));
    assert_eq!(
        count_occurrences(&second_index.body, ">Album Boss</a>"),
        count_occurrences(&first_body, ">Album Boss</a>"),
        "restart must not duplicate Artists"
    );
    assert_eq!(
        count_occurrences(&second_index.body, ">Unknown Artist</a>"),
        count_occurrences(&first_body, ">Unknown Artist</a>"),
        "restart must not duplicate Unknown Artist"
    );
    assert_eq!(music_snapshot(&fixture.music_dir), snapshot_before);
}

#[test]
fn serves_http_and_live_scan_progress_while_scanning() {
    let fixture = TestFixture::new();
    copy_fixture(&fixture.music_dir, "corrupt.mp3", "a_corrupt.mp3");
    for index in 1..=6 {
        let title = format!("Title {index:02}");
        let artist = format!("Artist {index:02}");
        let album = format!("Album {index:02}");
        write_tagged_flac(
            &fixture.music_dir.join(format!("track{index:02}.flac")),
            &title,
            &[artist.as_str()],
            Some(album.as_str()),
            None,
            Some(1),
            Some(1),
            Some(2024),
            Some("Test"),
        );
    }

    let gate_dir = fixture.data_dir.join("scan-gate");
    let gate_dir_env = gate_dir.to_string_lossy().into_owned();
    let envs = [
        ("MY_BUDDY_MATT_TEST_SCAN_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_SCAN_GATE_DIR", gate_dir_env.as_str()),
    ];
    // Hold the scan before its first batch so startup HTTP and every progress
    // observation below are synchronized with scan state rather than timing.
    let app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &envs);
    wait_for_test_gate(&gate_dir, 0);
    assert_eq!(app.get("/healthz").status, 200);

    let first_page = app.get("/library");
    assert_eq!(first_page.status, 200);
    assert!(first_page.body.contains("data-scan-state=\"scanning\""));
    assert!(first_page.body.contains("Library scan in progress"));
    assert!(first_page.body.contains("hx-trigger=\"every 1s\""));
    assert!(first_page.body.contains("data-scan-toggle"));
    assert!(first_page.body.contains("data-scan-dismiss"));
    assert!(first_page.body.contains("aria-expanded=\"false\""));
    assert!(first_page.body.contains("data-scan-details hidden"));

    let fragment_href = hx_get_library_fragment(&first_page.body);
    let first_fragment = app.get(&fragment_href);
    assert_eq!(first_fragment.status, 200);
    assert!(first_fragment.body.contains("data-scan-state=\"scanning\""));
    assert!(first_fragment.body.contains("hx-get="));
    assert!(first_fragment.body.contains("hx-trigger=\"every 1s\""));
    assert!(first_fragment.body.contains("Media Files discovered"));
    assert!(first_fragment.body.contains("Tracks indexed"));

    release_scan_gate(&gate_dir, 0);
    wait_for_test_gate(&gate_dir, 1);
    let partial_fragment = app.get(&fragment_href);
    assert_eq!(partial_fragment.status, 200);
    assert!(
        partial_fragment
            .body
            .contains("data-scan-state=\"scanning\"")
    );
    assert!(partial_fragment.body.contains(">Artist 01</a>"));
    assert!(partial_fragment.body.contains("a_corrupt.mp3"));
    assert!(partial_fragment.body.contains("1 skipped"));

    let partial_page = app.get("/library");
    assert_eq!(partial_page.status, 200);
    assert!(partial_page.body.contains("data-scan-state=\"scanning\""));
    assert!(partial_page.body.contains(">Artist 01</a>"));
    assert!(partial_page.body.contains("a_corrupt.mp3"));

    let partial_artist_href = link_to(&partial_fragment.body, "Artist 01");
    let partial_artist_page = app.get(&partial_artist_href);
    assert_eq!(partial_artist_page.status, 200);
    assert!(partial_artist_page.body.contains("Album 01"));

    std::thread::scope(|scope| {
        for _ in 0..8 {
            let port = app.port;
            scope.spawn(move || {
                for _ in 0..3 {
                    let response =
                        http_get(port, "/library").expect("concurrent request should succeed");
                    assert_eq!(response.status, 200);
                    assert!(
                        response.body.contains("data-scan-state=\"scanning\""),
                        "concurrent HTTP response was not served during the active scan"
                    );
                    assert!(response.body.contains(">Artist 01</a>"));
                }
            });
        }
    });

    release_scan_gate(&gate_dir, 1);
    wait_for_test_gate(&gate_dir, 2);
    let updated_fragment = app.get(&fragment_href);
    assert_eq!(updated_fragment.status, 200);
    assert!(
        updated_fragment
            .body
            .contains("data-scan-state=\"scanning\"")
    );
    assert!(updated_fragment.body.contains(">Artist 03</a>"));
    assert_ne!(
        updated_fragment.body, partial_fragment.body,
        "fragment should return updated progress counts"
    );

    for index in 2..=4 {
        release_scan_gate(&gate_dir, index);
    }
    app.wait_until_scan_completed();

    let completed_fragment = app.get(&fragment_href);
    assert_eq!(completed_fragment.status, 200);
    assert!(
        completed_fragment
            .body
            .contains("data-scan-state=\"completed\"")
    );
    assert!(completed_fragment.body.contains("Library scan completed"));
    assert!(!completed_fragment.body.contains("hx-trigger=\"every"));
    assert!(completed_fragment.body.contains("7 Media Files discovered"));
    assert!(completed_fragment.body.contains("6 added"));
    assert!(completed_fragment.body.contains("1 skipped"));
    assert!(completed_fragment.body.contains("a_corrupt.mp3"));
    for index in 1..=6 {
        let artist = format!(">Artist {index:02}</a>");
        assert!(completed_fragment.body.contains(&artist));
    }

    let completed_page = app.get("/library");
    assert_eq!(completed_page.status, 200);
    assert!(completed_page.body.contains("Library scan completed"));
    assert!(!completed_page.body.contains("hx-trigger=\"every"));
}

#[test]
fn rescan_keeps_existing_library_browsable_and_reconciles_changes() {
    let fixture = TestFixture::new();
    write_tagged_flac(
        &fixture.music_dir.join("a.flac"),
        "Keep Title",
        &["Keep Artist"],
        Some("Keep Album"),
        None,
        Some(1),
        Some(1),
        Some(2024),
        Some("Test"),
    );
    write_tagged_flac(
        &fixture.music_dir.join("b.flac"),
        "Old Title",
        &["Old Artist"],
        Some("Old Album"),
        None,
        Some(1),
        Some(1),
        Some(2024),
        Some("Test"),
    );

    let first_app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    first_app.wait_until_scan_completed();
    let first_index = first_app.get("/library");
    assert!(first_index.body.contains(">Keep Artist</a>"));
    assert!(first_index.body.contains(">Old Artist</a>"));
    drop(first_app);

    write_tagged_flac(
        &fixture.music_dir.join("a.flac"),
        "Keep Updated",
        &["Keep Artist"],
        Some("Keep Album"),
        None,
        Some(1),
        Some(1),
        Some(2024),
        Some("Test"),
    );
    fs::remove_file(fixture.music_dir.join("b.flac")).unwrap();
    write_tagged_flac(
        &fixture.music_dir.join("c.flac"),
        "New Title",
        &["New Artist"],
        Some("New Album"),
        None,
        Some(1),
        Some(1),
        Some(2024),
        Some("Test"),
    );

    let snapshot_before = music_snapshot(&fixture.music_dir);
    let envs = [
        ("MY_BUDDY_MATT_TEST_SCAN_BATCH_SIZE", "1"),
        ("MY_BUDDY_MATT_TEST_SCAN_DELAY_MS", "500"),
    ];
    let second_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &envs);

    let rescan_page = second_app.get("/library");
    assert_eq!(rescan_page.status, 200);
    assert!(rescan_page.body.contains("data-scan-state=\"scanning\""));
    assert!(rescan_page.body.contains(">Keep Artist</a>"));

    let old_artist_href = link_to(&rescan_page.body, "Old Artist");
    let old_artist_page = second_app.get(&old_artist_href);
    assert_eq!(old_artist_page.status, 200);
    assert!(old_artist_page.body.contains("Old Album"));

    second_app.wait_until_scan_completed();
    let final_index = second_app.get("/library");
    assert_eq!(final_index.status, 200);
    assert!(final_index.body.contains("Library scan completed"));
    assert!(final_index.body.contains("2 Media Files discovered"));
    assert!(final_index.body.contains("1 added"));
    assert!(final_index.body.contains("1 updated"));
    assert!(final_index.body.contains("0 unchanged"));
    assert!(final_index.body.contains("1 removed"));
    assert!(final_index.body.contains(">Keep Artist</a>"));
    assert!(final_index.body.contains(">New Artist</a>"));
    assert!(!final_index.body.contains(">Old Artist</a>"));

    let keep_artist_href = link_to(&final_index.body, "Keep Artist");
    let keep_artist_page = second_app.get(&keep_artist_href);
    let keep_album_href = link_to(&keep_artist_page.body, "Keep Album");
    let keep_album_page = second_app.get(&keep_album_href);
    assert!(keep_album_page.body.contains("Keep Updated"));
    assert_eq!(music_snapshot(&fixture.music_dir), snapshot_before);
}

#[test]
fn filesystem_events_ingest_update_and_remove_media_without_manual_rescan() {
    let fixture = TestFixture::new();
    let updated_path = fixture.music_dir.join("updated.flac");
    let ingested_path = fixture.music_dir.join("nested/ingested.flac");
    write_tagged_flac(
        &updated_path,
        "Before Title",
        &["Before Artist"],
        Some("Before Album"),
        None,
        Some(1),
        Some(1),
        Some(2024),
        Some("Test"),
    );

    let envs = [("SCAN_EVENT_DEBOUNCE_MS", "20")];
    let app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &envs);
    app.wait_until_scan_completed();
    assert!(
        app.get("/library").body.contains(">Before Artist</a>"),
        "the initial scan must reconcile existing Media Files"
    );

    write_tagged_flac(
        &updated_path,
        "After Title",
        &["After Artist"],
        Some("After Album"),
        None,
        Some(1),
        Some(1),
        Some(2024),
        Some("Test"),
    );
    app.wait_until_library_text(">After Artist</a>", true);
    app.wait_until_scan_completed();
    let updated = app.get("/library");
    assert!(updated.body.contains(">After Artist</a>"));
    assert!(!updated.body.contains(">Before Artist</a>"));

    fs::create_dir_all(ingested_path.parent().unwrap()).unwrap();
    write_tagged_flac(
        &ingested_path,
        "Ingested Title",
        &["Ingested Artist"],
        Some("Ingested Album"),
        None,
        Some(1),
        Some(1),
        Some(2024),
        Some("Test"),
    );
    app.wait_until_library_text(">Ingested Artist</a>", true);
    app.wait_until_scan_completed();

    fs::remove_file(&ingested_path).unwrap();
    app.wait_until_library_text(">Ingested Artist</a>", false);
    app.wait_until_scan_completed();
    let final_page = app.get("/library");
    assert!(!final_page.body.contains(">Ingested Artist</a>"));
    assert!(final_page.body.contains(">After Artist</a>"));
}

#[test]
fn filesystem_watcher_attaches_when_missing_library_folder_is_created() {
    let fixture = TestFixture::new();
    fs::remove_dir_all(&fixture.music_dir).unwrap();
    let envs = [("SCAN_EVENT_DEBOUNCE_MS", "20")];
    let app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &envs);
    app.wait_until_scan_completed();
    assert!(app.get("/library").body.contains("Your Library is empty"));

    fs::create_dir_all(&fixture.music_dir).unwrap();
    write_tagged_flac(
        &fixture.music_dir.join("later.flac"),
        "Later Title",
        &["Later Artist"],
        Some("Later Album"),
        None,
        Some(1),
        Some(1),
        Some(2024),
        Some("Test"),
    );
    app.wait_until_library_text(">Later Artist</a>", true);
    app.wait_until_scan_completed();
    assert!(app.get("/library").body.contains(">Later Artist</a>"));
}

#[test]
fn scan_errors_are_replaced_on_rescan() {
    let fixture = TestFixture::new();
    copy_fixture(&fixture.music_dir, "corrupt.mp3", "corrupt.mp3");
    copy_fixture(&fixture.music_dir, "track.flac", "good.flac");

    let first_app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    first_app.wait_until_scan_completed();
    let first_index = first_app.get("/library");
    assert_eq!(first_index.status, 200);
    assert!(first_index.body.contains("2 Media Files discovered"));
    assert!(first_index.body.contains("1 added"));
    assert!(first_index.body.contains("1 skipped"));
    assert!(first_index.body.contains("corrupt.mp3"));
    drop(first_app);

    copy_fixture(&fixture.music_dir, "track.mp3", "corrupt.mp3");
    let second_app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    second_app.wait_until_scan_completed();
    let second_index = second_app.get("/library");
    assert_eq!(second_index.status, 200);
    assert!(second_index.body.contains("2 Media Files discovered"));
    assert!(second_index.body.contains("1 added"));
    assert!(second_index.body.contains("1 unchanged"));
    assert!(second_index.body.contains("0 skipped"));
    assert!(!second_index.body.contains("corrupt.mp3"));
    assert!(!second_index.body.contains("Skipped Media Files"));
}

#[test]
fn missing_music_folder_completes_with_empty_library_status() {
    let fixture = TestFixture::new();
    fs::remove_dir_all(&fixture.music_dir).unwrap();

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    assert_eq!(app.get("/healthz").status, 200);
    app.wait_until_scan_completed();

    let page = app.get("/library");
    assert_eq!(page.status, 200);
    assert!(page.body.contains("Library scan completed"));
    assert!(page.body.contains("Your Library is empty"));
    assert!(page.body.contains("No playable Tracks"));
    assert!(!page.body.contains("hx-trigger=\"every"));
}

#[test]
fn streams_track_audio_and_exposes_play_controls() {
    let fixture = TestFixture::new();
    copy_fixture(&fixture.music_dir, "track.flac", "song.flac");

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();

    let index = app.get("/library");
    let artist_href = link_to(&index.body, "Artist flac");
    let artist_page = app.get(&artist_href);
    let album_href = link_to(&artist_page.body, "Album flac");
    let album_page = app.get(&album_href);
    assert!(album_page.body.contains("data-play-track"));
    assert!(album_page.body.contains("data-track-title=\"Title flac\""));

    let track_href = link_to(&album_page.body, "Title flac");
    let track_page = app.get(&track_href);
    assert_eq!(track_page.status, 200);
    assert!(track_page.body.contains("data-play-track"));
    assert!(track_page.body.contains("Play Track"));
    assert!(track_page.body.contains("data-track-id"));
    assert!(track_page.body.contains("data-track-duration-ms"));

    let audio_url = track_audio_url(&track_page.body);
    assert!(audio_url.ends_with("/audio"));

    let expected_file = fixture.music_dir.join("song.flac");
    let expected_len = fs::metadata(&expected_file).unwrap().len();
    let full_audio = http_get(app.port, &audio_url).unwrap();
    assert_eq!(full_audio.status, 200);
    assert_eq!(full_audio.header("content-type"), Some("audio/flac"));
    assert_eq!(full_audio.header("accept-ranges"), Some("bytes"));
    assert_eq!(
        full_audio.header("content-length"),
        Some(expected_len.to_string().as_str())
    );
    assert_eq!(full_audio.raw_body.len() as u64, expected_len);
    assert_eq!(full_audio.raw_body, fs::read(&expected_file).unwrap());

    let range_response =
        http_get_with_headers(app.port, &audio_url, &[("Range", "bytes=0-99")]).unwrap();
    assert_eq!(range_response.status, 206);
    let expected_range = format!("bytes 0-99/{expected_len}");
    assert_eq!(
        range_response.header("content-range"),
        Some(expected_range.as_str())
    );
    assert_eq!(range_response.header("content-length"), Some("100"));
    assert_eq!(range_response.raw_body, full_audio.raw_body[..100]);

    let unsatisfiable =
        http_get_with_headers(app.port, &audio_url, &[("Range", "bytes=999999999-")]).unwrap();
    assert_eq!(unsatisfiable.status, 416);
    let expected_unsatisfiable = format!("bytes */{expected_len}");
    assert_eq!(
        unsatisfiable.header("content-range"),
        Some(expected_unsatisfiable.as_str())
    );

    let snapshot_before = music_snapshot(&fixture.music_dir);
    let _ = app.get(&audio_url);
    assert_eq!(music_snapshot(&fixture.music_dir), snapshot_before);
}

#[cfg(unix)]
#[test]
fn rejects_track_symlink_outside_music_folder() {
    use std::os::unix::fs::symlink;

    let fixture = TestFixture::new();
    copy_fixture(&fixture.music_dir, "track.flac", "song.flac");

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();

    let index = app.get("/library");
    let artist_href = link_to(&index.body, "Artist flac");
    let artist_page = app.get(&artist_href);
    let album_href = link_to(&artist_page.body, "Album flac");
    let album_page = app.get(&album_href);
    let track_href = link_to(&album_page.body, "Title flac");
    let track_page = app.get(&track_href);
    let audio_url = track_audio_url(&track_page.body);

    let outside_file = fixture._temp.path().join("outside.flac");
    fs::copy(fixture_path("track.flac"), &outside_file).unwrap();
    let music_track = fixture.music_dir.join("song.flac");
    fs::remove_file(&music_track).unwrap();
    symlink(&outside_file, &music_track).unwrap();

    let response = app.get(&audio_url);
    assert_eq!(response.status, 404);
    assert_ne!(response.raw_body, fs::read(&outside_file).unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn full_listen_api_is_validated_idempotent_and_derives_aggregates() {
    let fixture = TestFixture::new();
    copy_fixture(&fixture.music_dir, "track.flac", "song.flac");

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();
    let audio_url = track_audio_url_for(&app, "Artist flac", "Album flac", "Title flac");
    let track_id = track_id_from_audio_url(&audio_url);
    let pool = app_database(&fixture.data_dir).await;
    let album_id = sqlx::query_scalar::<_, i64>("SELECT album_id FROM tracks WHERE id = ?")
        .bind(track_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    assert_eq!(app.get("/api/play-events").status, 404);
    let empty_sessions: serde_json::Value =
        serde_json::from_str(&app.get("/api/playback-sessions").body).unwrap();
    assert_eq!(empty_sessions["sessions"], serde_json::json!([]));
    assert_eq!(empty_sessions["next_cursor"], serde_json::Value::Null);
    let empty_full_listens: serde_json::Value =
        serde_json::from_str(&app.get("/api/full-listens").body).unwrap();
    assert_eq!(empty_full_listens["full_listens"], serde_json::json!([]));
    assert_eq!(empty_full_listens["next_cursor"], serde_json::Value::Null);

    let below_threshold =
        manual_track_full_listen_body(track_id, "empty-playback", "2026-12-25T10:00:00Z", 249, 500);
    let rejected = put_full_listen(
        app.port,
        "empty-session",
        "empty-playback",
        &below_threshold,
    )
    .unwrap();
    assert_eq!(rejected.status, 422, "{}", rejected.body);
    assert!(rejected.body.contains("full_listen_threshold_not_met"));
    for table in ["playback_sessions", "track_full_listens"] {
        let count = sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0, "a nonqualifying play must not store {table}");
    }

    let invalid =
        manual_track_full_listen_body(track_id, "invalid-playback", "not-a-timestamp", 250, 500);
    assert_eq!(
        put_full_listen(app.port, "invalid-session", "invalid-playback", &invalid)
            .unwrap()
            .status,
        400
    );
    let backdated = full_listen_body(
        track_id,
        "track",
        track_id,
        track_id,
        "backdated-playback",
        "2026-12-25T10:00:00Z",
        "2026-12-25T09:59:59Z",
        250,
        500,
    );
    assert_eq!(
        put_full_listen(
            app.port,
            "backdated-session",
            "backdated-playback",
            &backdated
        )
        .unwrap()
        .status,
        400,
        "a Full Listen cannot cross before its Session started"
    );
    let negative = manual_track_full_listen_body(
        track_id,
        "negative-playback",
        "2026-12-25T10:00:00Z",
        -1,
        500,
    );
    assert_eq!(
        put_full_listen(app.port, "negative-session", "negative-playback", &negative)
            .unwrap()
            .status,
        400
    );
    let missing =
        manual_track_full_listen_body(999999, "missing-playback", "2026-12-25T10:00:00Z", 250, 500);
    assert_eq!(
        put_full_listen(app.port, "missing-session", "missing-playback", &missing)
            .unwrap()
            .status,
        404
    );

    let first_body = manual_track_full_listen_body(
        track_id,
        "playback-1",
        "2026-12-25T10:00:00+00:00",
        250,
        500,
    );
    let first = put_full_listen(app.port, "session-1", "playback-1", &first_body).unwrap();
    assert_eq!(first.status, 201, "{}", first.body);
    let first_json: serde_json::Value = serde_json::from_str(&first.body).unwrap();
    assert_eq!(first_json["crossed_at"], "2026-12-25T10:00:00.000Z");
    assert_eq!(first_json["duration_ms"], 500);
    assert_eq!(first_json["reported_duration_ms"], 500);
    assert_eq!(first_json["duration_source"], "library");
    assert_eq!(first_json["listened_ms"], 250);
    assert_eq!(first_json["is_autoplay"], false);
    assert_eq!(first_json["counts_toward_mix"], false);
    let first_id = first_json["id"].as_i64().unwrap();

    let retry = put_full_listen(app.port, "session-1", "playback-1", &first_body).unwrap();
    assert_eq!(retry.status, 200, "{}", retry.body);
    let retry_json: serde_json::Value = serde_json::from_str(&retry.body).unwrap();
    assert_eq!(retry_json["id"], first_id);
    assert_eq!(retry_json["crossed_at"], "2026-12-25T10:00:00.000Z");

    let mut changed = serde_json::from_str::<serde_json::Value>(&first_body).unwrap();
    changed["listened_ms"] = serde_json::json!(300);
    let duplicate =
        put_full_listen(app.port, "session-1", "playback-1", &changed.to_string()).unwrap();
    assert_eq!(duplicate.status, 409);
    assert!(duplicate.body.contains("id_conflict"));
    let mut changed_crossing = serde_json::from_str::<serde_json::Value>(&first_body).unwrap();
    changed_crossing["crossed_at"] = serde_json::json!("2026-12-25T10:00:01Z");
    let duplicate_crossing = put_full_listen(
        app.port,
        "session-1",
        "playback-1",
        &changed_crossing.to_string(),
    )
    .unwrap();
    assert_eq!(
        duplicate_crossing.status, 409,
        "a retry must not overwrite the first-crossing timestamp"
    );
    let different_session =
        put_full_listen(app.port, "session-2", "playback-1", &first_body).unwrap();
    assert_eq!(different_session.status, 409);

    let second_body = full_listen_body(
        track_id,
        "track",
        track_id,
        track_id,
        "playback-1",
        "2026-12-25T10:00:00Z",
        "2026-12-25T10:05:00Z",
        500,
        500,
    );
    let second = put_full_listen(app.port, "session-1", "playback-2", &second_body).unwrap();
    assert_eq!(second.status, 201, "{}", second.body);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&second.body).unwrap()["is_autoplay"],
        true
    );

    let changed_session = full_listen_body(
        track_id,
        "track",
        track_id,
        track_id,
        "different-start",
        "2026-12-25T10:00:00Z",
        "2026-12-25T10:06:00Z",
        500,
        500,
    );
    assert_eq!(
        put_full_listen(app.port, "session-1", "playback-3", &changed_session)
            .unwrap()
            .status,
        409
    );

    let third_body =
        manual_track_full_listen_body(track_id, "playback-4", "2026-12-25T11:00:00Z", 300, 500);
    assert_eq!(
        put_full_listen(app.port, "session-2", "playback-4", &third_body)
            .unwrap()
            .status,
        201
    );

    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM playback_sessions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM track_full_listens")
            .fetch_one(&pool)
            .await
            .unwrap(),
        3,
        "each distinct Track Playback earns one Full Listen; retries do not add rows"
    );

    let track_stats: serde_json::Value = serde_json::from_str(
        &app.get(&format!("/api/tracks/{track_id}/listening-stats"))
            .body,
    )
    .unwrap();
    assert_eq!(track_stats["full_listen_count"], 3);
    assert_eq!(
        track_stats["first_full_listen_at"],
        "2026-12-25T10:00:00.000Z"
    );
    assert_eq!(
        track_stats["last_full_listen_at"],
        "2026-12-25T11:00:00.000Z"
    );
    assert_eq!(track_stats["listened_ms"], 1050);
    let album_stats: serde_json::Value = serde_json::from_str(
        &app.get(&format!("/api/albums/{album_id}/listening-stats"))
            .body,
    )
    .unwrap();
    assert_eq!(album_stats["full_listen_count"], 3);
    assert_eq!(album_stats["listened_ms"], 1050);

    let session_page: serde_json::Value =
        serde_json::from_str(&app.get("/api/playback-sessions").body).unwrap();
    let sessions = session_page["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0]["id"], "session-2");
    assert_eq!(sessions[1]["id"], "session-1");
    assert_eq!(sessions[1]["full_listen_count"], 2);
    assert_eq!(sessions[1]["autoplay_full_listen_count"], 1);
    assert_eq!(sessions[1]["full_listens"].as_array().unwrap().len(), 2);
    assert_eq!(
        sessions[1]["full_listens"][0]["track_playback_id"],
        "playback-1"
    );
    assert_eq!(
        sessions[1]["full_listens"][1]["track_playback_id"],
        "playback-2"
    );
    assert_eq!(app.get("/api/playback-sessions?limit=0").status, 400);
    assert_eq!(app.get("/api/playback-sessions/missing").status, 404);
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recent_session_preserves_album_start_when_starting_track_is_skipped() {
    let fixture = TestFixture::new();
    for (file, title, number) in [
        ("first.flac", "First Song", 1),
        ("second.flac", "Second Song", 2),
    ] {
        write_tagged_flac(
            &fixture.music_dir.join(file),
            title,
            &["Album Artist"],
            Some("Shared Album"),
            Some("Album Artist"),
            Some(number),
            Some(1),
            Some(2026),
            Some("Rock"),
        );
    }
    write_tagged_flac(
        &fixture.music_dir.join("post.flac"),
        "Post Album Song",
        &["Other Artist"],
        Some("Other Album"),
        Some("Other Artist"),
        Some(1),
        Some(1),
        Some(2026),
        Some("Jazz"),
    );
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_mixes_ready();
    let pool = app_database(&fixture.data_dir).await;
    let first_id = track_id_by_title(&pool, "First Song").await;
    let second_id = track_id_by_title(&pool, "Second Song").await;
    let post_album_id = track_id_by_title(&pool, "Post Album Song").await;
    let album_id = sqlx::query_scalar::<_, i64>("SELECT album_id FROM tracks WHERE id = ?")
        .bind(first_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    // The manually selected starting Track never qualifies and therefore has
    // no row. A later autoplayed Full Listen still creates the Session with the
    // original Album and starting-Track metadata intact.
    let body = full_listen_body(
        second_id,
        "album",
        album_id,
        first_id,
        "album-start",
        "2026-12-25T09:00:00Z",
        "2026-12-25T10:00:00Z",
        250,
        500,
    );
    let response = put_full_listen(app.port, "album-session", "album-auto-1", &body).unwrap();
    assert_eq!(response.status, 201, "{}", response.body);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&response.body).unwrap()["is_autoplay"],
        true
    );

    // A recommendation after the selected Album remains in this same Session
    // under the original Album and skipped starting-Track metadata.
    let post_album_body = full_listen_body(
        post_album_id,
        "album",
        album_id,
        first_id,
        "album-start",
        "2026-12-25T09:00:00Z",
        "2026-12-25T11:00:00Z",
        250,
        500,
    );
    let post_album =
        put_full_listen(app.port, "album-session", "album-auto-2", &post_album_body).unwrap();
    assert_eq!(post_album.status, 201, "{}", post_album.body);

    let session: serde_json::Value =
        serde_json::from_str(&app.get("/api/playback-sessions/album-session").body).unwrap();
    assert_eq!(session["selection"]["kind"], "album");
    assert_eq!(session["selection"]["id"].as_i64(), Some(album_id));
    assert_eq!(session["selection"]["title"], "Shared Album");
    assert_eq!(session["starting_track"]["id"].as_i64(), Some(first_id));
    assert_eq!(session["starting_track"]["title"], "First Song");
    assert_eq!(session["starting_track_playback_id"], "album-start");
    assert_eq!(session["started_at"], "2026-12-25T09:00:00.000Z");
    assert_eq!(session["latest_full_listen_at"], "2026-12-25T11:00:00.000Z");
    assert_eq!(session["full_listen_count"], 2);
    assert_eq!(session["autoplay_full_listen_count"], 2);
    assert_eq!(session["full_listens"].as_array().unwrap().len(), 2);
    assert_eq!(
        session["full_listens"][0]["track"]["id"].as_i64(),
        Some(second_id)
    );
    assert_eq!(
        session["full_listens"][1]["track"]["id"].as_i64(),
        Some(post_album_id)
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM track_full_listens WHERE track_id = ?")
            .bind(first_id)
            .fetch_one(&pool)
            .await
            .unwrap(),
        0,
        "the skipped starting Track must not appear in Recent Full Listens"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM track_full_listens")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2,
        "only the two qualifying auto-played Tracks are recorded; no Track Skip row exists"
    );

    for path in ["/recent", "/"] {
        let page = app.get(path);
        assert_eq!(page.status, 200, "{path}: {}", page.body);
        assert!(recent_session_ids(&page.body).is_empty(), "{path}");
        assert_eq!(count_occurrences(&page.body, "class=\"recent-track\""), 2);
        let post = page.body.find(">Post Album Song</a>").unwrap();
        let second = page.body.find(">Second Song</a>").unwrap();
        assert!(
            post < second,
            "default history should be reverse chronological"
        );
        assert!(page.body.contains("Other Artist"));
        assert!(page.body.contains("Other Album · Autoplay"));
        assert!(page.body.contains("Full Listen details"));
        assert!(page.body.contains("data-local-datetime"));
        assert!(page.body.contains("title=\"2026-12-25T11:00:00.000Z\""));
    }

    let grouped = app.get("/recent?view=sessions");
    assert_eq!(grouped.status, 200);
    assert_eq!(recent_session_ids(&grouped.body), vec!["album-session"]);
    let section = recent_session_section(&grouped.body, "album-session");
    assert!(section.contains(">Shared Album</a>"), "{section}");
    assert!(section.contains("Album"), "{section}");
    assert!(section.contains("Starting Track"), "{section}");
    assert!(section.contains(">First Song</a>"), "{section}");
    assert!(section.contains("2 autoplay Full Listens"), "{section}");
    assert!(section.contains("Session &amp; Full Listen details (2)"));
    assert_eq!(
        recent_full_listen_titles(section),
        vec!["Second Song", "Post Album Song"],
        "{section}"
    );
    assert!(!section.contains("Track Skip"));
    assert!(!section.contains("data-play-id="));
    assert!(!section.contains(">progress<"));
    assert!(!section.contains(">skipped<"));

    let mixes = app.get("/mixes");
    assert!(!mixes.body.contains("data-session-id="));
    assert!(!mixes.body.contains("class=\"recent-track\""));

    let fragment = http_get_hx(app.port, "/recent").unwrap();
    assert_eq!(fragment.status, 200);
    assert!(!fragment.body.contains("<!doctype html>"));
    assert_eq!(
        count_occurrences(&fragment.body, "class=\"recent-track\""),
        2
    );
    assert!(recent_session_ids(&fragment.body).is_empty());
    pool.close().await;
}

#[test]
fn manual_rescan_reconciles_library_and_retains_full_listens() {
    let fixture = TestFixture::new();
    for (file, title, artist, album) in [
        ("a.flac", "Keep Title", "Keep Artist", "Keep Album"),
        ("b.flac", "Old Title", "Old Artist", "Old Album"),
        ("c.flac", "Stable Title", "Stable Artist", "Stable Album"),
    ] {
        write_tagged_flac(
            &fixture.music_dir.join(file),
            title,
            &[artist],
            Some(album),
            None,
            Some(1),
            Some(1),
            Some(2024),
            Some("Test"),
        );
    }

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();
    let initial_index = app.get("/library");
    assert!(initial_index.body.contains("Rescan Library"));
    assert!(initial_index.body.contains("action=\"/rescan\""));

    let old_audio_url = track_audio_url_for(&app, "Old Artist", "Old Album", "Old Title");
    let old_track_id = track_id_from_audio_url(&old_audio_url);
    let full_listen_body = manual_track_full_listen_body(
        old_track_id,
        "rescan-playback",
        "2026-12-25T10:00:00Z",
        250,
        500,
    );
    let full_listen_response = put_full_listen(
        app.port,
        "rescan-session",
        "rescan-playback",
        &full_listen_body,
    )
    .unwrap();
    assert_eq!(full_listen_response.status, 201);

    write_tagged_flac(
        &fixture.music_dir.join("a.flac"),
        "Keep Updated",
        &["Keep Artist"],
        Some("Keep Album"),
        None,
        Some(1),
        Some(1),
        Some(2024),
        Some("Test"),
    );
    fs::rename(
        fixture.music_dir.join("b.flac"),
        fixture.music_dir.join("renamed.flac"),
    )
    .unwrap();
    write_tagged_flac(
        &fixture.music_dir.join("d.flac"),
        "New Title",
        &["New Artist"],
        Some("New Album"),
        None,
        Some(1),
        Some(1),
        Some(2024),
        Some("Test"),
    );
    let snapshot_before = music_snapshot(&fixture.music_dir);

    let response = http_request(app.port, "POST", "/rescan", &[], None).unwrap();
    assert_eq!(response.status, 303);
    assert_eq!(response.header("location"), Some("/library"));
    app.wait_until_scan_completed();

    let final_index = app.get("/library");
    assert!(final_index.body.contains("4 Media Files discovered"));
    assert!(final_index.body.contains("2 added"));
    assert!(final_index.body.contains("1 updated"));
    assert!(final_index.body.contains("1 unchanged"));
    assert!(final_index.body.contains("1 removed"));
    assert!(final_index.body.contains(">Keep Artist</a>"));
    assert!(final_index.body.contains(">Stable Artist</a>"));
    assert!(final_index.body.contains(">Old Artist</a>"));
    assert!(final_index.body.contains(">New Artist</a>"));
    assert!(
        track_audio_url_for(&app, "Keep Artist", "Keep Album", "Keep Updated").ends_with("/audio")
    );
    assert!(
        track_audio_url_for(&app, "Stable Artist", "Stable Album", "Stable Title")
            .ends_with("/audio")
    );
    assert!(track_audio_url_for(&app, "Old Artist", "Old Album", "Old Title").ends_with("/audio"));
    assert!(track_audio_url_for(&app, "New Artist", "New Album", "New Title").ends_with("/audio"));
    assert_eq!(
        app.get(&format!("/tracks/{old_track_id}")).status,
        200,
        "a rename with unchanged normalized identity retains the logical Track"
    );

    let full_listens_response = app.get("/api/full-listens");
    let full_listen_page: serde_json::Value =
        serde_json::from_str(&full_listens_response.body).unwrap();
    let full_listens = full_listen_page["full_listens"].as_array().unwrap();
    assert!(full_listens.iter().any(|full_listen| {
        full_listen["track"]["id"].as_i64() == Some(old_track_id)
            && full_listen["track"]["media_file_path"].as_str() == Some("b.flac")
    }));
    assert_eq!(app.get("/api/playback-sessions/rescan-session").status, 200);
    assert_eq!(music_snapshot(&fixture.music_dir), snapshot_before);
}

#[test]
fn manual_rescan_htmx_returns_updated_library_fragment() {
    let fixture = TestFixture::new();
    copy_fixture(&fixture.music_dir, "track.flac", "song.flac");
    let envs = [
        ("MY_BUDDY_MATT_TEST_SCAN_BATCH_SIZE", "1"),
        ("MY_BUDDY_MATT_TEST_SCAN_DELAY_MS", "1000"),
    ];
    let app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &envs);
    app.wait_until_scan_completed();

    let response =
        http_request(app.port, "POST", "/rescan", &[("HX-Request", "true")], None).unwrap();
    assert_eq!(response.status, 202);
    assert!(response.body.contains("id=\"library-live\""));
    assert!(response.body.contains("data-scan-state=\"scanning\""));
    assert!(response.body.contains("hx-trigger=\"every 1s\""));
    assert!(response.body.contains("Rescan Library"));
    app.wait_until_scan_completed();
}

#[test]
fn player_volume_controls_are_available_before_selection_and_outside_htmx_swaps() {
    let fixture = TestFixture::new();
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_mixes_ready();

    let page = app.get("/");
    assert_eq!(page.status, 200);
    assert!(page.body.contains(
        "id=\"player-volume\" type=\"range\" min=\"0\" max=\"100\" value=\"100\" step=\"1\" aria-label=\"Volume\""
    ));
    assert!(!page.body.contains("id=\"player-volume-value\""));
    assert!(page.body.contains(
        "id=\"player-mute\" class=\"player-icon-button\" type=\"button\" aria-pressed=\"false\" aria-label=\"Mute\" data-icon=\"volume\""
    ));
    assert!(page.body.contains("data-volume-icon=\"volume\""));
    assert!(page.body.contains("data-volume-icon=\"muted\""));
    assert!(!page.body.contains(">Mute</button>"));
    assert!(page.body.contains(
        "id=\"player-skip\" class=\"player-icon-button\" type=\"button\" aria-label=\"Skip Track\" disabled"
    ));
    assert!(page.body.contains("data-player-icon=\"skip\""));
    assert!(page.body.contains("data-player-icon=\"play\""));
    assert!(page.body.contains("data-player-icon=\"pause\""));
    assert!(page.body.contains("id=\"player-expand\""));
    assert!(page.body.contains("id=\"player-details\""));
    assert!(
        page.body
            .contains("<details id=\"player-queue\" class=\"player-queue\">")
    );
    assert!(
        page.body
            .contains("id=\"player-queue-toggle\" aria-label=\"Up Next, 0 Tracks\"")
    );
    assert!(
        page.body
            .contains("id=\"player-queue-list\" aria-label=\"Up Next Tracks\" hidden")
    );
    assert!(
        page.body.find("id=\"player-details\"").unwrap()
            < page.body.find("id=\"player-queue\"").unwrap()
    );
    assert!(!page.body.contains(">Play</button>"));
    assert!(!page.body.contains(">Skip Track</button>"));

    let volume_start = page
        .body
        .find("<input id=\"player-volume\"")
        .expect("volume slider should be rendered");
    let volume_end = page.body[volume_start..]
        .find('>')
        .map(|offset| volume_start + offset)
        .unwrap();
    assert!(!page.body[volume_start..=volume_end].contains("disabled"));

    let main_end = page.body.find("</main>").unwrap();
    let player_start = page.body.find("<footer id=\"player\"").unwrap();
    assert!(
        main_end < player_start,
        "the persistent player must remain outside the HTMX-swapped main element"
    );

    let fragment = app.get("/library/fragment");
    assert_eq!(fragment.status, 200);
    assert!(!fragment.body.contains("id=\"player-volume\""));
    assert!(!fragment.body.contains("id=\"player-skip\""));
    assert!(!fragment.body.contains("<footer id=\"player\""));

    for path in ["/mixes", "/recent"] {
        let full_page = app.get(path);
        assert_eq!(full_page.status, 200);
        assert!(full_page.body.contains("<footer id=\"player\""));
        assert!(full_page.body.contains("id=\"player-volume\""));

        let htmx_fragment = http_get_hx(app.port, path).unwrap();
        assert_eq!(htmx_fragment.status, 200);
        assert!(!htmx_fragment.body.contains("<footer id=\"player\""));
        assert!(!htmx_fragment.body.contains("id=\"player-volume\""));
        assert!(!htmx_fragment.body.contains("id=\"player-skip\""));
    }
    assert_eq!(app.get("/static/app.js").status, 200);
    assert_eq!(app.get("/static/styles.css").status, 200);
}

#[test]
fn normalized_metadata_deduplicates_media_files() {
    let fixture = TestFixture::new();
    fs::create_dir_all(fixture.music_dir.join("nested")).unwrap();
    write_tagged_flac(
        &fixture.music_dir.join("a.flac"),
        "Same Title",
        &["Artist Name"],
        Some("Same Album"),
        Some("Album Artist"),
        Some(1),
        Some(1),
        Some(2024),
        Some("Rock"),
    );
    write_tagged_flac(
        &fixture.music_dir.join("nested/b.flac"),
        "same title",
        &["artist name"],
        Some("same album"),
        Some("album artist"),
        Some(1),
        Some(1),
        Some(2024),
        Some("Rock"),
    );
    let snapshot_before = music_snapshot(&fixture.music_dir);

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();

    let index = app.get("/library");
    let artist_href = link_to(&index.body, "Artist Name");
    let artist_page = app.get(&artist_href);
    let album_href = link_to(&artist_page.body, "Same Album");
    let album_page = app.get(&album_href);
    assert_eq!(
        count_occurrences(&album_page.body, "data-play-track"),
        1,
        "normalized duplicates should have one logical album play control"
    );

    let track_href = link_to(&album_page.body, "Same Title");
    let track_page = app.get(&track_href);
    assert_eq!(track_page.status, 200);
    assert!(track_page.body.contains("a.flac"));
    assert!(track_page.body.contains("nested/b.flac"));
    assert_eq!(music_snapshot(&fixture.music_dir), snapshot_before);
}

#[test]
fn missing_identity_metadata_remains_separate_with_visible_diagnostics() {
    let fixture = TestFixture::new();
    fs::create_dir_all(fixture.music_dir.join("nested")).unwrap();
    for path in ["a.flac", "nested/b.flac"] {
        write_tagged_flac(
            &fixture.music_dir.join(path),
            "Same Title",
            &["Same Artist"],
            None,
            None,
            Some(1),
            Some(1),
            Some(2024),
            Some("Rock"),
        );
    }
    let snapshot_before = music_snapshot(&fixture.music_dir);

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();

    let index = app.get("/library");
    let artist_href = link_to(&index.body, "Same Artist");
    let artist_page = app.get(&artist_href);
    let album_href = link_to(&artist_page.body, "Unknown Album");
    let album_page = app.get(&album_href);
    let ids = track_ids(&album_page.body);
    assert_eq!(ids.len(), 2, "missing Album must not merge Media Files");
    assert_ne!(ids[0], ids[1]);
    assert_eq!(count_occurrences(&album_page.body, ">Same Title</a>"), 2);

    let pages: Vec<_> = ids
        .iter()
        .map(|id| app.get(&format!("/tracks/{id}")))
        .collect();
    for page in &pages {
        assert_eq!(page.status, 200);
        assert!(
            page.body
                .contains("missing normalized Track identity component(s): album")
        );
        assert_eq!(count_occurrences(&page.body, "<li>"), 1);
    }
    assert!(pages.iter().any(|page| page.body.contains("a.flac")));
    assert!(pages.iter().any(|page| page.body.contains("nested/b.flac")));
    assert_eq!(music_snapshot(&fixture.music_dir), snapshot_before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preferred_media_file_falls_back_and_zero_file_track_is_hidden() {
    let fixture = TestFixture::new();
    for path in ["a.flac", "b.flac"] {
        write_tagged_flac(
            &fixture.music_dir.join(path),
            "Same Title",
            &["Same Artist"],
            Some("Same Album"),
            None,
            Some(1),
            Some(1),
            Some(2024),
            Some("Rock"),
        );
    }

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();
    let audio_url = track_audio_url_for(&app, "Same Artist", "Same Album", "Same Title");
    let track_id = track_id_from_audio_url(&audio_url);
    let pool = app_database(&fixture.data_dir).await;
    let preferred_path = sqlx::query_scalar::<_, String>(
        "SELECT mf.path FROM tracks t \
         JOIN media_files mf ON mf.id = t.preferred_media_file_id AND mf.track_id = t.id \
         WHERE t.id = ?",
    )
    .bind(track_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(preferred_path, "a.flac");

    fs::remove_file(fixture.music_dir.join("a.flac")).unwrap();
    let snapshot_before = music_snapshot(&fixture.music_dir);
    let response = http_request(app.port, "POST", "/rescan", &[], None).unwrap();
    assert_eq!(response.status, 303);
    app.wait_until_scan_completed();

    let fallback_path = sqlx::query_scalar::<_, String>(
        "SELECT mf.path FROM tracks t \
         JOIN media_files mf ON mf.id = t.preferred_media_file_id AND mf.track_id = t.id \
         WHERE t.id = ?",
    )
    .bind(track_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(fallback_path, "b.flac");
    let fallback_audio = app.get(&audio_url);
    assert_eq!(fallback_audio.status, 200);
    assert_eq!(
        fallback_audio.raw_body,
        fs::read(fixture.music_dir.join("b.flac")).unwrap()
    );
    assert_eq!(music_snapshot(&fixture.music_dir), snapshot_before);

    fs::remove_file(fixture.music_dir.join("b.flac")).unwrap();
    let snapshot_before = music_snapshot(&fixture.music_dir);
    let response = http_request(app.port, "POST", "/rescan", &[], None).unwrap();
    assert_eq!(response.status, 303);
    app.wait_until_scan_completed();

    let retained = sqlx::query_as::<_, (i64, i64, Option<i64>)>(
        "SELECT (SELECT COUNT(*) FROM tracks WHERE id = ?), \
                (SELECT COUNT(*) FROM media_files WHERE track_id = ?), \
                (SELECT preferred_media_file_id FROM tracks WHERE id = ?)",
    )
    .bind(track_id)
    .bind(track_id)
    .bind(track_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(retained, (1, 0, None));
    pool.close().await;

    assert_eq!(app.get(&format!("/tracks/{track_id}")).status, 404);
    assert_eq!(app.get(&audio_url).status, 404);
    let index = app.get("/library");
    assert!(index.body.contains("Your Library is empty"));
    assert!(!index.body.contains(">Same Artist</a>"));
    assert_eq!(music_snapshot(&fixture.music_dir), snapshot_before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn migration_0007_deletes_raw_history_and_preserves_library_mixes_and_enrichment() {
    let fixture = TestFixture::new();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(fixture.data_dir.join("app.db"))
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();

    let migration_dir = fixture._temp.path().join("migrations-0006");
    fs::create_dir_all(&migration_dir).unwrap();
    for (filename, sql) in [
        ("0001_init.sql", include_str!("../migrations/0001_init.sql")),
        (
            "0002_library.sql",
            include_str!("../migrations/0002_library.sql"),
        ),
        (
            "0003_scan_lifecycle.sql",
            include_str!("../migrations/0003_scan_lifecycle.sql"),
        ),
        (
            "0004_play_events.sql",
            include_str!("../migrations/0004_play_events.sql"),
        ),
        (
            "0005_logical_tracks.sql",
            include_str!("../migrations/0005_logical_tracks.sql"),
        ),
        (
            "0006_mixes_enrichment.sql",
            include_str!("../migrations/0006_mixes_enrichment.sql"),
        ),
    ] {
        fs::write(migration_dir.join(filename), sql).unwrap();
    }
    sqlx::migrate::Migrator::new(migration_dir.as_path())
        .await
        .unwrap()
        .run(&pool)
        .await
        .unwrap();

    sqlx::raw_sql(
        r#"
        INSERT INTO users (id, display_name, role, created_at)
          VALUES (7, 'Legacy Host', 'host', '2024-01-01T00:00:00Z');
        INSERT INTO artists (id, name) VALUES (10, 'Legacy Artist');
        INSERT INTO albums (id, title, album_artist_id)
          VALUES (20, 'Legacy Album', 10);
        INSERT INTO tracks (
          id, title, album_id, duration_ms, normalized_identity_key
        ) VALUES (1, 'Legacy Title', 20, 1000, 'legacy-identity');
        INSERT INTO media_files (
          id, track_id, path, file_size, modified_ns
        ) VALUES (30, 1, 'old.flac', 1, 1);
        UPDATE tracks SET preferred_media_file_id = 30 WHERE id = 1;
        INSERT INTO track_artists (track_id, artist_id, position) VALUES (1, 10, 0);
        INSERT INTO track_enrichment (
          track_id, analyzer_name, analyzer_version, source_media_file_id,
          source_media_file_path, source_sha256, bpm
        ) VALUES (1, 'essentia', '2.1-beta6-test', 30, 'old.flac', 'abc123', 120.0);
        INSERT INTO mixes (
          id, user_id, mix_type, theme, generation_key, selection_inputs_json, weights_json
        ) VALUES (40, 7, 'discovery', 'rock', 'legacy-generation', '{}', '{}');
        INSERT INTO mix_tracks (
          mix_id, position, track_id, score, snapshot_title, snapshot_artist_names,
          snapshot_album_title, snapshot_genres_display, snapshot_duration_ms
        ) VALUES (40, 0, 1, 0.5, 'Snapshot Title', 'Snapshot Artist',
                  'Snapshot Album', 'rock', 1000);
        INSERT INTO play_events (
          id, user_id, track_id, legacy_track_id, track_title, track_path, event_type,
          recorded_at, position_ms, duration_ms, full_listen, is_legacy, mix_id
        ) VALUES
          (101, 7, 1, NULL, 'Legacy Title', 'old.flac', 'progress',
           '2024-01-02T00:00:00Z', 600, 1000, 1, 0, 40),
          (102, 7, 1, NULL, 'Legacy Title', 'old.flac', 'started',
           '2024-01-03T00:00:00Z', 0, 1000, 0, 0, NULL);
        "#,
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::migrate!("./migrations").run(&pool).await.unwrap();

    let raw_table_count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'play_events'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(raw_table_count, 0, "raw Play Event history must be dropped");
    for table in [
        "artists",
        "albums",
        "tracks",
        "media_files",
        "mixes",
        "mix_tracks",
        "track_enrichment",
    ] {
        let count = sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1, "migration must preserve {table}");
    }
    let snapshot = sqlx::query_as::<_, (String, String, String)>(
        "SELECT snapshot_title, snapshot_artist_names, snapshot_album_title          FROM mix_tracks WHERE mix_id = 40",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        snapshot,
        (
            "Snapshot Title".to_string(),
            "Snapshot Artist".to_string(),
            "Snapshot Album".to_string()
        )
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT analyzer_version FROM track_enrichment WHERE track_id = 1"
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        "2.1-beta6-test"
    );
    for table in ["playback_sessions", "track_full_listens"] {
        assert_eq!(
            sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM {table}"))
                .fetch_one(&pool)
                .await
                .unwrap(),
            0,
            "deleted raw callbacks must not be migrated into synthetic Sessions"
        );
    }
    pool.close().await;
}

// ---------------------------------------------------------------------------
// Mix / Enrichment integration tests
// ---------------------------------------------------------------------------

fn mix_card_section<'a>(body: &'a str, kind: &str) -> &'a str {
    let marker = format!("id=\"mix-candidate-{kind}\"");
    let marker_start = body
        .find(&marker)
        .unwrap_or_else(|| panic!("mix card {kind:?} not found in page"));
    let start = body[..marker_start]
        .rfind("<article")
        .expect("mix card should be an article");
    let end = body[start..]
        .find("</article>")
        .expect("mix card should have a closing tag")
        + start;
    &body[start..end]
}

fn mix_detail_section<'a>(body: &'a str, kind: &str) -> &'a str {
    let marker = format!("data-selected-mix-kind=\"{kind}\"");
    let marker_start = body
        .find(&marker)
        .unwrap_or_else(|| panic!("selected mix detail {kind:?} not found in page"));
    let start = body[..marker_start]
        .rfind("<section")
        .expect("mix detail should be a section");
    let mut depth = 0usize;
    let mut cursor = start;
    loop {
        let open = body[cursor..]
            .find("<section")
            .map(|offset| cursor + offset);
        let close = body[cursor..]
            .find("</section>")
            .map(|offset| cursor + offset);
        match (open, close) {
            (Some(open_at), Some(close_at)) if open_at < close_at => {
                depth += 1;
                cursor = open_at + "<section".len();
            }
            (_, Some(close_at)) => {
                depth = depth.saturating_sub(1);
                cursor = close_at + "</section>".len();
                if depth == 0 {
                    return &body[start..cursor];
                }
            }
            (_, None) => panic!("mix detail should have a closing tag"),
        }
    }
}

fn mix_track_ids(body: &str, kind: &str) -> Vec<i64> {
    let section = mix_detail_section(body, kind);
    const MARKER: &str = "data-track-id=\"";
    section
        .match_indices(MARKER)
        .map(|(index, _)| {
            let value = &section[index + MARKER.len()..];
            let end = value.find('"').expect("Track ID attribute should end");
            value[..end].parse().expect("Track ID should be numeric")
        })
        .collect()
}

fn mix_generation_key(body: &str, kind: &str) -> String {
    let section = mix_card_section(body, kind);
    const MARKER: &str = "data-mix-generation-key=\"";
    let start = section
        .find(MARKER)
        .unwrap_or_else(|| panic!("mix card {kind:?} should expose a generation key"))
        + MARKER.len();
    let end = section[start..]
        .find('"')
        .expect("generation key attribute should end");
    section[start..start + end].to_string()
}

fn sha256_hex(path: &Path) -> String {
    use sha2::{Digest, Sha256};
    let bytes = fs::read(path).unwrap();
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    format!("{:x}", hasher.finalize())
}

fn build_valid_sidecar(source_sha256: &str) -> serde_json::Value {
    let scores = (0..87)
        .map(|index| {
            serde_json::json!({
                "index": index,
                "label": format!("genre_{index:02}"),
                "score": 0.5,
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({
        "schema_version": "my-buddy-matt/essentia-sidecar-v1",
        "status": "ok",
        "source": { "sha256": source_sha256 },
        "analyzer": { "name": "essentia", "version": "2.1-beta6-test" },
        "models": {
            "embedding": {
                "name": "discogs-effnet-bs64-1",
                "version": "1",
                "sha256": "3ed9af50d5367c0b9c795b294b00e7599e4943244f4cbd376869f3bfc87721b1"
            },
            "classifier": {
                "name": "mtg_jamendo_genre-discogs-effnet-1",
                "version": "1",
                "sha256": "a46f94fd85b03b403d6498a820e3ee652e05a24fc2a344d84545ac36224e698e"
            },
        },
        "genres": { "scores": scores },
        "low_level": {
            "bpm": 120.0,
            "key": "C",
            "scale": "major",
            "energy": { "rms": 0.25 },
            "loudness": {
                "integrated_lufs": -14.0,
                "loudness_range_lu": 4.0,
                "true_peak_dbfs": -1.0
            },
        },
        "runtime": {},
        "warnings": [],
        "errors": [],
    })
}

fn build_music_extractor_summary() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../docs/research/essentia-spike/music-extractor-summary.example.json"
    ))
    .expect("recorded MusicExtractor summary fixture")
}

fn assert_json_values_close(actual: &serde_json::Value, expected: &serde_json::Value, path: &str) {
    use serde_json::Value;

    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => {
            assert_eq!(actual.len(), expected.len(), "object size at {path}");
            for (key, expected_value) in expected {
                let actual_value = actual
                    .get(key)
                    .unwrap_or_else(|| panic!("missing object key at {path}.{key}"));
                assert_json_values_close(actual_value, expected_value, &format!("{path}.{key}"));
            }
        }
        (Value::Array(actual), Value::Array(expected)) => {
            assert_eq!(actual.len(), expected.len(), "array length at {path}");
            for (index, (actual_value, expected_value)) in actual.iter().zip(expected).enumerate() {
                assert_json_values_close(actual_value, expected_value, &format!("{path}[{index}]"));
            }
        }
        (Value::Number(actual), Value::Number(expected)) => {
            let actual = actual.as_f64().expect("actual JSON number");
            let expected = expected.as_f64().expect("expected JSON number");
            let tolerance = expected.abs().max(1.0) * 1e-12;
            assert!(
                (actual - expected).abs() <= tolerance,
                "{path}: {actual} differs from {expected} beyond {tolerance}"
            );
        }
        (Value::String(actual), Value::String(expected)) => {
            assert_eq!(actual, expected, "string at {path}")
        }
        (Value::Bool(actual), Value::Bool(expected)) => {
            assert_eq!(actual, expected, "boolean at {path}")
        }
        (Value::Null, Value::Null) => {}
        _ => panic!("JSON type mismatch at {path}"),
    }
}

async fn host_user_id(pool: &sqlx::SqlitePool) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE role = 'host' LIMIT 1")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn track_id_by_title(pool: &sqlx::SqlitePool, title: &str) -> i64 {
    sqlx::query_scalar::<_, i64>("SELECT id FROM tracks WHERE title = ?")
        .bind(title)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Insert one qualifying Full Listen with a controlled first-crossing timestamp.
/// Each fixture row gets its own manual-Track Session and Track Playback.
async fn insert_full_listen_at(
    pool: &sqlx::SqlitePool,
    user_id: i64,
    track_id: i64,
    crossed_at: &str,
    listened_ms: i64,
    reported_duration_ms: i64,
) {
    let track = sqlx::query_as::<_, (String, i64, String, i64, String, String, i64)>(
        "SELECT t.title, t.album_id, a.title, mf.id, mf.path, \
            COALESCE((SELECT group_concat(name, ', ') FROM ( \
              SELECT ar.name AS name FROM track_artists ta \
              JOIN artists ar ON ar.id = ta.artist_id \
              WHERE ta.track_id = t.id ORDER BY ta.position, ar.name \
            )), album_artist.name), t.duration_ms \
         FROM tracks t \
         JOIN albums a ON a.id = t.album_id \
         JOIN artists album_artist ON album_artist.id = a.album_artist_id \
         JOIN media_files mf ON mf.id = t.preferred_media_file_id AND mf.track_id = t.id \
         WHERE t.id = ?",
    )
    .bind(track_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let sequence = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) + 1 FROM playback_sessions")
        .fetch_one(pool)
        .await
        .unwrap();
    let session_id = format!("fixture-session-{sequence}");
    let playback_id = format!("fixture-playback-{sequence}");
    sqlx::query(
        "INSERT INTO playback_sessions ( \
           user_id, id, selection_kind, selected_track_id, selection_title, \
           starting_track_id, starting_track_playback_id, starting_track_title, \
           starting_track_artist_names, started_at, metadata_hash \
         ) VALUES (?, ?, 'track', ?, ?, ?, ?, ?, ?, ?, 'fixture')",
    )
    .bind(user_id)
    .bind(&session_id)
    .bind(track_id)
    .bind(&track.0)
    .bind(track_id)
    .bind(&playback_id)
    .bind(&track.0)
    .bind(&track.5)
    .bind(crossed_at)
    .execute(pool)
    .await
    .unwrap();
    let duration_ms = if track.6 > 0 {
        track.6
    } else {
        reported_duration_ms
    };
    let duration_source = if track.6 > 0 { "library" } else { "client" };
    sqlx::query(
        "INSERT INTO track_full_listens ( \
           user_id, session_id, track_playback_id, track_id, album_id, media_file_id, \
           track_title, track_artist_names, album_title, media_file_path, \
           duration_ms, reported_duration_ms, duration_source, listened_ms, position_ms, \
           crossed_at, request_hash \
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'fixture')",
    )
    .bind(user_id)
    .bind(&session_id)
    .bind(&playback_id)
    .bind(track_id)
    .bind(track.1)
    .bind(track.3)
    .bind(&track.0)
    .bind(&track.5)
    .bind(&track.2)
    .bind(&track.4)
    .bind(duration_ms)
    .bind(reported_duration_ms)
    .bind(duration_source)
    .bind(listened_ms)
    .bind(listened_ms.min(reported_duration_ms))
    .bind(crossed_at)
    .execute(pool)
    .await
    .unwrap();
}

fn rfc3339_days_ago(days: i64) -> String {
    (chrono::Utc::now() - chrono::Duration::days(days))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixes_page_renders_four_candidates_and_saves_nothing_before_play() {
    let fixture = TestFixture::new();
    write_tagged_flac_with_genres(
        &fixture.music_dir.join("alpha.flac"),
        "Alpha Song",
        "Alpha Artist",
        "Alpha Album",
        &["Rock", "Indie"],
    );
    write_tagged_flac_with_genres(
        &fixture.music_dir.join("beta.flac"),
        "Beta Song",
        "Beta Artist",
        "Beta Album",
        &["Jazz"],
    );

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_mixes_ready();

    let page = app.get("/mixes");
    assert_eq!(page.status, 200);
    assert_eq!(count_occurrences(&page.body, "data-mix-kind="), 4);
    assert_eq!(
        count_occurrences(&page.body, "class=\"mix-card-artwork\""),
        4
    );
    assert_eq!(count_occurrences(&page.body, "data-selected-mix-kind="), 1);
    assert_eq!(count_occurrences(&page.body, "class=\"mix-track-list\""), 1);
    assert_eq!(
        count_occurrences(&page.body, ">Play first Track</button>"),
        4
    );
    assert!(page.body.contains("2 Tracks"));
    assert!(page.body.contains(">Details</summary>"));
    assert!(page.body.contains(">Advanced</summary>"));
    assert!(page.body.contains("generation_key"));
    assert!(!page.body.contains("Recent Sessions"));
    assert_eq!(app.get("/mixes?candidate=unknown").status, 400);

    for kind in ["popular_30", "popular_90", "deep_cuts", "discovery"] {
        assert!(
            page.body.contains(&format!("id=\"mix-candidate-{kind}\"")),
            "page should render the stable {kind} Mix anchor"
        );
        assert!(
            page.body.contains(&format!("data-mix-kind=\"{kind}\"")),
            "page should render the {kind} Mix card"
        );
        let candidate_page = app.get(&format!("/mixes?candidate={kind}"));
        assert_eq!(candidate_page.status, 200);
        let ids = mix_track_ids(&candidate_page.body, kind);
        assert_eq!(
            ids.len(),
            2,
            "{kind} should show both tracks (eligible + fill)"
        );
        assert_eq!(
            count_occurrences(&candidate_page.body, "data-selected-mix-kind="),
            1
        );
    }
    let discovery_page = app.get("/mixes?candidate=discovery");
    assert_eq!(discovery_page.status, 200);
    assert!(
        discovery_page
            .body
            .contains("href=\"/mixes?candidate=discovery#mix-candidate-discovery\"")
    );
    let discovery_ids = mix_track_ids(&discovery_page.body, "discovery");
    assert_eq!(
        discovery_ids.len(),
        2,
        "both Tracks should be Discovery-eligible"
    );

    // Every playable candidate button carries its identity and generation key.
    assert_play_triggers_expose_identity(&page.body);
    assert_eq!(
        count_occurrences(&page.body, "data-play-mix"),
        1,
        "only the selected Candidate detail offers full-context Play Mix"
    );
    let (candidate_summaries, selected_detail) = page
        .body
        .split_once("<section class=\"mix-candidate-detail\"")
        .unwrap();
    assert!(!candidate_summaries.contains("data-play-mix"));
    assert!(selected_detail.contains("data-play-mix data-mix-generation-key="));
    assert!(selected_detail.contains(">Play Mix</button>"));
    assert!(page.body.contains("data-track-artists=\"Alpha Artist\""));
    assert!(page.body.contains("data-track-album=\"Alpha Album\""));
    assert!(page.body.contains("data-track-artists=\"Beta Artist\""));
    assert!(page.body.contains("data-track-album=\"Beta Album\""));
    let generation_key = mix_generation_key(&discovery_page.body, "discovery");
    assert!(!generation_key.is_empty());
    assert!(page.body.contains("Candidate only · not saved"));

    // Viewing candidates must not persist anything.
    let pool = app_database(&fixture.data_dir).await;
    for table in [
        "mixes",
        "mix_tracks",
        "playback_sessions",
        "track_full_listens",
        "track_enrichment",
    ] {
        let count = sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0, "{table} must stay empty before first playback");
    }

    // Embedded genres were normalized during the scan.
    let genre_count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM media_file_genres")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(genre_count, 3, "Rock, Indie, and Jazz should be stored");
    pool.close().await;

    for path in ["/recent", "/"] {
        let page = app.get(path);
        assert_eq!(page.status, 200, "{path}: {}", page.body);
        assert!(page.body.contains("No Full Listens yet"), "{path}");
        assert!(page.body.contains("data-recent-empty"), "{path}");
        assert!(recent_session_ids(&page.body).is_empty(), "{path}");
    }
    let sessions = app.get("/recent?view=sessions");
    assert!(sessions.body.contains("No Recent Sessions yet"));
    assert!(sessions.body.contains("data-recent-empty"));
    let mixes = app.get("/mixes");
    assert!(!mixes.body.contains("data-recent-empty"));
    assert!(!mixes.body.contains("Recent Sessions"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mix_candidate_save_is_separate_and_mix_plays_are_session_scoped() {
    let fixture = TestFixture::new();
    write_tagged_flac_with_genres(
        &fixture.music_dir.join("alpha.flac"),
        "Alpha Song",
        "Alpha Artist",
        "Alpha Album",
        &["Rock"],
    );
    write_tagged_flac_with_genres(
        &fixture.music_dir.join("beta.flac"),
        "Beta Song",
        "Beta Artist",
        "Beta Album",
        &["Jazz"],
    );

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_mixes_ready();
    let page = app.get("/mixes?candidate=discovery");
    assert_eq!(page.status, 200);
    let generation_key = mix_generation_key(&page.body, "discovery");
    let discovery_ids = mix_track_ids(&page.body, "discovery");
    assert_eq!(discovery_ids.len(), 2);
    let alpha_id = discovery_ids[0];
    let beta_id = discovery_ids[1];
    let pool = app_database(&fixture.data_dir).await;

    let save_body = serde_json::json!({
        "generation_key": generation_key,
        "track_id": alpha_id,
    })
    .to_string();
    let first_save = http_post_json(app.port, "/api/mix-candidates/save", &save_body).unwrap();
    assert_eq!(first_save.status, 201, "{}", first_save.body);
    let first_save_json: serde_json::Value = serde_json::from_str(&first_save.body).unwrap();
    let mix_id = first_save_json["mix_id"].as_i64().unwrap();
    assert_eq!(first_save_json["created"], true);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mixes")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mix_tracks WHERE mix_id = ?")
            .bind(mix_id)
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
    for table in ["playback_sessions", "track_full_listens"] {
        assert_eq!(
            sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM {table}"))
                .fetch_one(&pool)
                .await
                .unwrap(),
            0,
            "saving a Candidate must not create an empty Session or Full Listen"
        );
    }

    let retry_save = http_post_json(app.port, "/api/mix-candidates/save", &save_body).unwrap();
    assert_eq!(retry_save.status, 200, "{}", retry_save.body);
    let retry_save_json: serde_json::Value = serde_json::from_str(&retry_save.body).unwrap();
    assert_eq!(retry_save_json["mix_id"].as_i64(), Some(mix_id));
    assert_eq!(retry_save_json["created"], false);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mixes")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1,
        "Candidate save retries must reuse the immutable Mix"
    );
    let bad_save = http_post_json(
        app.port,
        "/api/mix-candidates/save",
        &serde_json::json!({"generation_key": "missing", "track_id": alpha_id}).to_string(),
    )
    .unwrap();
    assert_eq!(bad_save.status, 400);

    let alpha_body = full_listen_body(
        alpha_id,
        "mix",
        mix_id,
        alpha_id,
        "mix-start",
        "2026-12-25T10:00:00Z",
        "2026-12-25T10:01:00Z",
        250,
        500,
    );
    let alpha = put_full_listen(app.port, "mix-session", "mix-start", &alpha_body).unwrap();
    assert_eq!(alpha.status, 201, "{}", alpha.body);
    let alpha_json: serde_json::Value = serde_json::from_str(&alpha.body).unwrap();
    assert_eq!(alpha_json["mix_id"].as_i64(), Some(mix_id));
    assert_eq!(alpha_json["counts_toward_mix"], true);
    assert_eq!(alpha_json["is_autoplay"], false);

    let beta_body = full_listen_body(
        beta_id,
        "mix",
        mix_id,
        alpha_id,
        "mix-start",
        "2026-12-25T10:00:00Z",
        "2026-12-25T10:02:00Z",
        300,
        500,
    );
    let beta = put_full_listen(app.port, "mix-session", "mix-beta", &beta_body).unwrap();
    assert_eq!(beta.status, 201, "{}", beta.body);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&beta.body).unwrap()["counts_toward_mix"],
        true
    );
    let alpha_retry = put_full_listen(app.port, "mix-session", "mix-start", &alpha_body).unwrap();
    assert_eq!(alpha_retry.status, 200);

    let stats: serde_json::Value =
        serde_json::from_str(&app.get(&format!("/api/mixes/{mix_id}/play-stats")).body).unwrap();
    assert_eq!(
        stats["mix_play_count"], 2,
        "two member Tracks produce Mix +2"
    );
    assert_eq!(stats["listened_ms"], 550);
    assert_eq!(stats["first_mix_play_at"], "2026-12-25T10:01:00.000Z");
    assert_eq!(stats["last_mix_play_at"], "2026-12-25T10:02:00.000Z");

    // Add a Track after the snapshot. It can be an unrelated post-Mix
    // recommendation in the same Session, but it is not a member and earns no
    // Mix Play. The saved snapshot itself remains unchanged.
    write_tagged_flac_with_genres(
        &fixture.music_dir.join("gamma.flac"),
        "Gamma Song",
        "Gamma Artist",
        "Gamma Album",
        &["Electronic"],
    );
    let rescan = http_request(app.port, "POST", "/rescan", &[], None).unwrap();
    assert_eq!(rescan.status, 303);
    app.wait_until_mixes_ready();
    let gamma_id = track_id_by_title(&pool, "Gamma Song").await;
    let outside_member_save = http_post_json(
        app.port,
        "/api/mix-candidates/save",
        &serde_json::json!({"generation_key": generation_key, "track_id": gamma_id}).to_string(),
    )
    .unwrap();
    assert_eq!(outside_member_save.status, 400);

    let gamma_body = full_listen_body(
        gamma_id,
        "mix",
        mix_id,
        alpha_id,
        "mix-start",
        "2026-12-25T10:00:00Z",
        "2026-12-25T10:03:00Z",
        400,
        500,
    );
    let gamma = put_full_listen(app.port, "mix-session", "mix-gamma", &gamma_body).unwrap();
    assert_eq!(gamma.status, 201, "{}", gamma.body);
    let gamma_json: serde_json::Value = serde_json::from_str(&gamma.body).unwrap();
    assert_eq!(gamma_json["counts_toward_mix"], false);
    assert_eq!(gamma_json["is_autoplay"], true);

    // The same member Track in a manual-Track Session is an outside listen and
    // must not inflate the saved Mix either.
    let outside_body = manual_track_full_listen_body(
        alpha_id,
        "outside-playback",
        "2026-12-25T10:04:00Z",
        500,
        500,
    );
    let outside = put_full_listen(
        app.port,
        "outside-session",
        "outside-playback",
        &outside_body,
    )
    .unwrap();
    assert_eq!(outside.status, 201, "{}", outside.body);
    let outside_json: serde_json::Value = serde_json::from_str(&outside.body).unwrap();
    assert!(outside_json["mix_id"].is_null());
    assert_eq!(outside_json["counts_toward_mix"], false);

    let empty_body = full_listen_body(
        alpha_id,
        "mix",
        mix_id,
        alpha_id,
        "empty-mix-start",
        "2026-12-25T10:05:00Z",
        "2026-12-25T10:05:00Z",
        100,
        500,
    );
    assert_eq!(
        put_full_listen(
            app.port,
            "empty-mix-session",
            "empty-mix-start",
            &empty_body
        )
        .unwrap()
        .status,
        422
    );

    let stats: serde_json::Value =
        serde_json::from_str(&app.get(&format!("/api/mixes/{mix_id}/play-stats")).body).unwrap();
    assert_eq!(
        stats["mix_play_count"], 2,
        "outside listens, unrelated recommendations, and retries add no Mix Plays"
    );
    assert_eq!(stats["listened_ms"], 550);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM playback_sessions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2,
        "the rejected nonqualifying Mix Session must not be stored"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM track_full_listens")
            .fetch_one(&pool)
            .await
            .unwrap(),
        4
    );

    let session_page: serde_json::Value =
        serde_json::from_str(&app.get("/api/playback-sessions").body).unwrap();
    let sessions = session_page["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0]["id"], "outside-session");
    assert_eq!(sessions[1]["id"], "mix-session");
    let mix_session = &sessions[1];
    assert_eq!(mix_session["selection"]["kind"], "mix");
    assert_eq!(mix_session["selection"]["id"].as_i64(), Some(mix_id));
    assert_eq!(mix_session["starting_track"]["id"].as_i64(), Some(alpha_id));
    assert_eq!(mix_session["full_listen_count"], 3);
    assert_eq!(mix_session["autoplay_full_listen_count"], 2);
    let ordered = mix_session["full_listens"].as_array().unwrap();
    assert_eq!(ordered.len(), 3);
    assert_eq!(ordered[0]["track"]["id"].as_i64(), Some(alpha_id));
    assert_eq!(ordered[1]["track"]["id"].as_i64(), Some(beta_id));
    assert_eq!(ordered[2]["track"]["id"].as_i64(), Some(gamma_id));
    assert_eq!(ordered[0]["counts_toward_mix"], true);
    assert_eq!(ordered[1]["counts_toward_mix"], true);
    assert_eq!(ordered[2]["counts_toward_mix"], false);

    let detail = app.get(&format!("/mixes/{mix_id}"));
    assert_eq!(detail.status, 200);
    assert!(detail.body.contains(&format!("Saved Mix #{mix_id}")));
    assert!(detail.body.contains("immutable snapshot"));
    assert!(detail.body.contains("<details class=\"track-details\">"));
    assert!(detail.body.contains("<details class=\"mix-inputs\">"));
    assert!(!detail.body.contains("<details class=\"mix-inputs\" open>"));
    assert!(detail.body.contains("generation_key"));
    assert!(detail.body.contains("Saved flow score"));
    assert!(detail.body.contains("data-mix-play-count=\"2\""));
    assert!(
        detail
            .body
            .contains(&format!("data-play-mix data-mix-id=\"{mix_id}\""))
    );
    assert_play_triggers_expose_identity(&detail.body);
    assert!(detail.body.contains("Alpha Song"));
    assert!(detail.body.contains("Beta Song"));
    assert!(!detail.body.contains("Gamma Song"));
    let recent = app.get("/recent?view=sessions");
    assert_eq!(
        recent_session_ids(&recent.body),
        vec!["outside-session", "mix-session"],
        "Sessions are ordered by their latest Full Listen"
    );
    assert!(!recent.body.contains("empty-mix-session"));
    let outside_section = recent_session_section(&recent.body, "outside-session");
    assert!(outside_section.contains(">Alpha Song</a>"));
    assert!(!outside_section.contains("+0"));
    assert!(outside_section.contains("Alpha Artist"));
    assert!(outside_section.contains("Manual start"));
    assert_eq!(
        recent_full_listen_titles(outside_section),
        vec!["Alpha Song"]
    );

    let mix_section = recent_session_section(&recent.body, "mix-session");
    let mix_title = mix_session["selection"]["title"].as_str().unwrap();
    assert!(mix_section.contains(mix_title), "{mix_section}");
    assert!(mix_section.contains(&format!("/mixes/{mix_id}")));
    assert!(mix_section.contains("Mix"));
    assert!(mix_section.contains("Starting Track"));
    assert!(mix_section.contains(">Alpha Song</a>"));
    assert!(mix_section.contains("2 autoplay Full Listens"));
    assert!(mix_section.contains("Session &amp; Full Listen details (3)"));
    assert_eq!(
        recent_full_listen_titles(mix_section),
        vec!["Alpha Song", "Beta Song", "Gamma Song"],
        "post-Mix recommendations stay ordered under the original manual Mix"
    );
    for raw in [
        "data-play-id=",
        "recent-event",
        ">full_listen<",
        ">progress<",
        ">started<",
        ">completed<",
        ">skipped<",
    ] {
        assert!(!recent.body.contains(raw), "raw Recent markup: {raw}");
    }

    let page_after = app.get("/mixes");
    assert!(page_after.body.contains(&format!("Saved Mix #{mix_id}")));
    assert!(recent_session_ids(&page_after.body).is_empty());
    assert!(!page_after.body.contains("Recent Sessions"));
    assert!(!page_after.body.contains("class=\"recent-track\""));
    assert_eq!(app.get("/mixes/999999").status, 404);
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mix_eligibility_windows_respect_full_listen_timestamps() {
    let fixture = TestFixture::new();
    for (file, title, artist, album, genres) in [
        (
            "recent.flac",
            "Recent Hit",
            "Artist A",
            "Album A",
            &["Rock"][..],
        ),
        ("mid.flac", "Mid Hit", "Artist B", "Album B", &["Jazz"][..]),
        (
            "old.flac",
            "Old Favorite",
            "Artist C",
            "Album C",
            &["Classical"][..],
        ),
        (
            "fresh.flac",
            "Fresh Track",
            "Artist D",
            "Album D",
            &["Electronic"][..],
        ),
    ] {
        write_tagged_flac_with_genres(&fixture.music_dir.join(file), title, artist, album, genres);
    }

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_mixes_ready();

    let pool = app_database(&fixture.data_dir).await;
    let user_id = host_user_id(&pool).await;

    let recent_id = track_id_by_title(&pool, "Recent Hit").await;
    let mid_id = track_id_by_title(&pool, "Mid Hit").await;
    let old_id = track_id_by_title(&pool, "Old Favorite").await;
    let fresh_id = track_id_by_title(&pool, "Fresh Track").await;

    // Full Listen 10 days ago: inside both the 30-day and 90-day windows.
    insert_full_listen_at(&pool, user_id, recent_id, &rfc3339_days_ago(10), 600, 1000).await;
    // Full Listen 60 days ago: inside 90 days but outside 30 days.
    insert_full_listen_at(&pool, user_id, mid_id, &rfc3339_days_ago(60), 600, 1000).await;
    // Full Listen 120 days ago: outside 90 days, so Deep Cuts only.
    insert_full_listen_at(&pool, user_id, old_id, &rfc3339_days_ago(120), 600, 1000).await;
    // Fresh Track has only a nonqualifying play. No raw callback or empty
    // Session is stored, so it remains Discovery-eligible.
    pool.close().await;

    // The first candidate call after fixture setup fills the shared cache.
    // Each following request renders only its selected candidate's Tracks.
    let popular_30_page = app.get("/mixes?candidate=popular_30");
    assert_eq!(popular_30_page.status, 200);

    // With fill behaviour, every mix contains all 4 library tracks:
    // eligible tracks ranked first, then fill tracks appended.
    // Verify eligible tracks appear in the correct leading positions.
    let popular_30 = mix_track_ids(&popular_30_page.body, "popular_30");
    assert_eq!(popular_30.len(), 4, "filled to all available tracks");
    assert_eq!(
        popular_30[0], recent_id,
        "10-day-old Full Listen ranks first in Popular 30"
    );

    let popular_90_page = app.get("/mixes?candidate=popular_90");
    let popular_90 = mix_track_ids(&popular_90_page.body, "popular_90");
    assert_eq!(popular_90.len(), 4, "filled to all available tracks");
    assert!(
        popular_90[..2].contains(&recent_id) && popular_90[..2].contains(&mid_id),
        "both 10-day and 60-day Full Listens rank in the top 2 for Popular 90"
    );

    let deep_cuts_page = app.get("/mixes?candidate=deep_cuts");
    let deep_cuts = mix_track_ids(&deep_cuts_page.body, "deep_cuts");
    assert_eq!(deep_cuts.len(), 4, "filled to all available tracks");
    assert_eq!(
        deep_cuts[0], old_id,
        "120-day-old Full Listen ranks first in Deep Cuts"
    );

    let discovery_page = app.get("/mixes?candidate=discovery");
    let discovery = mix_track_ids(&discovery_page.body, "discovery");
    assert_eq!(discovery.len(), 4, "filled to all available tracks");
    assert_eq!(
        discovery[0], fresh_id,
        "short start below 50% keeps the Track Discovery-eligible and ranked first"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mix_fill_behavior_pads_short_eligible_pools_with_available_tracks() {
    let fixture = TestFixture::new();
    // Create 5 tracks but only give 1 of them a Full Listen.
    for i in 0..5 {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(format!("track{}.flac", i)),
            &format!("Track {}", i),
            &format!("Artist {}", i),
            &format!("Album {}", i),
            &["Rock"],
        );
    }

    let app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &[("MIX_SIZE", "4")]);
    app.wait_until_mixes_ready();

    let pool = app_database(&fixture.data_dir).await;
    let user_id = host_user_id(&pool).await;
    let heard_id = track_id_by_title(&pool, "Track 0").await;

    // Only Track 0 gets a Full Listen (10 days ago).
    insert_full_listen_at(&pool, user_id, heard_id, &rfc3339_days_ago(10), 600, 1000).await;
    pool.close().await;

    let popular_30_page = app.get("/mixes?candidate=popular_30");
    assert_eq!(popular_30_page.status, 200);

    // Popular 30 has only 1 eligible track but MIX_SIZE=4, so it fills
    // with 3 more available tracks.
    let popular_30 = mix_track_ids(&popular_30_page.body, "popular_30");
    assert_eq!(
        popular_30.len(),
        4,
        "Popular 30 should fill to MIX_SIZE=4 with 1 eligible + 3 fill"
    );
    assert_eq!(
        popular_30[0], heard_id,
        "the eligible track should rank first"
    );

    // Discovery has 4 eligible tracks (all except Track 0), which already
    // meets MIX_SIZE=4, so no fill is needed.
    let discovery_page = app.get("/mixes?candidate=discovery");
    let discovery = mix_track_ids(&discovery_page.body, "discovery");
    assert_eq!(
        discovery.len(),
        4,
        "Discovery should have 4 eligible tracks (no fill needed)"
    );
    assert!(
        !discovery.contains(&heard_id),
        "the heard track should not be Discovery-eligible"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mixes_genre_off_comparison_still_renders_all_four_candidates() {
    let fixture = TestFixture::new();
    write_tagged_flac_with_genres(
        &fixture.music_dir.join("alpha.flac"),
        "Alpha Song",
        "Alpha Artist",
        "Alpha Album",
        &["Rock"],
    );

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_mixes_ready();

    let with_genre = app.get("/mixes?candidate=discovery");
    assert_eq!(with_genre.status, 200);
    assert!(with_genre.body.contains("Compare without genre"));
    assert!(!mix_track_ids(&with_genre.body, "discovery").is_empty());

    let without_genre = app.get("/mixes?candidate=discovery&genre=off");
    assert_eq!(without_genre.status, 200);
    assert!(without_genre.body.contains("Include genre"));
    for kind in ["popular_30", "popular_90", "deep_cuts", "discovery"] {
        assert!(
            without_genre
                .body
                .contains(&format!("data-mix-kind=\"{kind}\"")),
            "genre-off page should still render {kind}"
        );
    }
    assert!(
        !mix_track_ids(&without_genre.body, "discovery").is_empty(),
        "disabling genre must not exclude Tracks"
    );

    // Refresh redirects back to the correct genre mode.
    let refresh = http_request(app.port, "POST", "/mixes/refresh?genre=off", &[], None).unwrap();
    assert_eq!(refresh.status, 303);
    assert_eq!(refresh.header("location"), Some("/mixes?genre=off"));
    let refresh_default = http_request(app.port, "POST", "/mixes/refresh", &[], None).unwrap();
    assert_eq!(refresh_default.status, 303);
    assert_eq!(refresh_default.header("location"), Some("/mixes"));
    let refresh_selected = http_request(
        app.port,
        "POST",
        "/mixes/refresh?candidate=discovery&genre=off",
        &[],
        None,
    )
    .unwrap();
    assert_eq!(refresh_selected.status, 303);
    assert_eq!(
        refresh_selected.header("location"),
        Some("/mixes?candidate=discovery&genre=off#mix-candidate-discovery")
    );

    let htmx_refresh = http_request(
        app.port,
        "POST",
        "/mixes/refresh?candidate=discovery&genre=off",
        &[("HX-Request", "true")],
        None,
    )
    .unwrap();
    assert_eq!(htmx_refresh.status, 200, "{}", htmx_refresh.body);
    assert_eq!(htmx_refresh.header("location"), None);
    assert!(
        htmx_refresh
            .body
            .contains("<main id=\"content\" hx-history-elt>")
    );
    assert!(htmx_refresh.body.contains("Include genre"));
    assert!(
        htmx_refresh
            .body
            .contains("data-selected-mix-kind=\"discovery\"")
    );
    assert_eq!(
        count_occurrences(&htmx_refresh.body, "data-selected-mix-kind="),
        1
    );
    assert!(!htmx_refresh.body.contains("<!doctype html>"));
    assert!(!htmx_refresh.body.contains("<footer id=\"player\""));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enrichment_import_persists_valid_sidecar_and_rejects_invalid_sources() {
    let fixture = TestFixture::new();
    // Two encodings of the same logical Track so we can exercise the
    // preferred-Media-File rule.
    write_tagged_flac_with_genres(
        &fixture.music_dir.join("a.flac"),
        "Same Song",
        "Same Artist",
        "Same Album",
        &["Rock"],
    );
    write_tagged_flac_with_genres(
        &fixture.music_dir.join("b.flac"),
        "Same Song",
        "Same Artist",
        "Same Album",
        &["Rock"],
    );

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();
    app.wait_until_up_next_completed();

    let pool = app_database(&fixture.data_dir).await;
    let track_id = track_id_for(&app, "Same Artist", "Same Album", "Same Song");
    let prepared_before: serde_json::Value =
        serde_json::from_str(&app.get(&format!("/api/tracks/{track_id}/up-next")).body).unwrap();
    assert_eq!(prepared_before["status"], "ready");
    let preferred_id =
        sqlx::query_scalar::<_, i64>("SELECT preferred_media_file_id FROM tracks WHERE id = ?")
            .bind(track_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let other_id =
        sqlx::query_scalar::<_, i64>("SELECT id FROM media_files WHERE track_id = ? AND id != ?")
            .bind(track_id)
            .bind(preferred_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let preferred_path =
        sqlx::query_scalar::<_, String>("SELECT path FROM media_files WHERE id = ?")
            .bind(preferred_id)
            .fetch_one(&pool)
            .await
            .unwrap();

    let actual_sha = sha256_hex(&fixture.music_dir.join(&preferred_path));
    let mut sidecar = build_valid_sidecar(&actual_sha);
    sidecar["mean_embedding"] =
        serde_json::json!((0..1280).map(|index| index as f64).collect::<Vec<_>>());
    sidecar["music_extractor_summary"] = build_music_extractor_summary();

    // A conditional automatic import succeeds while the Track is unscanned.
    let import_body = serde_json::json!({
        "media_file_id": preferred_id,
        "sidecar": sidecar,
        "require_absent": true,
    });
    let ok = http_post_json(app.port, "/api/enrichment/import", &import_body.to_string()).unwrap();
    assert_eq!(ok.status, 201, "valid import should succeed: {}", ok.body);
    let prepared_after: serde_json::Value =
        serde_json::from_str(&app.get(&format!("/api/tracks/{track_id}/up-next")).body).unwrap();
    assert_eq!(
        prepared_after["status"], "stale",
        "Enrichment commits invalidate prepared ranking inputs atomically"
    );
    assert!(
        prepared_after["current_provenance"]["input_revision"]
            .as_i64()
            .unwrap()
            > prepared_before["provenance"]["input_revision"]
                .as_i64()
                .unwrap()
    );
    let summary: serde_json::Value = serde_json::from_str(&ok.body).unwrap();
    assert_eq!(summary["track_id"].as_i64(), Some(track_id));
    assert_eq!(summary["genre_count"].as_i64(), Some(87));
    assert_eq!(summary["source_sha256"].as_str(), Some(actual_sha.as_str()));
    assert_eq!(summary["analyzer_version"].as_str(), Some("2.1-beta6-test"));

    // A competing automatic import cannot overwrite the row committed above.
    let conflict =
        http_post_json(app.port, "/api/enrichment/import", &import_body.to_string()).unwrap();
    assert_eq!(conflict.status, 409, "{}", conflict.body);
    assert!(conflict.body.contains("already has Enrichment"));
    let enrichment_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM track_enrichment WHERE track_id = ?")
            .bind(track_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(enrichment_rows, 1);

    // The row is readable back with sonic descriptors, embedding, summary, and provenance.
    let stored = sqlx::query_as::<
        _,
        (
            String,
            String,
            Option<f64>,
            Option<String>,
            String,
            Option<Vec<u8>>,
            Option<String>,
            String,
        ),
    >(
        "SELECT analyzer_name, analyzer_version, bpm, musical_key, source_sha256, mean_embedding, \
         music_extractor_summary_json, provenance_json \
         FROM track_enrichment WHERE track_id = ?",
    )
    .bind(track_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored.0, "essentia");
    assert_eq!(stored.1, "2.1-beta6-test");
    assert_eq!(stored.2, Some(120.0));
    assert_eq!(stored.3.as_deref(), Some("C major"));
    assert_eq!(stored.4, actual_sha);
    let mean_embedding = stored
        .5
        .expect("fresh analysis persists its mean embedding");
    assert_eq!(mean_embedding.len(), 1280 * std::mem::size_of::<f32>());
    for (index, chunk) in mean_embedding.chunks(4).enumerate() {
        assert_eq!(
            f32::from_le_bytes(chunk.try_into().expect("four-byte float")),
            index as f32
        );
    }
    let summary_json = stored
        .6
        .expect("fresh Enrichment persists its MusicExtractor summary");
    assert!(summary_json.len() <= 200 * 1024);
    let stored_summary: serde_json::Value = serde_json::from_str(&summary_json).unwrap();
    assert_json_values_close(
        &stored_summary,
        &build_music_extractor_summary(),
        "music_extractor_summary",
    );
    let provenance: serde_json::Value = serde_json::from_str(&stored.7).unwrap();
    assert!(provenance.get("mean_embedding").is_none());
    assert_eq!(
        provenance["mean_embedding_provenance"]["bytes"],
        serde_json::json!(mean_embedding.len())
    );
    assert_eq!(
        provenance["mean_embedding_provenance"]["sha256"]
            .as_str()
            .map(str::len),
        Some(64)
    );
    assert!(provenance.get("music_extractor_summary").is_none());
    assert_eq!(
        provenance["music_extractor_summary_provenance"]["bytes"],
        serde_json::json!(summary_json.len())
    );
    assert_eq!(
        provenance["music_extractor_summary_provenance"]["sha256"]
            .as_str()
            .map(str::len),
        Some(64)
    );

    // Wrong SHA-256 is rejected.
    let wrong_sha_sidecar = build_valid_sidecar(&"0".repeat(64));
    let wrong_sha_body = serde_json::json!({
        "media_file_id": preferred_id,
        "sidecar": wrong_sha_sidecar,
    });
    let wrong_sha = http_post_json(
        app.port,
        "/api/enrichment/import",
        &wrong_sha_body.to_string(),
    )
    .unwrap();
    assert_eq!(wrong_sha.status, 400);
    assert!(wrong_sha.body.contains("SHA256 mismatch") || wrong_sha.body.contains("sha256"));

    // Non-preferred Media File is rejected.
    let other_path = sqlx::query_scalar::<_, String>("SELECT path FROM media_files WHERE id = ?")
        .bind(other_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let other_sha = sha256_hex(&fixture.music_dir.join(&other_path));
    let non_preferred_body = serde_json::json!({
        "media_file_id": other_id,
        "sidecar": build_valid_sidecar(&other_sha),
    });
    let non_preferred = http_post_json(
        app.port,
        "/api/enrichment/import",
        &non_preferred_body.to_string(),
    )
    .unwrap();
    assert_eq!(non_preferred.status, 400);
    assert!(non_preferred.body.contains("preferred"));

    // Malformed genre payload (wrong count) is rejected.
    let mut malformed = build_valid_sidecar(&actual_sha);
    malformed["genres"]["scores"] = serde_json::json!([
        {"index": 0, "label": "only_one", "score": 0.5}
    ]);
    let malformed_body = serde_json::json!({
        "media_file_id": preferred_id,
        "sidecar": malformed,
    });
    let bad = http_post_json(
        app.port,
        "/api/enrichment/import",
        &malformed_body.to_string(),
    )
    .unwrap();
    assert_eq!(bad.status, 400);
    assert!(bad.body.contains("87"));

    // A present summary must contain the required aggregate descriptor paths.
    let mut malformed_summary = build_valid_sidecar(&actual_sha);
    malformed_summary["music_extractor_summary"] = serde_json::json!({
        "lowlevel": { "mfcc": {} }
    });
    let malformed_summary_body = serde_json::json!({
        "media_file_id": preferred_id,
        "sidecar": malformed_summary,
    });
    let bad_summary = http_post_json(
        app.port,
        "/api/enrichment/import",
        &malformed_summary_body.to_string(),
    )
    .unwrap();
    assert_eq!(bad_summary.status, 400);
    assert!(bad_summary.body.contains("lowlevel.mfcc.mean"));

    // Unknown Media File ID is rejected.
    let missing_body = serde_json::json!({
        "media_file_id": 999999,
        "sidecar": build_valid_sidecar(&actual_sha),
    });
    let missing = http_post_json(
        app.port,
        "/api/enrichment/import",
        &missing_body.to_string(),
    )
    .unwrap();
    assert_eq!(missing.status, 400);

    // Non-allowlisted model hash is rejected (pinning enforcement).
    let mut unpinned = build_valid_sidecar(&actual_sha);
    unpinned["models"]["classifier"]["sha256"] = serde_json::json!("f".repeat(64));
    let unpinned_body = serde_json::json!({
        "media_file_id": preferred_id,
        "sidecar": unpinned,
    });
    let unpinned_response = http_post_json(
        app.port,
        "/api/enrichment/import",
        &unpinned_body.to_string(),
    )
    .unwrap();
    assert_eq!(unpinned_response.status, 400);
    assert!(
        unpinned_response
            .body
            .contains("does not match the pinned classifier model hash"),
        "unpinned model hash should be rejected: {}",
        unpinned_response.body
    );

    // A legacy sidecar without the optional field remains valid and stores NULL.
    let legacy_body = serde_json::json!({
        "media_file_id": preferred_id,
        "sidecar": build_valid_sidecar(&actual_sha),
    });
    let legacy =
        http_post_json(app.port, "/api/enrichment/import", &legacy_body.to_string()).unwrap();
    assert_eq!(legacy.status, 201, "{}", legacy.body);
    let legacy_optional = sqlx::query_as::<_, (Option<Vec<u8>>, Option<String>)>(
        "SELECT mean_embedding, music_extractor_summary_json \
         FROM track_enrichment WHERE track_id = ?",
    )
    .bind(track_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(legacy_optional.0.is_none());
    assert!(legacy_optional.1.is_none());

    // Failed imports and the legacy replacement did not create additional rows.
    let enrichment_count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM track_enrichment")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(enrichment_count, 1, "only the valid import should persist");
    pool.close().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn enrichment_import_rejects_source_resolving_outside_music_folder() {
    use std::os::unix::fs::symlink;

    let fixture = TestFixture::new();
    write_tagged_flac_with_genres(
        &fixture.music_dir.join("song.flac"),
        "Boundary Song",
        "Boundary Artist",
        "Boundary Album",
        &["Rock"],
    );

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();

    let pool = app_database(&fixture.data_dir).await;
    let track_id = track_id_by_title(&pool, "Boundary Song").await;
    let media_file_id =
        sqlx::query_scalar::<_, i64>("SELECT preferred_media_file_id FROM tracks WHERE id = ?")
            .bind(track_id)
            .fetch_one(&pool)
            .await
            .unwrap();

    // Replace the in-library file with a symlink pointing outside the Music folder.
    let outside = fixture._temp.path().join("outside.flac");
    fs::copy(fixture_path("track.flac"), &outside).unwrap();
    fs::remove_file(fixture.music_dir.join("song.flac")).unwrap();
    symlink(&outside, fixture.music_dir.join("song.flac")).unwrap();

    let outside_sha = sha256_hex(&outside);
    let body = serde_json::json!({
        "media_file_id": media_file_id,
        "sidecar": build_valid_sidecar(&outside_sha),
    });
    let response = http_post_json(app.port, "/api/enrichment/import", &body.to_string()).unwrap();
    assert_eq!(
        response.status, 400,
        "a source resolving outside the Music folder must be rejected: {}",
        response.body
    );

    let count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM track_enrichment")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mix_selector_ignores_enrichment_from_non_preferred_source() {
    let fixture = TestFixture::new();
    // Two encodings of the same logical Track.
    write_tagged_flac_with_genres(
        &fixture.music_dir.join("a.flac"),
        "Sonic Song",
        "Sonic Artist",
        "Sonic Album",
        &["Rock"],
    );
    write_tagged_flac_with_genres(
        &fixture.music_dir.join("b.flac"),
        "Sonic Song",
        "Sonic Artist",
        "Sonic Album",
        &["Rock"],
    );

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_mixes_ready();

    let pool = app_database(&fixture.data_dir).await;
    let track_id = track_id_by_title(&pool, "Sonic Song").await;
    let preferred_id =
        sqlx::query_scalar::<_, i64>("SELECT preferred_media_file_id FROM tracks WHERE id = ?")
            .bind(track_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let other_id =
        sqlx::query_scalar::<_, i64>("SELECT id FROM media_files WHERE track_id = ? AND id != ?")
            .bind(track_id)
            .bind(preferred_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let preferred_path =
        sqlx::query_scalar::<_, String>("SELECT path FROM media_files WHERE id = ?")
            .bind(preferred_id)
            .fetch_one(&pool)
            .await
            .unwrap();

    // Import enrichment sourced from the current preferred Media File.
    let actual_sha = sha256_hex(&fixture.music_dir.join(&preferred_path));
    let import_body = serde_json::json!({
        "media_file_id": preferred_id,
        "sidecar": build_valid_sidecar(&actual_sha),
    });
    let ok = http_post_json(app.port, "/api/enrichment/import", &import_body.to_string()).unwrap();
    assert_eq!(ok.status, 201);

    // The selected Mix candidate shows sonic descriptors inside Track Details.
    let page = app.get("/mixes?candidate=discovery");
    assert_eq!(page.status, 200);
    let discovery_section = mix_detail_section(&page.body, "discovery");
    assert!(
        discovery_section.contains("120.0 BPM"),
        "candidate should show enriched BPM when source matches preferred"
    );

    // Switch the preferred Media File to the other encoding.
    // The enrichment row still references the old source.
    sqlx::query("UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?")
        .bind(other_id)
        .bind(track_id)
        .execute(&pool)
        .await
        .unwrap();

    // Refresh candidates so the cache regenerates with the new preferred source.
    let refresh = http_request(app.port, "POST", "/mixes/refresh", &[], None).unwrap();
    assert_eq!(refresh.status, 303);

    // The Mix candidate must NOT show sonic descriptors from the stale source.
    let page_after = app.get("/mixes?candidate=discovery");
    assert_eq!(page_after.status, 200);
    let discovery_after = mix_detail_section(&page_after.body, "discovery");
    assert!(
        !discovery_after.contains("120.0 BPM"),
        "candidate must not show enrichment from a non-preferred source"
    );
    assert!(
        discovery_after.contains("<dt>BPM</dt><dd>Unknown</dd>"),
        "sonic descriptors should be neutral (Unknown) when source is stale"
    );

    // The enrichment row is retained for provenance (not deleted).
    let enrichment_count =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM track_enrichment WHERE track_id = ?")
            .bind(track_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        enrichment_count, 1,
        "stale enrichment is retained for provenance, just not selected"
    );
    pool.close().await;
}

#[test]
fn dashboard_and_navigation_routes_render_discovery_shell() {
    let fixture = TestFixture::new();
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();

    let dashboard = app.get("/");
    assert_eq!(dashboard.status, 200);
    for expected in [
        "class=\"dashboard\"",
        "action=\"/search\"",
        "id=\"library-search\"",
        "name=\"q\"",
        "Search Artists, Albums, and Tracks",
        "data-search-form",
        "data-search-status",
        "data-search-error",
        "Continue listening",
        "Daily Mixes",
        "Play something",
        "id=\"sidebar\"",
        "id=\"nav-toggle\"",
        "href=\"/library\"",
        "href=\"/search\"",
        "href=\"/artists\"",
        "href=\"/albums\"",
        "href=\"/host-tools\"",
        "id=\"player-thumbnail\"",
    ] {
        assert!(
            dashboard.body.contains(expected),
            "dashboard should contain {expected:?}"
        );
    }
    assert!(!dashboard.body.contains("class=\"host-user\""));
    assert_eq!(
        count_occurrences(&dashboard.body, "class=\"mix-preview-card\""),
        4,
        "dashboard should preview all four Mix kinds"
    );
    for kind in ["popular_30", "popular_90", "deep_cuts", "discovery"] {
        assert!(
            dashboard
                .body
                .contains(&format!("data-mix-kind=\"{kind}\""))
        );
        assert!(dashboard.body.contains(&format!(
            "href=\"/mixes?candidate={kind}#mix-candidate-{kind}\""
        )));
        assert!(dashboard.body.contains(&format!(
            "hx-get=\"/mixes?candidate={kind}#mix-candidate-{kind}\""
        )));
    }
    let mixes_position = dashboard.body.find("dashboard-mixes").unwrap();
    let recent_position = dashboard.body.find("dashboard-recent").unwrap();
    let search_position = dashboard.body.find("dashboard-search").unwrap();
    assert!(mixes_position < recent_position && recent_position < search_position);
    assert!(!dashboard.body.contains("Your Library is empty"));
    assert!(dashboard.body.contains("No Full Listens yet."));
    assert!(!dashboard.body.contains("dashboard-discovery"));
    assert!(!dashboard.body.contains("Random Artists"));
    assert_eq!(
        count_occurrences(&dashboard.body, "class=\"artist-card\""),
        0
    );
    assert_eq!(
        count_occurrences(&dashboard.body, "class=\"artist-chip\""),
        0
    );

    for path in [
        "/",
        "/search",
        "/artists",
        "/albums",
        "/host-tools",
        "/credits",
        "/metadata",
    ] {
        let fragment = http_get_hx(app.port, path).unwrap();
        assert_eq!(fragment.status, 200, "HTMX route {path}");
        assert!(
            fragment
                .body
                .contains("<main id=\"content\" hx-history-elt>")
        );
        assert!(!fragment.body.contains("<!doctype html>"));
        assert!(!fragment.body.contains("id=\"sidebar\""));
        assert!(!fragment.body.contains("id=\"player\""));
    }

    let library = app.get("/library");
    assert_eq!(library.status, 200);
    assert!(library.body.contains("Your Library is empty"));
    assert_eq!(app.get("/artists").status, 200);
    assert_eq!(app.get("/albums").status, 200);
}

#[test]
fn home_search_returns_matching_artists_albums_and_tracks() {
    let fixture = TestFixture::new();
    for (index, (title, artist, album)) in [
        ("First Track", "Needle Artist", "First Album"),
        ("Second Track", "Other Artist", "Needle Album"),
        ("Needle Track", "Third Artist", "Third Album"),
        ("Unrelated Track", "Unrelated Artist", "Unrelated Album"),
    ]
    .into_iter()
    .enumerate()
    {
        write_tagged_flac(
            &fixture.music_dir.join(format!("search-{index}.flac")),
            title,
            &[artist],
            Some(album),
            None,
            Some(1),
            Some(1),
            Some(2024),
            Some("Test"),
        );
    }

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();

    let response = app.get("/search?q=needle");
    assert_eq!(response.status, 200, "{}", response.body);
    for expected in [
        "id=\"search-best-title\"",
        "id=\"search-artists-title\"",
        "id=\"search-albums-title\"",
        "id=\"search-tracks-title\"",
        "id=\"search-status\"",
        "5 results for",
        ">Needle Artist</a>",
        ">Needle Album</a>",
        ">Needle Track</a>",
        ">First Album</a>",
        ">First Track</a>",
    ] {
        assert!(
            response.body.contains(expected),
            "search results should contain {expected:?}:\n{}",
            response.body
        );
    }
    assert_eq!(
        count_occurrences(&response.body, "class=\"search-result\""),
        5,
        "the Artist match should also reach that Artist's available Album and Track:\n{}",
        response.body
    );
    assert_eq!(count_occurrences(&response.body, "data-best-match"), 5);
    assert_eq!(
        count_occurrences(&response.body, "data-artwork"),
        10,
        "five category rows and five repeated Best Matches each expose artwork"
    );
    assert!(!response.body.contains("Unrelated"));

    for (text, prefix) in [
        ("Needle Artist", "/artists/"),
        ("Needle Album", "/albums/"),
        ("Needle Track", "/tracks/"),
    ] {
        let href = link_to(&response.body, text);
        assert!(href.starts_with(prefix), "unexpected link: {href}");
        assert_eq!(app.get(&href).status, 200, "result link {href}");
    }

    let fragment = http_get_hx(app.port, "/search?q=needle").unwrap();
    assert_eq!(fragment.status, 200, "{}", fragment.body);
    assert!(
        fragment
            .body
            .contains("<main id=\"content\" hx-history-elt>")
    );
    assert!(!fragment.body.contains("<!doctype html>"));
    assert!(!fragment.body.contains("id=\"sidebar\""));
    assert_eq!(
        count_occurrences(&fragment.body, "class=\"search-result\""),
        5
    );
    assert_eq!(count_occurrences(&fragment.body, "data-best-match"), 5);
    assert_eq!(count_occurrences(&fragment.body, "data-artwork"), 10);

    let album_browse = app.get("/albums?q=Needle");
    assert_eq!(album_browse.status, 200);
    assert!(album_browse.body.contains(">Needle Album</a>"));
    assert!(
        !album_browse.body.contains(">First Album</a>"),
        "Albums browse is title-only; Artist expansion belongs to global search"
    );
}

#[test]
fn home_search_renders_blank_and_no_match_states() {
    let fixture = TestFixture::new();
    write_tagged_flac(
        &fixture.music_dir.join("known.flac"),
        "Known Track",
        &["Known Artist"],
        Some("Known Album"),
        None,
        Some(1),
        Some(1),
        Some(2024),
        Some("Test"),
    );
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();

    for path in ["/search", "/search?q=+++"] {
        let response = app.get(path);
        assert_eq!(response.status, 200, "{path}: {}", response.body);
        assert!(
            response
                .body
                .contains("Enter an Artist, Album, or Track name")
        );
        assert_eq!(
            count_occurrences(&response.body, "class=\"search-result\""),
            0
        );
        assert!(!response.body.contains("id=\"search-empty\""));
    }

    let response = app.get("/search?q=absent");
    assert_eq!(response.status, 200, "{}", response.body);
    assert!(response.body.contains("value=\"absent\""));
    assert!(response.body.contains("id=\"search-empty\""));
    assert!(
        response
            .body
            .contains("No Artists, Albums, or Tracks match “absent”.")
    );
    assert_eq!(
        count_occurrences(&response.body, "class=\"search-result\""),
        0
    );
    assert!(!response.body.contains("Known Track"));

    let fragment = http_get_hx(app.port, "/search?q=absent").unwrap();
    assert_eq!(fragment.status, 200, "{}", fragment.body);
    assert!(
        fragment
            .body
            .contains("<main id=\"content\" hx-history-elt>")
    );
    assert!(fragment.body.contains("id=\"search-empty\""));
    assert!(!fragment.body.contains("<!doctype html>"));
}

#[test]
fn artist_grid_and_headers_render_deterministic_placeholders_and_player_metadata() {
    let fixture = TestFixture::new();
    for index in 0..9 {
        let artist = format!("Artist {index}");
        let album = format!("Album {index}");
        write_tagged_flac(
            &fixture.music_dir.join(format!("track{index}.flac")),
            &format!("Track {index}"),
            &[&artist],
            Some(&album),
            None,
            Some(1),
            Some(1),
            Some(2024),
            Some("Test"),
        );
    }

    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_mixes_ready();

    let first_dashboard = app.get("/");
    let second_dashboard = app.get("/");
    assert_eq!(first_dashboard.status, 200);
    assert_eq!(
        first_dashboard.body, second_dashboard.body,
        "daily artist selection should be stable across requests"
    );
    let random_count = count_occurrences(&first_dashboard.body, "class=\"artist-chip\"");
    assert!((6..=8).contains(&random_count));
    assert_eq!(
        count_occurrences(&first_dashboard.body, "class=\"dashboard-artist-row\""),
        1,
        "Random Artists should be one compact discovery row"
    );
    assert_eq!(
        count_occurrences(&first_dashboard.body, "class=\"artist-card\""),
        0
    );

    let artists = app.get("/artists");
    assert_eq!(artists.status, 200);
    assert!(artists.body.contains("id=\"artist-search\""));
    assert!(artists.body.contains("for=\"artist-search\""));
    assert!(artists.body.contains("action=\"/artists\""));
    assert!(artists.body.contains("data-search-form"));
    assert_eq!(count_occurrences(&artists.body, "class=\"artist-card\""), 9);
    assert_eq!(count_occurrences(&artists.body, "data-artwork"), 9);
    assert!(artists.body.contains("<svg"));
    assert!(
        artists
            .body
            .contains("aria-hidden=\"true\" focusable=\"false\"")
    );
    assert!(artists.body.contains(">A0</text>"));

    let artists_fragment = http_get_hx(app.port, "/artists").unwrap();
    assert_eq!(artists_fragment.status, 200);
    assert!(
        artists_fragment
            .body
            .contains("<main id=\"content\" hx-history-elt>")
    );
    assert!(!artists_fragment.body.contains("<!doctype html>"));
    assert!(!artists_fragment.body.contains("id=\"sidebar\""));
    assert_eq!(
        count_occurrences(&artists_fragment.body, "class=\"artist-card\""),
        9
    );

    // Album browse is title-only, server-paginated, and uses local artwork.
    let albums = app.get("/albums");
    assert_eq!(albums.status, 200);
    assert_eq!(count_occurrences(&albums.body, "class=\"list-meta\""), 9);
    assert!(!albums.body.contains("album-card"));
    assert!(albums.body.contains("id=\"album-search\""));
    assert!(albums.body.contains("action=\"/albums\""));
    assert!(albums.body.contains("data-search-form"));
    assert!(albums.body.contains("list-artwork"));
    assert_eq!(count_occurrences(&albums.body, "data-artwork"), 9);
    let albums_content = http_get_hx(app.port, "/albums").unwrap();
    assert_eq!(albums_content.status, 200);
    assert!(albums_content.body.contains("<svg"));
    assert!(albums_content.body.contains("data-artwork"));

    let library = app.get("/library");
    let artist_href = link_to(&library.body, "Artist 0");
    let artist_page = app.get(&artist_href);
    assert!(artist_page.body.contains("artist-header-image"));
    assert!(artist_page.body.contains("<svg"));
    let artist_artwork = app.get(&format!("{artist_href}/artwork"));
    assert_eq!(artist_artwork.status, 200);
    assert_eq!(
        artist_artwork.header("content-type"),
        Some("image/svg+xml; charset=utf-8")
    );
    assert_eq!(
        artist_artwork.header("x-content-type-options"),
        Some("nosniff")
    );
    assert_eq!(
        artist_artwork.header("content-security-policy"),
        Some("default-src 'none'; sandbox")
    );
    assert!(artist_artwork.body.contains("<svg"));

    let album_href = link_to(&artist_page.body, "Album 0");
    let album_page = app.get(&album_href);
    assert!(album_page.body.contains("album-header-image"));
    assert!(album_page.body.contains("data-album-placeholder=\"&lt;svg"));
    let album_artwork = app.get(&format!("{album_href}/artwork"));
    assert_eq!(album_artwork.status, 200);
    assert_eq!(
        album_artwork.header("content-type"),
        Some("image/svg+xml; charset=utf-8")
    );
    assert!(album_artwork.body.contains("<svg"));

    let track_href = link_to(&album_page.body, "Track 0");
    let track_page = app.get(&track_href);
    assert!(track_page.body.contains("data-album-placeholder=\"&lt;svg"));
    let track_artwork = app.get(&format!("{track_href}/artwork"));
    assert_eq!(track_artwork.status, 200);
    assert_eq!(
        track_artwork.header("content-type"),
        Some("image/svg+xml; charset=utf-8")
    );
    assert!(track_artwork.body.contains("<svg"));
    let corrected_fallback = app.get(&format!(
        "{track_href}/artwork?placeholder=Corrected%20Album"
    ));
    assert_eq!(corrected_fallback.status, 200);
    assert!(corrected_fallback.body.contains("<svg"));
    let excessive_fallback = app.get(&format!(
        "{track_href}/artwork?placeholder={}",
        "x".repeat(513)
    ));
    assert_eq!(
        excessive_fallback.status, 400,
        "an invalid fallback hint must not replace corrected inline art with a raw-title SVG"
    );

    let mixes = app.get("/mixes");
    assert!(mixes.body.contains("data-album-placeholder=\"&lt;svg"));

    let javascript = app.get("/static/app.js");
    assert!(javascript.body.contains("data-album-placeholder"));
    assert!(javascript.body.contains("function updateThumbnail(track)"));
    assert!(
        javascript
            .body
            .contains("function loadQueueTrack(index, trackPlaybackId, options, thumbnailUpdated)")
    );
    let manual_session_start = javascript
        .body
        .find("function beginManualSession")
        .expect("manual Session starter");
    let manual_session = &javascript.body[manual_session_start..];
    let thumbnail_update = manual_session
        .find("updateThumbnail(currentTrack)")
        .expect("manual Session thumbnail update");
    let loading_status = manual_session
        .find("setPlaybackState(\"loading\", \"Starting \"")
        .expect("manual Session loading status");
    assert!(
        thumbnail_update < loading_status,
        "status listeners must observe the new Track artwork"
    );
    assert!(
        javascript
            .body
            .contains("loadQueueTrack(0, session.startingTrackPlaybackId, options, true)")
    );
    for expected in [
        "data-search-region-status",
        "data-search-region-error",
        "completeSearchSwap",
        "matchingSearchRequest",
        "htmx:beforeRequest",
        "htmx:timeout",
        "htmx:abort",
        "htmx:sendAbort",
        "ResizeObserver",
        "--player-height",
        "syncContentAnchor",
    ] {
        assert!(javascript.body.contains(expected), "missing {expected}");
    }
    assert!(!javascript.body.contains("filterArtistCards"));
    assert!(javascript.body.contains("Intl.DateTimeFormat"));
    assert!(javascript.body.contains("time[data-local-datetime]"));
    assert!(javascript.body.contains("/up-next"));
    assert!(
        !javascript.body.contains("/api/recommendations/local"),
        "the player must read prepared Up Next data instead of ranking on a click"
    );
    assert!(javascript.body.contains("/full-listen"));
    assert!(javascript.body.contains("/api/mix-candidates/save"));
    assert!(
        !javascript.body.contains("/api/play-events"),
        "the player must not emit the superseded raw Play Event stream"
    );
    assert!(
        !javascript.body.contains("function placeholderHash"),
        "the browser should consume server SVG rather than duplicate Unicode logic"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dashboard_continue_listening_is_limited_to_five_tracks() {
    let fixture = TestFixture::new();
    for (file, title, number) in [("track.flac", "Track", 1), ("other.flac", "Other Track", 2)] {
        write_tagged_flac(
            &fixture.music_dir.join(file),
            title,
            &["Artist"],
            Some("Album"),
            None,
            Some(number),
            Some(1),
            Some(2024),
            Some("Test"),
        );
    }
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_mixes_ready();
    let pool = app_database(&fixture.data_dir).await;
    let track_id = track_id_by_title(&pool, "Track").await;
    let other_id = track_id_by_title(&pool, "Other Track").await;
    let duration = sqlx::query_scalar::<_, i64>("SELECT duration_ms FROM tracks WHERE id = ?")
        .bind(track_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let other_duration =
        sqlx::query_scalar::<_, i64>("SELECT duration_ms FROM tracks WHERE id = ?")
            .bind(other_id)
            .fetch_one(&pool)
            .await
            .unwrap();

    for index in 0..7 {
        let session_id = format!("dashboard-session-{index}");
        let playback_id = format!("dashboard-playback-{index}");
        let crossed_at = format!("2026-12-25T10:00:0{index}Z");
        let body = full_listen_body(
            track_id,
            "track",
            track_id,
            track_id,
            &playback_id,
            &crossed_at,
            &crossed_at,
            duration,
            duration,
        );
        let response = put_full_listen(app.port, &session_id, &playback_id, &body).unwrap();
        assert_eq!(response.status, 201, "{}", response.body);
    }

    // One Session has two Full Listens. The dashboard preview remains a flat,
    // reverse-chronological five-Track limit; Session grouping stays on /recent.
    let autoplay = full_listen_body(
        other_id,
        "track",
        track_id,
        track_id,
        "dashboard-playback-0",
        "2026-12-25T10:00:00Z",
        "2026-12-25T11:00:00Z",
        other_duration,
        other_duration,
    );
    let response = put_full_listen(
        app.port,
        "dashboard-session-0",
        "dashboard-playback-0-auto",
        &autoplay,
    )
    .unwrap();
    assert_eq!(response.status, 201, "{}", response.body);

    let dashboard = app.get("/");
    assert_eq!(dashboard.status, 200);
    assert_eq!(
        count_occurrences(&dashboard.body, "class=\"recent-track\""),
        5
    );
    assert_eq!(count_occurrences(&dashboard.body, "data-session-id="), 0);
    assert!(dashboard.body.contains("Continue listening"));
    assert!(dashboard.body.contains("href=\"/recent\""));
    assert!(dashboard.body.contains("Artist"));
    assert!(dashboard.body.contains("Album · Autoplay"));
    assert!(dashboard.body.contains("Full Listen details"));
    let newest = dashboard.body.find(">Other Track</a>").unwrap();
    let older = dashboard.body.find(">Track</a>").unwrap();
    assert!(newest < older, "Continue Listening should be newest first");
    let first_details = dashboard
        .body
        .find("<details class=\"recent-track-details\"")
        .unwrap();
    assert!(!dashboard.body[..first_details].contains(">2026-12-25T"));
    assert!(dashboard.body[..first_details].contains("data-local-datetime"));
    assert!(dashboard.body[..first_details].contains("title=\"2026-12-25T11:00:00.000Z\""));

    let recent = app.get("/recent");
    assert_eq!(count_occurrences(&recent.body, "class=\"recent-track\""), 8);
    assert_eq!(count_occurrences(&recent.body, "data-session-id="), 0);
    assert!(!recent.body.contains("+0"));

    let grouped_page = app.get("/recent?view=sessions");
    assert_eq!(count_occurrences(&grouped_page.body, "data-session-id="), 7);
    assert_eq!(
        count_occurrences(&grouped_page.body, "class=\"recent-full-listen\""),
        8
    );
    let grouped = recent_session_section(&grouped_page.body, "dashboard-session-0");
    assert!(grouped.contains(">Track</a>"));
    assert!(grouped.contains("1 autoplay Full Listens"));
    assert_eq!(
        recent_full_listen_titles(grouped),
        vec!["Track", "Other Track"]
    );

    let mixes = app.get("/mixes");
    assert_eq!(count_occurrences(&mixes.body, "data-session-id="), 0);
    assert_eq!(count_occurrences(&mixes.body, "class=\"recent-track\""), 0);

    for body in [
        &dashboard.body,
        &recent.body,
        &grouped_page.body,
        &mixes.body,
    ] {
        assert!(!body.contains("data-play-id="));
        assert!(!body.contains("recent-event"));
        assert!(!body.contains(">full_listen<"));
    }

    let fragment = http_get_hx(app.port, "/").unwrap();
    assert_eq!(fragment.status, 200);
    assert_eq!(
        count_occurrences(&fragment.body, "class=\"recent-track\""),
        5
    );
    assert!(!fragment.body.contains("id=\"sidebar\""));
    pool.close().await;
}

#[test]
fn placeholders_escape_metadata_and_preserve_unicode_initials() {
    let fixture = TestFixture::new();
    write_tagged_flac(
        &fixture.music_dir.join("track.flac"),
        "Track",
        &["BJÖRK"],
        Some("<&"),
        None,
        Some(1),
        Some(1),
        Some(2024),
        Some("Test"),
    );
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();

    let artists = app.get("/artists");
    assert_eq!(artists.status, 200);
    assert!(artists.body.contains(">BJ</text>"));
    assert!(artists.body.contains("data-artist-name=\"BJÖRK\""));

    let library = app.get("/library");
    let artist_href = link_to(&library.body, "BJÖRK");
    let artist_page = app.get(&artist_href);
    let album_href = link_to(&artist_page.body, "&lt;&amp;");
    let album = app.get(&album_href);
    assert_eq!(album.status, 200);
    assert!(album.body.contains(">&lt;&amp;</text>"));
    assert!(album.body.contains("&amp;lt;&amp;amp;&lt;/text&gt;"));
    assert!(!album.body.contains("<&"));
}

#[test]
fn player_status_markup_and_album_track_triggers_expose_identity() {
    let fixture = TestFixture::new();
    write_tagged_flac(
        &fixture.music_dir.join("song.flac"),
        "Title flac",
        &["Artist One", "Artist Two"],
        Some("Album flac"),
        Some("Artist One"),
        Some(1),
        Some(1),
        Some(2024),
        Some("Rock"),
    );
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();

    let dashboard = app.get("/");
    assert_eq!(dashboard.status, 200);
    assert!(dashboard.body.contains("data-playback-state=\"idle\""));
    assert!(dashboard.body.contains("id=\"player-status\""));
    assert!(dashboard.body.contains("id=\"player-skip\""));
    assert!(
        dashboard
            .body
            .contains("aria-label=\"Skip Track\" disabled")
    );
    assert!(dashboard.body.contains("role=\"status\""));
    assert!(dashboard.body.contains("aria-live=\"polite\""));
    assert!(dashboard.body.contains("aria-atomic=\"true\""));
    assert!(dashboard.body.contains("aria-label=\"Current Track\""));
    assert!(dashboard.body.contains("id=\"player-artists\""));
    assert!(dashboard.body.contains("id=\"player-album\""));
    assert!(dashboard.body.contains("role=\"timer\" aria-live=\"off\""));
    assert!(
        dashboard
            .body
            .contains("<label for=\"player-seek\">Seek</label>")
    );
    assert!(dashboard.body.contains("aria-valuetext=\"\""));
    assert!(dashboard.body.contains("<span id=\"player-track\"></span>"));
    assert!(!dashboard.body.contains("No Track selected"));
    assert!(!dashboard.body.contains("Idle — no Track selected"));
    let main_end = dashboard
        .body
        .find("</main>")
        .expect("main content should close");
    let player_start = dashboard
        .body
        .find("<footer id=\"player\"")
        .expect("full page should include the player");
    assert!(
        main_end < player_start,
        "the persistent player must stay outside the HTMX content region"
    );

    let library = app.get("/library");
    let artist_href = link_to(&library.body, "Artist One");
    let artist_page = app.get(&artist_href);
    let album_href = link_to(&artist_page.body, "Album flac");
    let album_page = app.get(&album_href);
    assert_eq!(album_page.status, 200);
    assert_play_triggers_expose_identity(&album_page.body);
    assert!(
        album_page
            .body
            .contains("data-track-artists=\"Artist One, Artist Two\"")
    );
    assert!(album_page.body.contains("data-track-album=\"Album flac\""));
    let album_id = album_href
        .strip_prefix("/albums/")
        .expect("Album path should contain its ID");
    assert!(album_page.body.contains("data-play-album"));
    assert!(
        album_page
            .body
            .contains(&format!("data-album-id=\"{album_id}\""))
    );
    assert_eq!(
        count_occurrences(&album_page.body, "data-play-track"),
        1,
        "the individual Track button must remain a Track-only selection"
    );
    assert_eq!(
        count_occurrences(&album_page.body, "<footer id=\"player\""),
        1
    );

    // Integration regression: the player and MusicBrainz page share AlbumHeader,
    // but only the player template needs the separately supplied album_id.
    let musicbrainz_page = app.get(&format!("/albums/{album_id}/musicbrainz"));
    assert_eq!(musicbrainz_page.status, 200, "{}", musicbrainz_page.body);
    assert!(
        musicbrainz_page
            .body
            .contains("MusicBrainz tools: Album flac")
    );
    assert!(
        musicbrainz_page
            .body
            .contains("name=\"confirmation\" value=\"purge\" required")
    );
    assert!(
        musicbrainz_page
            .body
            .contains("Raw Tag observations and file provenance")
    );
    assert_eq!(
        musicbrainz_page.body.matches("<form ").count(),
        musicbrainz_page.body.matches("hx-post=").count()
    );
    let musicbrainz_fragment =
        http_get_hx(app.port, &format!("/albums/{album_id}/musicbrainz")).unwrap();
    assert_eq!(musicbrainz_fragment.status, 200);
    assert!(
        musicbrainz_fragment
            .body
            .contains("<main id=\"content\" hx-history-elt>")
    );
    assert!(!musicbrainz_fragment.body.contains("id=\"sidebar\""));
    assert!(!musicbrainz_fragment.body.contains("id=\"player\""));

    let album_fragment = http_get_hx(app.port, &album_href).unwrap();
    assert_eq!(album_fragment.status, 200);
    assert_play_triggers_expose_identity(&album_fragment.body);
    assert!(!album_fragment.body.contains("id=\"player-status\""));
    assert!(!album_fragment.body.contains("<footer id=\"player\""));

    let track_href = link_to(&album_page.body, "Title flac");
    let track_page = app.get(&track_href);
    assert_eq!(track_page.status, 200);
    assert_play_triggers_expose_identity(&track_page.body);
    assert!(
        track_page
            .body
            .contains("data-track-artists=\"Artist One, Artist Two\"")
    );
    assert!(track_page.body.contains("data-track-album=\"Album flac\""));
    assert!(!track_page.body.contains("data-play-album"));
    assert!(!track_page.body.contains("data-play-mix"));
    assert_eq!(
        count_occurrences(&track_page.body, "<footer id=\"player\""),
        1
    );

    let track_fragment = http_get_hx(app.port, &track_href).unwrap();
    assert_eq!(track_fragment.status, 200);
    assert_play_triggers_expose_identity(&track_fragment.body);
    assert!(!track_fragment.body.contains("id=\"player-status\""));
    assert!(!track_fragment.body.contains("<footer id=\"player\""));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_recommendations_are_deterministic_complete_and_explicitly_exhausted() {
    let fixture = TestFixture::new();
    for index in 0..5 {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(format!("track{index}.flac")),
            &format!("Track {index}"),
            &format!("Artist {index}"),
            &format!("Album {index}"),
            &["Rock"],
        );
    }
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();
    let pool = app_database(&fixture.data_dir).await;
    let mut ids = Vec::new();
    for index in 0..5 {
        ids.push(track_id_by_title(&pool, &format!("Track {index}")).await);
    }

    // A heard Track remains recommendable; local recommendations are not a
    // Discovery-eligibility query. This also gives the ranker local history.
    let heard_duration =
        sqlx::query_scalar::<_, i64>("SELECT duration_ms FROM tracks WHERE id = ?")
            .bind(ids[4])
            .fetch_one(&pool)
            .await
            .unwrap();
    let heard_at = rfc3339_days_ago(1);
    let heard_body = manual_track_full_listen_body(
        ids[4],
        "recommendation-history-playback",
        &heard_at,
        heard_duration,
        heard_duration,
    );
    assert_eq!(
        put_full_listen(
            app.port,
            "recommendation-history-session",
            "recommendation-history-playback",
            &heard_body,
        )
        .unwrap()
        .status,
        201
    );
    let sessions_before = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM playback_sessions")
        .fetch_one(&pool)
        .await
        .unwrap();

    let limited_body = local_recommendation_body("track", ids[0], ids[0], &[ids[1]], Some(2));
    let limited_response = post_local_recommendation(app.port, &limited_body).unwrap();
    assert_eq!(limited_response.status, 200, "{}", limited_response.body);
    let limited: serde_json::Value = serde_json::from_str(&limited_response.body).unwrap();
    assert_eq!(limited["returned_count"], 2);
    assert_eq!(limited["total_matching"], 3);
    assert_eq!(limited["exhausted"], false);
    assert_eq!(limited["ranking_profile"]["name"], "local-mix-v1");
    assert_eq!(limited["ranking_profile"]["history_window"], "all_time");
    assert_eq!(
        limited["ranking_profile"]["anchor_track_id"].as_i64(),
        Some(ids[0])
    );
    let limited_ids = recommendation_ids(&limited);
    assert_eq!(limited_ids.len(), 2);
    assert!(!limited_ids.contains(&ids[0]));
    assert!(!limited_ids.contains(&ids[1]));
    assert_eq!(
        limited_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        2,
        "recommendations must not repeat Tracks"
    );

    let retry = post_local_recommendation(app.port, &limited_body).unwrap();
    assert_eq!(retry.status, 200);
    let retry_json: serde_json::Value = serde_json::from_str(&retry.body).unwrap();
    assert_eq!(
        retry_json, limited,
        "identical local inputs on the same UTC day must be deterministic"
    );
    assert_eq!(recommendation_ids(&retry_json), limited_ids);

    let complete_body = local_recommendation_body("track", ids[0], ids[0], &[ids[1]], None);
    let complete_response = post_local_recommendation(app.port, &complete_body).unwrap();
    assert_eq!(complete_response.status, 200, "{}", complete_response.body);
    let complete: serde_json::Value = serde_json::from_str(&complete_response.body).unwrap();
    assert_eq!(complete["returned_count"], 3);
    assert_eq!(complete["total_matching"], 3);
    assert_eq!(complete["exhausted"], true);
    let complete_ids = recommendation_ids(&complete);
    assert_eq!(complete_ids.len(), 3);
    assert!(complete_ids.contains(&ids[4]));
    assert_eq!(
        &complete_ids[..2],
        limited_ids.as_slice(),
        "a limited response must be a prefix of the complete Session-start ordering"
    );
    assert_eq!(
        complete_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        3
    );
    for track in complete["tracks"].as_array().unwrap() {
        assert!(track["duration_ms"].as_i64().unwrap() > 0);
        assert!(
            track["album_placeholder_svg"]
                .as_str()
                .unwrap()
                .contains("<svg")
        );
        let audio_url = track["audio_url"].as_str().unwrap();
        assert_eq!(app.get(audio_url).status, 200, "DTO must be playable");
        assert_eq!(
            track["url"].as_str().unwrap(),
            format!("/tracks/{}", track["id"].as_i64().unwrap())
        );
    }

    let complete_retry = post_local_recommendation(app.port, &complete_body).unwrap();
    let complete_retry_json: serde_json::Value =
        serde_json::from_str(&complete_retry.body).unwrap();
    assert_eq!(complete_retry_json, complete);
    assert_eq!(recommendation_ids(&complete_retry_json), complete_ids);

    let exhausted_body = local_recommendation_body("track", ids[0], ids[0], &ids[1..], None);
    let exhausted_response = post_local_recommendation(app.port, &exhausted_body).unwrap();
    assert_eq!(exhausted_response.status, 200);
    let exhausted: serde_json::Value = serde_json::from_str(&exhausted_response.body).unwrap();
    assert_eq!(exhausted["tracks"], serde_json::json!([]));
    assert_eq!(exhausted["returned_count"], 0);
    assert_eq!(exhausted["total_matching"], 0);
    assert_eq!(exhausted["exhausted"], true);

    for body in [
        local_recommendation_body("track", ids[0], ids[0], &[], Some(0)),
        local_recommendation_body("track", ids[0], ids[0], &[], Some(-1)),
        local_recommendation_body("track", ids[0], ids[0], &[0], None),
        local_recommendation_body("track", ids[1], ids[0], &[], None),
    ] {
        assert_eq!(
            post_local_recommendation(app.port, &body).unwrap().status,
            400,
            "invalid recommendation input must be rejected: {body}"
        );
    }
    let missing = local_recommendation_body("track", 999999, 999999, &[], None);
    assert_eq!(
        post_local_recommendation(app.port, &missing)
            .unwrap()
            .status,
        404
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM playback_sessions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        sessions_before,
        "stateless recommendations must not persist Sessions or a Queue"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name LIKE '%queue%'",
        )
        .fetch_one(&pool)
        .await
        .unwrap(),
        0
    );
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_recommendations_validate_and_exclude_album_and_mix_contexts() {
    let fixture = TestFixture::new();
    for (file, title, album) in [
        ("a1.flac", "Album One", "Shared Album"),
        ("a2.flac", "Album Two", "Shared Album"),
        ("b1.flac", "Other One", "Other Album"),
        ("c1.flac", "Third One", "Third Album"),
    ] {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(file),
            title,
            "Context Artist",
            album,
            &["Jazz"],
        );
    }
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();
    let pool = app_database(&fixture.data_dir).await;
    let album_one = track_id_by_title(&pool, "Album One").await;
    let album_two = track_id_by_title(&pool, "Album Two").await;
    let other_one = track_id_by_title(&pool, "Other One").await;
    let third_one = track_id_by_title(&pool, "Third One").await;
    let album_id = sqlx::query_scalar::<_, i64>("SELECT album_id FROM tracks WHERE id = ?")
        .bind(album_one)
        .fetch_one(&pool)
        .await
        .unwrap();

    let album_body = local_recommendation_body("album", album_id, album_one, &[], None);
    let album_response = post_local_recommendation(app.port, &album_body).unwrap();
    assert_eq!(album_response.status, 200, "{}", album_response.body);
    let album_page: serde_json::Value = serde_json::from_str(&album_response.body).unwrap();
    let album_ids = recommendation_ids(&album_page);
    assert_eq!(album_page["total_matching"], 2);
    assert_eq!(album_page["exhausted"], true);
    assert!(!album_ids.contains(&album_one));
    assert!(
        !album_ids.contains(&album_two),
        "the server must exclude the whole selected Album even without client exclusions"
    );
    assert!(album_ids.contains(&other_one) && album_ids.contains(&third_one));

    let wrong_album = local_recommendation_body("album", album_id, other_one, &[], None);
    assert_eq!(
        post_local_recommendation(app.port, &wrong_album)
            .unwrap()
            .status,
        400
    );
    let missing_album = local_recommendation_body("album", 999999, album_one, &[], None);
    assert_eq!(
        post_local_recommendation(app.port, &missing_album)
            .unwrap()
            .status,
        404
    );

    let user_id = host_user_id(&pool).await;
    let mix_id = 9001;
    sqlx::query(
        "INSERT INTO mixes (\
           id, user_id, mix_type, theme, generation_key, selection_inputs_json, weights_json\
         ) VALUES (?, ?, 'discovery', 'jazz', 'recommendation-context-mix', '{}', '{}')",
    )
    .bind(mix_id)
    .bind(user_id)
    .execute(&pool)
    .await
    .unwrap();
    for (position, track_id) in [(0, album_one), (1, album_two)] {
        sqlx::query(
            "INSERT INTO mix_tracks (\
               mix_id, position, track_id, score, snapshot_title, snapshot_artist_names, \
               snapshot_album_title, snapshot_genres_display, snapshot_duration_ms\
             ) SELECT ?, ?, id, 0.0, title, 'Snapshot Artist', 'Snapshot Album', 'jazz', duration_ms \
             FROM tracks WHERE id = ?",
        )
        .bind(mix_id)
        .bind(position)
        .bind(track_id)
        .execute(&pool)
        .await
        .unwrap();
    }

    let mix_body = local_recommendation_body("mix", mix_id, album_one, &[], None);
    let mix_response = post_local_recommendation(app.port, &mix_body).unwrap();
    assert_eq!(mix_response.status, 200, "{}", mix_response.body);
    let mix_page: serde_json::Value = serde_json::from_str(&mix_response.body).unwrap();
    let mix_ids = recommendation_ids(&mix_page);
    assert_eq!(mix_page["total_matching"], 2);
    assert!(!mix_ids.contains(&album_one) && !mix_ids.contains(&album_two));
    assert!(mix_ids.contains(&other_one) && mix_ids.contains(&third_one));

    let wrong_mix = local_recommendation_body("mix", mix_id, other_one, &[], None);
    assert_eq!(
        post_local_recommendation(app.port, &wrong_mix)
            .unwrap()
            .status,
        400
    );
    let missing_mix = local_recommendation_body("mix", 999999, album_one, &[], None);
    assert_eq!(
        post_local_recommendation(app.port, &missing_mix)
            .unwrap()
            .status,
        404
    );
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recent_queries_use_explicit_cursor_pagination_beyond_one_hundred() {
    let fixture = TestFixture::new();
    copy_fixture(&fixture.music_dir, "track.flac", "song.flac");
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();
    let pool = app_database(&fixture.data_dir).await;
    let user_id = host_user_id(&pool).await;
    let track_id = track_id_by_title(&pool, "Title flac").await;
    let start = chrono::DateTime::parse_from_rfc3339("2026-12-25T00:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    for index in 0..205_i64 {
        // Pair timestamps to exercise the Full Listen ID tie-breaker too.
        let crossed_at = (start + chrono::Duration::seconds(index / 2))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        insert_full_listen_at(&pool, user_id, track_id, &crossed_at, 600, 1000).await;
    }

    let default_page: serde_json::Value =
        serde_json::from_str(&app.get("/api/playback-sessions").body).unwrap();
    assert_eq!(default_page["limit"], 25);
    assert_eq!(default_page["sessions"].as_array().unwrap().len(), 25);
    assert_eq!(default_page["has_more"], true);

    let mut cursor = None::<String>;
    let mut page_sizes = Vec::new();
    let mut session_ids = Vec::new();
    loop {
        let path = match &cursor {
            Some(cursor) => format!("/api/playback-sessions?limit=100&cursor={cursor}"),
            None => "/api/playback-sessions?limit=100".to_string(),
        };
        let response = app.get(&path);
        assert_eq!(response.status, 200, "{}", response.body);
        let page: serde_json::Value = serde_json::from_str(&response.body).unwrap();
        let sessions = page["sessions"].as_array().unwrap();
        page_sizes.push(sessions.len());
        session_ids.extend(
            sessions
                .iter()
                .map(|session| session["id"].as_str().unwrap().to_string()),
        );
        if page["has_more"].as_bool().unwrap() {
            cursor = Some(page["next_cursor"].as_str().unwrap().to_string());
        } else {
            assert!(page["next_cursor"].is_null());
            break;
        }
    }
    assert_eq!(page_sizes, vec![100, 100, 5]);
    assert_eq!(session_ids.len(), 205);
    assert_eq!(
        session_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        205,
        "keyset pagination must not duplicate or skip Sessions, including timestamp ties"
    );
    assert_eq!(
        session_ids.first().map(String::as_str),
        Some("fixture-session-205")
    );

    let mut cursor = None::<String>;
    let mut full_listen_ids = Vec::new();
    loop {
        let path = match &cursor {
            Some(cursor) => format!("/api/full-listens?limit=100&cursor={cursor}"),
            None => "/api/full-listens?limit=100".to_string(),
        };
        let response = app.get(&path);
        assert_eq!(response.status, 200, "{}", response.body);
        let page: serde_json::Value = serde_json::from_str(&response.body).unwrap();
        full_listen_ids.extend(
            page["full_listens"]
                .as_array()
                .unwrap()
                .iter()
                .map(|full_listen| full_listen["id"].as_i64().unwrap()),
        );
        if page["has_more"].as_bool().unwrap() {
            cursor = Some(page["next_cursor"].as_str().unwrap().to_string());
        } else {
            assert!(page["next_cursor"].is_null());
            break;
        }
    }
    assert_eq!(full_listen_ids.len(), 205);
    assert_eq!(
        full_listen_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        205
    );

    for path in [
        "/api/playback-sessions?cursor=v1.not-a-number",
        "/api/playback-sessions?cursor=v1.999999",
        "/api/playback-sessions?limit=101",
        "/api/full-listens?cursor=v1.999999",
        "/recent?cursor=v1.not-a-number",
        "/recent?cursor=v1.999999",
        "/recent?limit=101",
        "/recent?view=unknown",
    ] {
        assert_eq!(app.get(path).status, 400, "invalid query: {path}");
    }

    // Follow the server-rendered HTMX links, rather than constructing cursors
    // in the test, to prove Session-grouped HTML Recent exposes all 205 Sessions.
    let mut path = "/recent?limit=100&view=sessions".to_string();
    let mut html_page_sizes = Vec::new();
    let mut html_session_ids = Vec::new();
    loop {
        let response = app.get(&path);
        assert_eq!(response.status, 200, "{}", response.body);
        assert!(!response.body.contains("data-play-id="));
        assert!(!response.body.contains("recent-event"));
        let ids = recent_session_ids(&response.body);
        html_page_sizes.push(ids.len());
        html_session_ids.extend(ids.into_iter().map(str::to_string));
        if response.body.contains(">Older</a>") {
            let next = link_to(&response.body, "Older").replace("&amp;", "&");
            assert!(
                response
                    .body
                    .contains("hx-get=\"/recent?limit=100&amp;view=sessions&amp;cursor=")
            );
            path = next;
        } else {
            assert!(response.body.contains(">Newest</a>"));
            break;
        }
    }
    assert_eq!(html_page_sizes, vec![100, 100, 5]);
    assert_eq!(html_session_ids.len(), 205);
    assert_eq!(
        html_session_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        205,
        "rendered keyset links must not duplicate or omit Sessions"
    );
    assert_eq!(
        html_session_ids.first().map(String::as_str),
        Some("fixture-session-205")
    );

    let track_page = app.get("/recent?limit=100");
    let track_ids = recent_full_listen_ids(&track_page.body);
    assert_eq!(track_ids.len(), 100);
    assert_eq!(track_ids.first(), Some(&205));
    assert!(recent_session_ids(&track_page.body).is_empty());
    assert!(
        track_page
            .body
            .contains("hx-get=\"/recent?limit=100&amp;cursor=")
    );

    let fragment = http_get_hx(app.port, "/recent?limit=100").unwrap();
    assert_eq!(fragment.status, 200);
    assert!(
        fragment
            .body
            .contains("<main id=\"content\" hx-history-elt>")
    );
    assert!(!fragment.body.contains("<!doctype html>"));
    assert!(!fragment.body.contains("id=\"sidebar\""));
    assert_eq!(recent_full_listen_ids(&fragment.body).len(), 100);
    assert!(
        fragment
            .body
            .contains("hx-get=\"/recent?limit=100&amp;cursor=")
    );
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn track_playback_ids_cannot_be_reused_across_sessions() {
    let fixture = TestFixture::new();
    for (file, title) in [("first.flac", "First"), ("second.flac", "Second")] {
        write_tagged_flac(
            &fixture.music_dir.join(file),
            title,
            &["Artist"],
            Some("Album"),
            None,
            Some(1),
            Some(1),
            Some(2026),
            Some("Rock"),
        );
    }
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();
    let pool = app_database(&fixture.data_dir).await;
    let first_id = track_id_by_title(&pool, "First").await;
    let second_id = track_id_by_title(&pool, "Second").await;
    let first_duration =
        sqlx::query_scalar::<_, i64>("SELECT duration_ms FROM tracks WHERE id = ?")
            .bind(first_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let second_duration =
        sqlx::query_scalar::<_, i64>("SELECT duration_ms FROM tracks WHERE id = ?")
            .bind(second_id)
            .fetch_one(&pool)
            .await
            .unwrap();

    // The starting Track is skipped, while an auto-played Track creates the
    // Session. Both the skipped starting ID and the Full Listen path ID now
    // belong to this Session's per-User Track Playback namespace.
    let original = full_listen_body(
        second_id,
        "track",
        first_id,
        first_id,
        "skipped-start-id",
        "2026-12-25T08:00:00Z",
        "2026-12-25T09:00:00Z",
        second_duration,
        second_duration,
    );
    assert_eq!(
        put_full_listen(app.port, "original-session", "original-auto-id", &original,)
            .unwrap()
            .status,
        201
    );

    let reuse_skipped_start = full_listen_body(
        first_id,
        "track",
        first_id,
        first_id,
        "skipped-start-id",
        "2026-12-25T08:30:00Z",
        "2026-12-25T10:00:00Z",
        first_duration,
        first_duration,
    );
    let skipped_reuse = put_full_listen(
        app.port,
        "reuse-skipped-session",
        "new-session-path-1",
        &reuse_skipped_start,
    )
    .unwrap();
    assert_eq!(skipped_reuse.status, 409, "{}", skipped_reuse.body);

    let reuse_skipped_as_path = full_listen_body(
        first_id,
        "track",
        first_id,
        first_id,
        "fresh-start-id",
        "2026-12-25T08:30:00Z",
        "2026-12-25T10:00:00Z",
        first_duration,
        first_duration,
    );
    let skipped_path_reuse = put_full_listen(
        app.port,
        "reuse-skipped-path-session",
        "skipped-start-id",
        &reuse_skipped_as_path,
    )
    .unwrap();
    assert_eq!(
        skipped_path_reuse.status, 409,
        "{}",
        skipped_path_reuse.body
    );

    let reuse_full_listen = full_listen_body(
        second_id,
        "track",
        second_id,
        second_id,
        "original-auto-id",
        "2026-12-25T08:30:00Z",
        "2026-12-25T10:00:00Z",
        second_duration,
        second_duration,
    );
    let full_listen_reuse = put_full_listen(
        app.port,
        "reuse-full-listen-session",
        "new-session-path-2",
        &reuse_full_listen,
    )
    .unwrap();
    assert_eq!(full_listen_reuse.status, 409, "{}", full_listen_reuse.body);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM playback_sessions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM track_full_listens")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );

    // Reusing the original starting ID within that same Session remains valid.
    let same_session = full_listen_body(
        first_id,
        "track",
        first_id,
        first_id,
        "skipped-start-id",
        "2026-12-25T08:00:00Z",
        "2026-12-25T10:00:00Z",
        first_duration,
        first_duration,
    );
    assert_eq!(
        put_full_listen(
            app.port,
            "original-session",
            "original-auto-2",
            &same_session
        )
        .unwrap()
        .status,
        201
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM playback_sessions")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM track_full_listens")
            .fetch_one(&pool)
            .await
            .unwrap(),
        2
    );
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recent_cursor_uses_the_same_latest_full_listen_row_for_ordering() {
    let fixture = TestFixture::new();
    copy_fixture(&fixture.music_dir, "track.flac", "song.flac");
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();
    let pool = app_database(&fixture.data_dir).await;
    let track_id = track_id_by_title(&pool, "Title flac").await;
    let duration = sqlx::query_scalar::<_, i64>("SELECT duration_ms FROM tracks WHERE id = ?")
        .bind(track_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    let newer = full_listen_body(
        track_id,
        "track",
        track_id,
        track_id,
        "out-of-order-start",
        "2026-12-25T08:00:00Z",
        "2026-12-25T12:00:00Z",
        duration,
        duration,
    );
    let newer_response =
        put_full_listen(app.port, "out-of-order-session", "newer-crossing", &newer).unwrap();
    assert_eq!(newer_response.status, 201, "{}", newer_response.body);
    let newer_id = serde_json::from_str::<serde_json::Value>(&newer_response.body).unwrap()["id"]
        .as_i64()
        .unwrap();

    // This row has a greater ID but an older crossing timestamp. It must not
    // replace the actual latest row used for Session ordering and cursors.
    let older = full_listen_body(
        track_id,
        "track",
        track_id,
        track_id,
        "out-of-order-start",
        "2026-12-25T08:00:00Z",
        "2026-12-25T09:00:00Z",
        duration,
        duration,
    );
    let older_response = put_full_listen(
        app.port,
        "out-of-order-session",
        "older-crossing-higher-id",
        &older,
    )
    .unwrap();
    assert_eq!(older_response.status, 201, "{}", older_response.body);
    let older_id = serde_json::from_str::<serde_json::Value>(&older_response.body).unwrap()["id"]
        .as_i64()
        .unwrap();
    assert!(older_id > newer_id);

    let middle = manual_track_full_listen_body(
        track_id,
        "middle-start",
        "2026-12-25T11:00:00Z",
        duration,
        duration,
    );
    let middle_response =
        put_full_listen(app.port, "middle-session", "middle-start", &middle).unwrap();
    assert_eq!(middle_response.status, 201, "{}", middle_response.body);
    let middle_id = serde_json::from_str::<serde_json::Value>(&middle_response.body).unwrap()["id"]
        .as_i64()
        .unwrap();

    let session: serde_json::Value =
        serde_json::from_str(&app.get("/api/playback-sessions/out-of-order-session").body).unwrap();
    assert_eq!(session["latest_full_listen_at"], "2026-12-25T12:00:00.000Z");
    let ordered = session["full_listens"].as_array().unwrap();
    assert_eq!(ordered[0]["id"].as_i64(), Some(older_id));
    assert_eq!(ordered[1]["id"].as_i64(), Some(newer_id));

    let first_page: serde_json::Value =
        serde_json::from_str(&app.get("/api/playback-sessions?limit=1").body).unwrap();
    assert_eq!(first_page["sessions"][0]["id"], "out-of-order-session");
    assert_eq!(first_page["has_more"], true);
    let expected_cursor = format!("v1.{newer_id}");
    assert_eq!(
        first_page["next_cursor"].as_str(),
        Some(expected_cursor.as_str())
    );

    let second_page: serde_json::Value = serde_json::from_str(
        &app.get(&format!(
            "/api/playback-sessions?limit=1&cursor={expected_cursor}"
        ))
        .body,
    )
    .unwrap();
    assert_eq!(
        second_page["sessions"].as_array().unwrap().len(),
        1,
        "the Session between the newer and older timestamps must not be skipped"
    );
    assert_eq!(second_page["sessions"][0]["id"], "middle-session");
    assert_eq!(second_page["has_more"], false);
    assert!(second_page["next_cursor"].is_null());

    let rendered = app.get("/recent");
    assert_eq!(
        recent_full_listen_ids(&rendered.body),
        vec![newer_id, middle_id, older_id],
        "default HTML history uses reverse-chronological Full Listens, not Session creation or row ID"
    );
    assert!(recent_session_ids(&rendered.body).is_empty());

    let grouped = app.get("/recent?view=sessions");
    assert_eq!(
        recent_session_ids(&grouped.body),
        vec!["out-of-order-session", "middle-session"],
        "Session HTML uses the latest Full Listen timestamp, not Session creation or greatest row ID"
    );
    assert_eq!(
        recent_full_listen_crossings(recent_session_section(
            &grouped.body,
            "out-of-order-session"
        )),
        vec!["2026-12-25T09:00:00.000Z", "2026-12-25T12:00:00.000Z"],
        "the expandable Session Full Listens retain their ascending crossing order"
    );
    pool.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepared_up_next_is_deterministic_ordered_and_duplicate_free() {
    let fixture = TestFixture::new();
    for index in 0..5 {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(format!("track{index}.flac")),
            &format!("Track {index}"),
            &format!("Artist {index}"),
            &format!("Album {index}"),
            &["Rock"],
        );
    }
    // A second encoding represents the same logical Track and must not produce
    // a duplicate prepared candidate.
    fs::copy(
        fixture.music_dir.join("track1.flac"),
        fixture.music_dir.join("track1-alternate.flac"),
    )
    .unwrap();

    let app = TestApp::start_with_env(
        &fixture.data_dir,
        &fixture.music_dir,
        &[
            ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
            ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "3"),
        ],
    );
    app.wait_until_scan_completed();
    app.wait_until_up_next_completed();

    let mut track_ids = Vec::new();
    for index in 0..5 {
        track_ids.push(track_id_for(
            &app,
            &format!("Artist {index}"),
            &format!("Album {index}"),
            &format!("Track {index}"),
        ));
    }
    let anchor = track_ids[2];
    let response = app.get(&format!("/api/tracks/{anchor}/up-next"));
    assert_eq!(response.status, 200, "{}", response.body);
    let prepared: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    assert_eq!(prepared["status"], "ready");
    assert_eq!(prepared["anchor_track_id"], anchor);
    assert_eq!(prepared["provenance"]["ranker_version"], "local-up-next-v3");
    assert!(
        prepared["provenance"]["scanner_generation"]
            .as_str()
            .is_some_and(|generation| !generation.is_empty())
    );
    assert!(
        prepared["provenance"]["prepared_at"]
            .as_str()
            .is_some_and(|timestamp| !timestamp.is_empty())
    );

    let candidates = prepared["candidates"].as_array().unwrap();
    let candidate_ids = candidates
        .iter()
        .map(|track| track["id"].as_i64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        candidate_ids,
        vec![track_ids[0], track_ids[1], track_ids[3]],
        "equal-scoring candidates use Track ID order and exclude the anchor"
    );
    assert_eq!(
        candidate_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        candidate_ids.len()
    );
    for candidate in candidates {
        assert_eq!(
            app.get(candidate["audio_url"].as_str().unwrap()).status,
            200,
            "every prepared candidate must remain playable"
        );
    }

    let retry = app.get(&format!("/api/tracks/{anchor}/up-next"));
    assert_eq!(retry.status, 200);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&retry.body).unwrap(),
        prepared,
        "the read contract returns stored data without reranking"
    );

    let outside_anchor = track_ids[4];
    let outside: serde_json::Value = serde_json::from_str(
        &app.get(&format!("/api/tracks/{outside_anchor}/up-next"))
            .body,
    )
    .unwrap();
    let outside_ids = outside["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|track| track["id"].as_i64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        outside_ids,
        vec![track_ids[0], track_ids[1], track_ids[2]],
        "an anchor outside the global prefix leaves the first candidates unchanged"
    );

    let status: serde_json::Value =
        serde_json::from_str(&app.get("/api/up-next/status").body).unwrap();
    assert_eq!(status["state"], "completed");
    assert_eq!(status["total_tracks"], 5);
    assert_eq!(status["completed_tracks"], 5);
    assert_eq!(status["candidate_limit"], 3);
    assert_eq!(
        status["scanner_generation"],
        prepared["provenance"]["scanner_generation"]
    );

    let pool = app_database(&fixture.data_dir).await;
    sqlx::query(
        "UPDATE up_next_runs SET ranker_version = 'local-up-next-v1' \
         WHERE id = (SELECT current_run_id FROM up_next_state WHERE id = 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;
    let old_ranker: serde_json::Value =
        serde_json::from_str(&app.get(&format!("/api/tracks/{anchor}/up-next")).body).unwrap();
    assert_eq!(old_ranker["status"], "stale");
    assert_eq!(old_ranker["candidates"], serde_json::json!([]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepared_up_next_reinstalls_completed_lists_after_intervening_run() {
    let fixture = TestFixture::new();
    for index in 0..4 {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(format!("track{index}.flac")),
            &format!("Track {index}"),
            &format!("Artist {index}"),
            &format!("Album {index}"),
            &["Rock"],
        );
    }
    let a_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        ("MIX_GENRE_WEIGHT", "0.45"),
        ("MIX_HISTORY_WEIGHT", "0.35"),
    ];
    let first_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &a_envs);
    first_app.wait_until_scan_completed();
    first_app.wait_until_up_next_completed();
    let anchor = track_id_for(&first_app, "Artist 0", "Album 0", "Track 0");
    let first: serde_json::Value =
        serde_json::from_str(&first_app.get(&format!("/api/tracks/{anchor}/up-next")).body)
            .unwrap();
    assert_eq!(first["status"], "ready");
    drop(first_app);

    let b_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        ("MIX_GENRE_WEIGHT", "0.90"),
        ("MIX_HISTORY_WEIGHT", "0.35"),
    ];
    let second_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &b_envs);
    second_app.wait_until_scan_completed();
    second_app.wait_until_up_next_completed();
    let intervening: serde_json::Value = serde_json::from_str(
        &second_app
            .get(&format!("/api/tracks/{anchor}/up-next"))
            .body,
    )
    .unwrap();
    assert_eq!(intervening["status"], "ready");
    assert_ne!(
        intervening["provenance"]["input_fingerprint"],
        first["provenance"]["input_fingerprint"]
    );
    drop(second_app);

    let third_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &a_envs);
    third_app.wait_until_scan_completed();
    third_app.wait_until_up_next_completed();
    let restored: serde_json::Value =
        serde_json::from_str(&third_app.get(&format!("/api/tracks/{anchor}/up-next")).body)
            .unwrap();
    assert_eq!(
        restored["status"], "ready",
        "reinstalling run A must replay list ownership overwritten by run B"
    );
    assert_eq!(restored["candidates"], first["candidates"]);
    assert_eq!(
        restored["provenance"]["input_fingerprint"],
        first["provenance"]["input_fingerprint"]
    );
    drop(third_app);

    let fourth_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &a_envs);
    fourth_app.wait_until_scan_completed();
    fourth_app.wait_until_up_next_completed();
    let reused_status: serde_json::Value =
        serde_json::from_str(&fourth_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(reused_status["state"], "completed");
    assert_eq!(reused_status["reused_tracks"], 4);
    let reused: serde_json::Value = serde_json::from_str(
        &fourth_app
            .get(&format!("/api/tracks/{anchor}/up-next"))
            .body,
    )
    .unwrap();
    assert_eq!(
        reused, restored,
        "the repaired run is reusable byte-for-byte"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepared_up_next_replays_partial_anchor_ownership_after_intervening_run() {
    let fixture = TestFixture::new();
    for index in 0..5 {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(format!("track{index}.flac")),
            &format!("Track {index}"),
            &format!("Artist {index}"),
            &format!("Album {index}"),
            &["Rock"],
        );
    }
    let first_gate = fixture.data_dir.join("up-next-owner-a-first");
    let first_gate_env = first_gate.to_string_lossy().into_owned();
    let first_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        ("MIX_GENRE_WEIGHT", "0.45"),
        ("MIX_HISTORY_WEIGHT", "0.35"),
        (
            "MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR",
            first_gate_env.as_str(),
        ),
    ];
    let first_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &first_envs);
    first_app.wait_until_scan_completed();
    for index in 0..3 {
        release_test_gate_prefix(&first_gate, "scoring-", index);
    }
    for index in 0..3 {
        release_test_gate_prefix(&first_gate, "order-", index);
    }
    wait_for_test_gate(&first_gate, 0);
    let anchor = track_id_for(&first_app, "Artist 0", "Album 0", "Track 0");
    let first: serde_json::Value =
        serde_json::from_str(&first_app.get(&format!("/api/tracks/{anchor}/up-next")).body)
            .unwrap();
    assert_eq!(first["status"], "ready");
    drop(first_app);

    let second_gate = fixture.data_dir.join("up-next-owner-b");
    let second_gate_env = second_gate.to_string_lossy().into_owned();
    let second_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        ("MIX_GENRE_WEIGHT", "0.90"),
        ("MIX_HISTORY_WEIGHT", "0.35"),
        (
            "MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR",
            second_gate_env.as_str(),
        ),
    ];
    let second_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &second_envs);
    second_app.wait_until_scan_completed();
    for index in 0..3 {
        release_test_gate_prefix(&second_gate, "scoring-", index);
    }
    for index in 0..3 {
        release_test_gate_prefix(&second_gate, "order-", index);
    }
    release_scan_gate(&second_gate, 0);
    wait_for_test_gate(&second_gate, 1);
    drop(second_app);

    let third_gate = fixture.data_dir.join("up-next-owner-a-resumed");
    let third_gate_env = third_gate.to_string_lossy().into_owned();
    let third_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        ("MIX_GENRE_WEIGHT", "0.45"),
        ("MIX_HISTORY_WEIGHT", "0.35"),
        (
            "MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR",
            third_gate_env.as_str(),
        ),
    ];
    let third_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &third_envs);
    third_app.wait_until_scan_completed();
    wait_for_test_gate(&third_gate, 0);
    let replayed_status: serde_json::Value =
        serde_json::from_str(&third_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(replayed_status["scored_tracks"], 5);
    assert_eq!(replayed_status["ordered_tracks"], 5);
    assert_eq!(
        replayed_status["completed_tracks"], 2,
        "anchor ownership restarts at zero while scoring/order checkpoints remain intact"
    );
    for index in 0..3 {
        release_scan_gate(&third_gate, index);
    }
    third_app.wait_until_up_next_completed();
    let restored: serde_json::Value =
        serde_json::from_str(&third_app.get(&format!("/api/tracks/{anchor}/up-next")).body)
            .unwrap();
    assert_eq!(restored["status"], "ready");
    assert_eq!(restored["candidates"], first["candidates"]);
    assert_eq!(
        restored["provenance"]["input_fingerprint"],
        first["provenance"]["input_fingerprint"]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepared_up_next_preserves_partial_prefix_without_intervening_anchor_writes() {
    let fixture = TestFixture::new();
    for index in 0..5 {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(format!("track{index}.flac")),
            &format!("Track {index}"),
            &format!("Artist {index}"),
            &format!("Album {index}"),
            &["Rock"],
        );
    }
    let first_gate = fixture.data_dir.join("up-next-prefix-a-first");
    let first_gate_env = first_gate.to_string_lossy().into_owned();
    let first_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        ("MIX_GENRE_WEIGHT", "0.45"),
        ("MIX_HISTORY_WEIGHT", "0.35"),
        (
            "MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR",
            first_gate_env.as_str(),
        ),
    ];
    let first_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &first_envs);
    first_app.wait_until_scan_completed();
    for index in 0..3 {
        release_test_gate_prefix(&first_gate, "scoring-", index);
    }
    for index in 0..3 {
        release_test_gate_prefix(&first_gate, "order-", index);
    }
    wait_for_test_gate(&first_gate, 0);
    let first_status: serde_json::Value =
        serde_json::from_str(&first_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(first_status["completed_tracks"], 2);
    let first_cursor = first_status["last_track_id"].as_i64().unwrap();
    let anchor = track_id_for(&first_app, "Artist 0", "Album 0", "Track 0");
    let first: serde_json::Value =
        serde_json::from_str(&first_app.get(&format!("/api/tracks/{anchor}/up-next")).body)
            .unwrap();
    drop(first_app);

    // B completes scoring and its final ordering batch, but is stopped before
    // order finalization and before its first anchor write.
    let second_gate = fixture.data_dir.join("up-next-prefix-b-no-anchors");
    let second_gate_env = second_gate.to_string_lossy().into_owned();
    let second_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        ("MIX_GENRE_WEIGHT", "0.90"),
        ("MIX_HISTORY_WEIGHT", "0.35"),
        (
            "MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR",
            second_gate_env.as_str(),
        ),
    ];
    let second_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &second_envs);
    second_app.wait_until_scan_completed();
    for index in 0..3 {
        release_test_gate_prefix(&second_gate, "scoring-", index);
    }
    for index in 0..2 {
        release_test_gate_prefix(&second_gate, "order-", index);
    }
    wait_for_test_gate_prefix(&second_gate, "order-", 2);
    let second_status: serde_json::Value =
        serde_json::from_str(&second_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(second_status["completed_tracks"], 0);
    assert_eq!(second_status["last_track_id"], 0);
    drop(second_app);

    let third_gate = fixture.data_dir.join("up-next-prefix-a-resumed");
    let third_gate_env = third_gate.to_string_lossy().into_owned();
    let third_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        ("MIX_GENRE_WEIGHT", "0.45"),
        ("MIX_HISTORY_WEIGHT", "0.35"),
        (
            "MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR",
            third_gate_env.as_str(),
        ),
    ];
    let third_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &third_envs);
    third_app.wait_until_scan_completed();
    wait_for_test_gate(&third_gate, 0);
    let resumed_status: serde_json::Value =
        serde_json::from_str(&third_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(
        resumed_status["completed_tracks"], 4,
        "A resumes after its durable prefix instead of repeating the first batch"
    );
    assert!(resumed_status["last_track_id"].as_i64().unwrap() > first_cursor);
    let preserved: serde_json::Value =
        serde_json::from_str(&third_app.get(&format!("/api/tracks/{anchor}/up-next")).body)
            .unwrap();
    assert_eq!(
        preserved, first,
        "the untouched prefix retains its original prepared timestamp and candidates"
    );

    for index in 0..2 {
        release_scan_gate(&third_gate, index);
    }
    third_app.wait_until_up_next_completed();
    let completed_status: serde_json::Value =
        serde_json::from_str(&third_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(completed_status["completed_tracks"], 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepared_up_next_restart_resumes_batches_and_reuses_completed_lists() {
    let fixture = TestFixture::new();
    for index in 0..5 {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(format!("track{index}.flac")),
            &format!("Track {index}"),
            &format!("Artist {index}"),
            &format!("Album {index}"),
            &["Jazz"],
        );
    }
    let first_gate = fixture.data_dir.join("up-next-gate-first");
    let first_gate_env = first_gate.to_string_lossy().into_owned();
    let first_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        (
            "MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR",
            first_gate_env.as_str(),
        ),
    ];
    let first_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &first_envs);
    first_app.wait_until_scan_completed();
    for index in 0..3 {
        release_test_gate_prefix(&first_gate, "scoring-", index);
    }
    for index in 0..3 {
        release_test_gate_prefix(&first_gate, "order-", index);
    }
    wait_for_test_gate(&first_gate, 0);

    let first_anchor = track_id_for(&first_app, "Artist 0", "Album 0", "Track 0");
    let first_status: serde_json::Value =
        serde_json::from_str(&first_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(first_status["state"], "processing");
    assert_eq!(first_status["completed_tracks"], 2);
    assert_eq!(first_status["total_tracks"], 5);
    let first_prepared_response = first_app.get(&format!("/api/tracks/{first_anchor}/up-next"));
    assert_eq!(first_prepared_response.status, 200);
    let first_prepared: serde_json::Value =
        serde_json::from_str(&first_prepared_response.body).unwrap();
    assert_eq!(first_prepared["status"], "ready");
    drop(first_app);

    let second_gate = fixture.data_dir.join("up-next-gate-second");
    let second_gate_env = second_gate.to_string_lossy().into_owned();
    let second_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        (
            "MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR",
            second_gate_env.as_str(),
        ),
    ];
    let second_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &second_envs);
    second_app.wait_until_scan_completed();
    wait_for_test_gate(&second_gate, 0);
    let resumed_status: serde_json::Value =
        serde_json::from_str(&second_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(resumed_status["state"], "processing");
    assert_eq!(
        resumed_status["completed_tracks"], 4,
        "restart continues after the durable keyset instead of repeating batch one"
    );
    assert_eq!(
        resumed_status["scanner_generation"], first_status["scanner_generation"],
        "an unchanged Library keeps the same scanner generation"
    );
    let resumed_prepared: serde_json::Value = serde_json::from_str(
        &second_app
            .get(&format!("/api/tracks/{first_anchor}/up-next"))
            .body,
    )
    .unwrap();
    assert_eq!(
        resumed_prepared, first_prepared,
        "restart must not rewrite an already completed list"
    );

    release_scan_gate(&second_gate, 0);
    wait_for_test_gate(&second_gate, 1);
    let completed_status: serde_json::Value =
        serde_json::from_str(&second_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(completed_status["state"], "completed");
    assert_eq!(completed_status["completed_tracks"], 5);
    release_scan_gate(&second_gate, 1);
    drop(second_app);

    let third_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        ("MIX_SONIC_WEIGHT", "0.90"),
        ("MIX_DIVERSITY_WEIGHT", "0.80"),
    ];
    let third_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &third_envs);
    third_app.wait_until_scan_completed();
    third_app.wait_until_up_next_completed();
    let reused_status: serde_json::Value =
        serde_json::from_str(&third_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(reused_status["state"], "completed");
    assert_eq!(reused_status["completed_tracks"], 5);
    assert_eq!(reused_status["reused_tracks"], 5);
    let reused_prepared: serde_json::Value = serde_json::from_str(
        &third_app
            .get(&format!("/api/tracks/{first_anchor}/up-next"))
            .body,
    )
    .unwrap();
    assert_eq!(
        reused_prepared, first_prepared,
        "an unchanged completed run is reused byte-for-byte"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepared_up_next_restart_resumes_persistent_scoring_progress() {
    let fixture = TestFixture::new();
    for index in 0..5 {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(format!("track{index}.flac")),
            &format!("Track {index}"),
            &format!("Artist {index}"),
            &format!("Album {index}"),
            &["Rock"],
        );
    }
    let first_gate = fixture.data_dir.join("up-next-scoring-first");
    let first_gate_env = first_gate.to_string_lossy().into_owned();
    let first_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        (
            "MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR",
            first_gate_env.as_str(),
        ),
    ];
    let first_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &first_envs);
    first_app.wait_until_scan_completed();
    wait_for_test_gate_prefix(&first_gate, "scoring-", 0);
    let first_status: serde_json::Value =
        serde_json::from_str(&first_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(first_status["state"], "processing");
    assert_eq!(first_status["scored_tracks"], 2);
    assert_eq!(first_status["completed_tracks"], 0);
    assert!(first_status["score_cursor"].as_i64().unwrap() > 0);
    drop(first_app);

    let second_gate = fixture.data_dir.join("up-next-scoring-second");
    let second_gate_env = second_gate.to_string_lossy().into_owned();
    let second_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        (
            "MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR",
            second_gate_env.as_str(),
        ),
    ];
    let second_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &second_envs);
    second_app.wait_until_scan_completed();
    wait_for_test_gate_prefix(&second_gate, "scoring-", 0);
    let resumed_status: serde_json::Value =
        serde_json::from_str(&second_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(resumed_status["scored_tracks"], 4);
    assert_eq!(resumed_status["completed_tracks"], 0);
    assert!(
        resumed_status["score_cursor"].as_i64().unwrap()
            > first_status["score_cursor"].as_i64().unwrap(),
        "the durable scoring keyset advances instead of restarting at zero"
    );

    release_test_gate_prefix(&second_gate, "scoring-", 0);
    wait_for_test_gate_prefix(&second_gate, "scoring-", 1);
    let scored_status: serde_json::Value =
        serde_json::from_str(&second_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(scored_status["scored_tracks"], 5);
    release_test_gate_prefix(&second_gate, "scoring-", 1);
    for index in 0..3 {
        release_test_gate_prefix(&second_gate, "order-", index);
    }
    for index in 0..3 {
        release_scan_gate(&second_gate, index);
    }
    second_app.wait_until_up_next_completed();
    drop(second_app);

    let third_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        ("MIX_SONIC_WEIGHT", "0.90"),
        ("MIX_DIVERSITY_WEIGHT", "0.80"),
    ];
    let third_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &third_envs);
    third_app.wait_until_scan_completed();
    third_app.wait_until_up_next_completed();
    let reused_status: serde_json::Value =
        serde_json::from_str(&third_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(reused_status["scored_tracks"], 5);
    assert_eq!(reused_status["completed_tracks"], 5);
    assert_eq!(reused_status["reused_tracks"], 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepared_up_next_restart_resumes_persistent_base_order_progress() {
    let fixture = TestFixture::new();
    for index in 0..5 {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(format!("track{index}.flac")),
            &format!("Track {index}"),
            &format!("Artist {index}"),
            &format!("Album {index}"),
            &["Rock"],
        );
    }
    let first_gate = fixture.data_dir.join("up-next-order-first");
    let first_gate_env = first_gate.to_string_lossy().into_owned();
    let first_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        (
            "MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR",
            first_gate_env.as_str(),
        ),
    ];
    let first_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &first_envs);
    first_app.wait_until_scan_completed();
    for index in 0..3 {
        release_test_gate_prefix(&first_gate, "scoring-", index);
    }
    wait_for_test_gate_prefix(&first_gate, "order-", 0);

    let first_status: serde_json::Value =
        serde_json::from_str(&first_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(first_status["state"], "processing");
    assert_eq!(first_status["scored_tracks"], 5);
    assert_eq!(first_status["ordered_tracks"], 2);
    assert_eq!(first_status["completed_tracks"], 0);
    assert_eq!(first_status["order_ready"], false);
    let first_cursor = first_status["order_cursor_track_id"].as_i64().unwrap();
    assert!(first_cursor > 0);

    let pool = app_database(&fixture.data_dir).await;
    let first_rows = sqlx::query_as::<_, (i64, i64)>(
        "SELECT position, track_id FROM up_next_base_order ORDER BY position",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(first_rows.len(), 2);
    assert_eq!(first_rows[0].0, 0);
    assert_eq!(first_rows[1].0, 1);
    pool.close().await;
    drop(first_app);

    let second_gate = fixture.data_dir.join("up-next-order-second");
    let second_gate_env = second_gate.to_string_lossy().into_owned();
    let second_envs = [
        ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
        (
            "MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR",
            second_gate_env.as_str(),
        ),
    ];
    let second_app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &second_envs);
    second_app.wait_until_scan_completed();
    wait_for_test_gate_prefix(&second_gate, "order-", 0);

    let resumed_status: serde_json::Value =
        serde_json::from_str(&second_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(resumed_status["ordered_tracks"], 4);
    assert_eq!(resumed_status["completed_tracks"], 0);
    assert!(
        resumed_status["order_cursor_track_id"].as_i64().unwrap() > first_cursor,
        "the durable base-order keyset advances instead of restarting at zero"
    );

    let pool = app_database(&fixture.data_dir).await;
    let resumed_rows = sqlx::query_as::<_, (i64, i64)>(
        "SELECT position, track_id FROM up_next_base_order ORDER BY position",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(resumed_rows.len(), 4);
    assert_eq!(&resumed_rows[..2], first_rows.as_slice());
    assert_eq!(
        resumed_rows
            .iter()
            .map(|row| row.1)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        4,
        "restart must not duplicate completed base-order rows"
    );
    pool.close().await;

    release_test_gate_prefix(&second_gate, "order-", 0);
    release_test_gate_prefix(&second_gate, "order-", 1);
    for index in 0..3 {
        release_scan_gate(&second_gate, index);
    }
    second_app.wait_until_up_next_completed();
    let completed_status: serde_json::Value =
        serde_json::from_str(&second_app.get("/api/up-next/status").body).unwrap();
    assert_eq!(completed_status["ordered_tracks"], 5);
    assert_eq!(completed_status["order_ready"], true);
    assert_eq!(completed_status["completed_tracks"], 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepared_up_next_older_prepare_cannot_overwrite_newer_attempt() {
    let fixture = TestFixture::new();
    for index in 0..4 {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(format!("track{index}.flac")),
            &format!("Track {index}"),
            &format!("Artist {index}"),
            &format!("Album {index}"),
            &["Rock"],
        );
    }
    let gate_dir = fixture.data_dir.join("up-next-prepare-order-gate");
    fs::create_dir_all(&gate_dir).unwrap();
    fs::write(gate_dir.join("prepare-gate-enabled"), b"enabled").unwrap();
    for index in 0..2 {
        fs::write(
            gate_dir.join(format!("scoring-release-{index}")),
            b"release",
        )
        .unwrap();
        fs::write(gate_dir.join(format!("release-{index}")), b"release").unwrap();
        fs::write(gate_dir.join(format!("order-release-{index}")), b"release").unwrap();
    }
    let gate_env = gate_dir.to_string_lossy().into_owned();
    let app = TestApp::start_with_env(
        &fixture.data_dir,
        &fixture.music_dir,
        &[
            ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
            ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "3"),
            ("MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR", gate_env.as_str()),
        ],
    );
    let old_token = wait_for_prepare_token(&gate_dir, "");

    let rescan = http_request(app.port, "POST", "/rescan", &[], None).unwrap();
    assert_eq!(rescan.status, 303);
    let new_token = wait_for_prepare_token(&gate_dir, &old_token);
    assert_ne!(new_token, old_token);
    release_prepare_gate(&gate_dir, &new_token);
    app.wait_until_up_next_completed();
    let status_before: serde_json::Value =
        serde_json::from_str(&app.get("/api/up-next/status").body).unwrap();
    assert_eq!(status_before["state"], "completed");
    assert_eq!(
        status_before["worker_token"].as_str(),
        Some(new_token.as_str())
    );
    let anchor = track_id_for(&app, "Artist 0", "Album 0", "Track 0");
    let prepared_before: serde_json::Value =
        serde_json::from_str(&app.get(&format!("/api/tracks/{anchor}/up-next")).body).unwrap();

    release_prepare_gate(&gate_dir, &old_token);
    wait_for_prepare_finished(&gate_dir, &old_token);
    std::thread::sleep(Duration::from_millis(100));
    let status_after: serde_json::Value =
        serde_json::from_str(&app.get("/api/up-next/status").body).unwrap();
    assert_eq!(
        status_after, status_before,
        "an older prepare attempt must not overwrite or fail the newer run"
    );
    let prepared_after: serde_json::Value =
        serde_json::from_str(&app.get(&format!("/api/tracks/{anchor}/up-next")).body).unwrap();
    assert_eq!(prepared_after, prepared_before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepared_up_next_overlapping_rescan_fences_older_worker() {
    const TRACK_COUNT: i64 = 20;
    let fixture = TestFixture::new();
    for index in 0..TRACK_COUNT {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(format!("track{index}.flac")),
            &format!("Track {index}"),
            &format!("Artist {index}"),
            &format!("Album {index}"),
            &["Rock"],
        );
    }
    let gate_dir = fixture.data_dir.join("up-next-overlap-gate");
    let gate_env = gate_dir.to_string_lossy().into_owned();
    let app = TestApp::start_with_env(
        &fixture.data_dir,
        &fixture.music_dir,
        &[
            ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
            ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "3"),
            ("MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR", gate_env.as_str()),
        ],
    );
    app.wait_until_scan_completed();
    for index in 0..(TRACK_COUNT / 2) {
        release_test_gate_prefix(&gate_dir, "scoring-", index as usize);
    }
    for index in 0..(TRACK_COUNT / 2) {
        release_test_gate_prefix(&gate_dir, "order-", index as usize);
    }
    wait_for_test_gate(&gate_dir, 0);
    app.wait_until_up_next_track_count(2);
    let first_anchor = track_id_for(&app, "Artist 0", "Album 0", "Track 0");
    let first_prepared: serde_json::Value =
        serde_json::from_str(&app.get(&format!("/api/tracks/{first_anchor}/up-next")).body)
            .unwrap();
    let initial_status: serde_json::Value =
        serde_json::from_str(&app.get("/api/up-next/status").body).unwrap();
    let old_worker_token = initial_status["worker_token"].as_str().unwrap().to_string();

    // The scan coordinator is free, so this rescan starts while the first
    // preparation attempt is paused after its first anchor batch.
    let rescan = http_request(app.port, "POST", "/rescan", &[], None).unwrap();
    assert_eq!(rescan.status, 303);
    app.wait_until_scan_completed();
    app.wait_until_up_next_started(Duration::from_secs(10));
    app.wait_until_up_next_track_count(4);
    let new_status: serde_json::Value =
        serde_json::from_str(&app.get("/api/up-next/status").body).unwrap();
    assert_ne!(
        new_status["worker_token"].as_str(),
        Some(old_worker_token.as_str()),
        "each scan attempt needs a distinct fence token"
    );
    fs::write(
        gate_dir.join(format!("fail-{old_worker_token}-0")),
        b"fail only the older attempt",
    )
    .unwrap();

    // Release the old and new workers together. The old attempt fails at the
    // gate and must not fail or advance the newer attempt.
    for index in 0..((TRACK_COUNT / 2 - 1) as usize) {
        release_scan_gate(&gate_dir, index);
    }
    app.wait_until_up_next_completed();
    let final_status: serde_json::Value =
        serde_json::from_str(&app.get("/api/up-next/status").body).unwrap();
    assert_eq!(final_status["state"], "completed");
    assert_eq!(final_status["failure_message"], serde_json::Value::Null);
    assert_eq!(final_status["scored_tracks"], TRACK_COUNT);
    assert_eq!(
        final_status["completed_tracks"], TRACK_COUNT,
        "overlapping attempts must not double-count anchor batches"
    );
    assert_eq!(
        final_status["scanner_generation"],
        initial_status["scanner_generation"]
    );
    let after_prepared: serde_json::Value =
        serde_json::from_str(&app.get(&format!("/api/tracks/{first_anchor}/up-next")).body)
            .unwrap();
    assert_eq!(
        after_prepared, first_prepared,
        "a newer attempt must not rewrite an already completed list"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepared_up_next_ranking_input_changes_are_stale_and_reprepared() {
    let fixture = TestFixture::new();
    for index in 0..4 {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(format!("track{index}.flac")),
            &format!("Track {index}"),
            &format!("Artist {index}"),
            &format!("Album {index}"),
            &["Rock"],
        );
    }
    let app = TestApp::start_with_env(
        &fixture.data_dir,
        &fixture.music_dir,
        &[("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "3")],
    );
    app.wait_until_scan_completed();
    app.wait_until_up_next_completed();
    let mut ids = Vec::new();
    for index in 0..4 {
        ids.push(track_id_for(
            &app,
            &format!("Artist {index}"),
            &format!("Album {index}"),
            &format!("Track {index}"),
        ));
    }
    let anchor = ids[0];
    let before: serde_json::Value =
        serde_json::from_str(&app.get(&format!("/api/tracks/{anchor}/up-next")).body).unwrap();
    assert_eq!(before["status"], "ready");

    let heard_duration = track_duration_ms_for(&app, "Artist 3", "Album 3", "Track 3");
    let heard_body = manual_track_full_listen_body(
        ids[3],
        "up-next-input-playback",
        &rfc3339_days_ago(1),
        heard_duration,
        heard_duration,
    );
    let heard = put_full_listen(
        app.port,
        "up-next-input-session",
        "up-next-input-playback",
        &heard_body,
    )
    .unwrap();
    assert_eq!(heard.status, 201, "{}", heard.body);

    let stale: serde_json::Value =
        serde_json::from_str(&app.get(&format!("/api/tracks/{anchor}/up-next")).body).unwrap();
    assert_eq!(stale["status"], "stale");
    assert_eq!(stale["candidates"], serde_json::json!([]));
    assert_eq!(
        stale["provenance"]["input_revision"],
        before["provenance"]["input_revision"]
    );
    assert!(
        stale["current_provenance"]["input_revision"]
            .as_i64()
            .unwrap()
            > before["provenance"]["input_revision"].as_i64().unwrap()
    );
    let stale_status: serde_json::Value =
        serde_json::from_str(&app.get("/api/up-next/status").body).unwrap();
    assert_eq!(stale_status["state"], "stale");

    let full_listens_before = app.get("/api/full-listens?limit=100").body;
    let sessions_before = app.get("/api/playback-sessions?limit=100").body;
    let track_page_before = app.get(&format!("/tracks/{anchor}")).body;
    let media_files_before = music_snapshot(&fixture.music_dir);

    let rescan = http_request(app.port, "POST", "/rescan", &[], None).unwrap();
    assert_eq!(rescan.status, 303);
    app.wait_until_scan_completed();
    app.wait_until_up_next_completed();
    let reprepared: serde_json::Value =
        serde_json::from_str(&app.get(&format!("/api/tracks/{anchor}/up-next")).body).unwrap();
    assert_eq!(reprepared["status"], "ready");
    assert_eq!(
        reprepared["provenance"]["scanner_generation"],
        before["provenance"]["scanner_generation"]
    );
    assert!(
        reprepared["provenance"]["input_revision"].as_i64().unwrap()
            > before["provenance"]["input_revision"].as_i64().unwrap()
    );
    assert_eq!(
        app.get("/api/full-listens?limit=100").body,
        full_listens_before,
        "preparation must not rewrite Full Listens"
    );
    assert_eq!(
        app.get("/api/playback-sessions?limit=100").body,
        sessions_before,
        "preparation must not rewrite Playback Sessions"
    );
    assert_eq!(
        app.get(&format!("/tracks/{anchor}")).body,
        track_page_before,
        "preparation must preserve the Track's rendered identity and Metadata"
    );
    assert_eq!(
        music_snapshot(&fixture.music_dir),
        media_files_before,
        "preparation must not write Media Files"
    );

    let revision = reprepared["provenance"]["input_revision"].as_i64().unwrap();
    let retry = put_full_listen(
        app.port,
        "up-next-input-session",
        "up-next-input-playback",
        &heard_body,
    )
    .unwrap();
    assert_eq!(retry.status, 200);
    let after_retry: serde_json::Value =
        serde_json::from_str(&app.get(&format!("/api/tracks/{anchor}/up-next")).body).unwrap();
    assert_eq!(after_retry["status"], "ready");
    assert_eq!(
        after_retry["provenance"]["input_revision"].as_i64(),
        Some(revision),
        "an idempotent callback retry is not a new ranking input"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prepared_up_next_invalidates_old_generations_and_marks_unavailable_tracks() {
    let fixture = TestFixture::new();
    for index in 0..5 {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(format!("track{index}.flac")),
            &format!("Track {index}"),
            &format!("Artist {index}"),
            &format!("Album {index}"),
            &["Jazz"],
        );
    }
    let gate_dir = fixture.data_dir.join("up-next-generation-gate");
    let gate_env = gate_dir.to_string_lossy().into_owned();
    let app = TestApp::start_with_env(
        &fixture.data_dir,
        &fixture.music_dir,
        &[
            ("MY_BUDDY_MATT_TEST_UP_NEXT_BATCH_SIZE", "2"),
            ("MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT", "2"),
            ("MY_BUDDY_MATT_TEST_UP_NEXT_GATE_DIR", gate_env.as_str()),
        ],
    );
    app.wait_until_scan_completed();
    for index in 0..3 {
        release_test_gate_prefix(&gate_dir, "scoring-", index);
    }
    for index in 0..3 {
        release_test_gate_prefix(&gate_dir, "order-", index);
    }
    for index in 0..3 {
        release_scan_gate(&gate_dir, index);
    }
    app.wait_until_up_next_completed();

    let first_anchor = track_id_for(&app, "Artist 0", "Album 0", "Track 0");
    let removed_anchor = track_id_for(&app, "Artist 4", "Album 4", "Track 4");
    let old_prepared: serde_json::Value = serde_json::from_str(
        &app.get(&format!("/api/tracks/{removed_anchor}/up-next"))
            .body,
    )
    .unwrap();
    assert_eq!(old_prepared["status"], "ready");

    // Reuse the gate directory for the manual rescan, but make its first gate
    // new so the old last Track can be observed while the new run is partial.
    fs::remove_file(gate_dir.join("waiting-0")).unwrap();
    fs::remove_file(gate_dir.join("release-0")).unwrap();
    fs::remove_file(fixture.music_dir.join("track4.flac")).unwrap();
    write_tagged_flac_with_genres(
        &fixture.music_dir.join("new.flac"),
        "New Track",
        "New Artist",
        "New Album",
        &["Jazz"],
    );
    let rescan = http_request(app.port, "POST", "/rescan", &[], None).unwrap();
    assert_eq!(rescan.status, 303);
    app.wait_until_scan_completed();
    wait_for_test_gate(&gate_dir, 0);

    let processing: serde_json::Value =
        serde_json::from_str(&app.get("/api/up-next/status").body).unwrap();
    assert_eq!(processing["state"], "processing");
    assert_eq!(processing["completed_tracks"], 2);
    assert_ne!(
        processing["scanner_generation"],
        old_prepared["provenance"]["scanner_generation"]
    );
    let stale: serde_json::Value = serde_json::from_str(
        &app.get(&format!("/api/tracks/{removed_anchor}/up-next"))
            .body,
    )
    .unwrap();
    assert_eq!(stale["status"], "stale");
    assert_eq!(stale["candidates"], serde_json::json!([]));
    assert_eq!(
        stale["provenance"]["scanner_generation"],
        old_prepared["provenance"]["scanner_generation"]
    );
    assert_eq!(
        stale["current_provenance"]["scanner_generation"],
        processing["scanner_generation"]
    );

    release_scan_gate(&gate_dir, 0);
    app.wait_until_up_next_completed();
    let unavailable: serde_json::Value = serde_json::from_str(
        &app.get(&format!("/api/tracks/{removed_anchor}/up-next"))
            .body,
    )
    .unwrap();
    assert_eq!(unavailable["status"], "unavailable");
    assert_eq!(unavailable["candidates"], serde_json::json!([]));
    assert_eq!(
        unavailable["provenance"]["scanner_generation"],
        processing["scanner_generation"]
    );

    let new_anchor = track_id_for(&app, "New Artist", "New Album", "New Track");
    let new_prepared: serde_json::Value =
        serde_json::from_str(&app.get(&format!("/api/tracks/{new_anchor}/up-next")).body).unwrap();
    assert_eq!(new_prepared["status"], "ready");
    let candidate_ids = new_prepared["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|candidate| candidate["id"].as_i64().unwrap())
        .collect::<Vec<_>>();
    assert!(!candidate_ids.contains(&new_anchor));
    assert!(!candidate_ids.contains(&removed_anchor));
    assert_eq!(
        candidate_ids
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        candidate_ids.len()
    );

    let first_prepared: serde_json::Value =
        serde_json::from_str(&app.get(&format!("/api/tracks/{first_anchor}/up-next")).body)
            .unwrap();
    assert_eq!(first_prepared["status"], "ready");
    assert!(
        first_prepared["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .all(|candidate| candidate["id"].as_i64() != Some(removed_anchor))
    );
}

#[test]
#[ignore = "production-scale acceptance; run explicitly to avoid routine-suite resource contention"]
fn prepared_up_next_processes_production_scale_library_in_bounded_batches() {
    const TRACK_COUNT: i64 = 58_566;
    const MEDIA_FILE_COUNT: i64 = 118_478;
    const RELATION_COUNT: i64 = 100;
    const FIXTURE_WRITERS: i64 = 8;
    let started = Instant::now();
    let fixture = TestFixture::new();
    for relation in 0..RELATION_COUNT {
        fs::create_dir_all(fixture.music_dir.join(format!("bulk/{relation:03}"))).unwrap();
    }

    // Build real tagged fixtures without 58,566 parser/writer cycles. Titles
    // have a fixed width, so copying 200 valid templates and patching one
    // verified title offset preserves the format and all other Tags.
    const PLACEHOLDER: &str = "Bulk Track 00000";
    let template_dir = fixture.data_dir.join("up-next-templates");
    fs::create_dir_all(&template_dir).unwrap();
    let mut templates = std::collections::HashMap::new();
    for relation in 0..RELATION_COUNT {
        for genre in ["Rock", "Jazz"] {
            let path = template_dir.join(format!("{relation:03}-{genre}.flac"));
            write_tagged_flac_with_genres(
                &path,
                PLACEHOLDER,
                &format!("Bulk Artist {relation:03}"),
                &format!("Bulk Album {relation:03}"),
                &[genre],
            );
            let bytes = fs::read(&path).unwrap();
            let offset = bytes
                .windows(PLACEHOLDER.len())
                .position(|window| window == PLACEHOLDER.as_bytes())
                .expect("template title offset");
            assert_eq!(
                bytes
                    .windows(PLACEHOLDER.len())
                    .filter(|window| *window == PLACEHOLDER.as_bytes())
                    .count(),
                1,
                "template title must be unique before patching"
            );
            templates.insert((relation, genre), (path, offset));
        }
    }

    // Every resulting Media File still goes through the real scanner. Hard
    // links supply alternate encodings without duplicating their Tag bytes.
    std::thread::scope(|scope| {
        for worker in 0..FIXTURE_WRITERS {
            let music_dir = &fixture.music_dir;
            let templates = &templates;
            scope.spawn(move || {
                let mut index = worker;
                while index < TRACK_COUNT {
                    let relation = index % RELATION_COUNT;
                    let genre = if index % 2 == 0 { "Rock" } else { "Jazz" };
                    let (template, offset) = &templates[&(relation, genre)];
                    let destination =
                        music_dir.join(format!("bulk/{relation:03}/track{index:05}.flac"));
                    fs::copy(template, &destination).unwrap();
                    let mut file = fs::OpenOptions::new()
                        .write(true)
                        .open(&destination)
                        .unwrap();
                    file.seek(std::io::SeekFrom::Start(*offset as u64)).unwrap();
                    let title = format!("Bulk Track {index:05}");
                    assert_eq!(title.len(), PLACEHOLDER.len());
                    file.write_all(title.as_bytes()).unwrap();
                    index += FIXTURE_WRITERS;
                }
            });
        }
    });
    for index in 0..(MEDIA_FILE_COUNT - TRACK_COUNT) {
        let source_index = index % TRACK_COUNT;
        let relation = source_index % RELATION_COUNT;
        let alternate = index / TRACK_COUNT;
        let source = fixture
            .music_dir
            .join(format!("bulk/{relation:03}/track{source_index:05}.flac"));
        let destination = fixture.music_dir.join(format!(
            "bulk/{relation:03}/track{source_index:05}-alt{alternate}.flac"
        ));
        if fs::hard_link(&source, &destination).is_err() {
            fs::copy(&source, &destination).unwrap();
        }
    }

    eprintln!("fixture generation completed in {:?}", started.elapsed());
    let scan_started = Instant::now();
    let app = TestApp::start_with_env(
        &fixture.data_dir,
        &fixture.music_dir,
        &[("MY_BUDDY_MATT_TEST_SCAN_BATCH_SIZE", "256")],
    );
    app.wait_until_up_next_started(Duration::from_secs(600));
    let preparation_started = Instant::now();
    eprintln!(
        "Library scan handoff completed in {:?}",
        scan_started.elapsed()
    );
    app.wait_until_up_next_completed_with_poll(
        Duration::from_secs(600),
        Duration::from_millis(250),
    );
    eprintln!(
        "Up Next preparation completed in {:?}",
        preparation_started.elapsed()
    );
    let status: serde_json::Value =
        serde_json::from_str(&app.get("/api/up-next/status").body).unwrap();
    assert_eq!(status["state"], "completed");
    assert_eq!(status["total_tracks"], TRACK_COUNT);
    assert_eq!(status["scored_tracks"], TRACK_COUNT);
    assert_eq!(status["completed_tracks"], TRACK_COUNT);
    assert_eq!(status["batch_size"], 256);
    assert_eq!(status["candidate_limit"], 25);
    assert_eq!(status["order_ready"], true);
    assert_eq!(status["ranker_version"], "local-up-next-v3");

    let library = app.get("/library/fragment");
    assert!(
        library
            .body
            .contains(&format!("{TRACK_COUNT} Tracks indexed"))
    );
    assert!(
        library
            .body
            .contains(&format!("{MEDIA_FILE_COUNT} Media Files indexed"))
    );
    assert!(
        library
            .body
            .contains(&format!("{MEDIA_FILE_COUNT} Media Files discovered"))
    );

    for index in [0, TRACK_COUNT / 2, TRACK_COUNT - 1] {
        let relation = index % RELATION_COUNT;
        let anchor = track_id_for(
            &app,
            &format!("Bulk Artist {relation:03}"),
            &format!("Bulk Album {relation:03}"),
            &format!("Bulk Track {index:05}"),
        );
        let prepared: serde_json::Value =
            serde_json::from_str(&app.get(&format!("/api/tracks/{anchor}/up-next")).body).unwrap();
        assert_eq!(prepared["status"], "ready");
        assert_eq!(
            prepared["provenance"]["scanner_generation"],
            status["scanner_generation"]
        );
        let candidates = prepared["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), 25);
        let ids = candidates
            .iter()
            .map(|candidate| candidate["id"].as_i64().unwrap())
            .collect::<Vec<_>>();
        assert!(!ids.contains(&anchor));
        assert_eq!(
            ids.iter().collect::<std::collections::HashSet<_>>().len(),
            ids.len()
        );
        assert_eq!(
            app.get(candidates[0]["audio_url"].as_str().unwrap()).status,
            200
        );
    }
    eprintln!(
        "production-scale Up Next acceptance completed in {:?}",
        started.elapsed()
    );
}

#[test]
fn genre_continuation_returns_a_shared_genre_track_and_honors_exclusions() {
    let fixture = TestFixture::new();
    for (file, title, genre) in [
        ("01-anchor.flac", "Continuation Anchor", "Rock"),
        ("02-next.flac", "Continuation Next", "Rock"),
        ("03-jazz.flac", "Continuation Jazz", "Jazz"),
        ("04-excluded.flac", "Continuation Excluded", "Rock"),
    ] {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(file),
            title,
            "Continuation Artist",
            "Continuation Album",
            &[genre],
        );
    }
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();

    let anchor = track_id_for(
        &app,
        "Continuation Artist",
        "Continuation Album",
        "Continuation Anchor",
    );
    let next = track_id_for(
        &app,
        "Continuation Artist",
        "Continuation Album",
        "Continuation Next",
    );
    let excluded = track_id_for(
        &app,
        "Continuation Artist",
        "Continuation Album",
        "Continuation Excluded",
    );
    let response = http_post_json(
        app.port,
        &format!("/api/tracks/{anchor}/genre-continuation"),
        &serde_json::json!({
            "after_track_id": 0,
            "exclude_track_ids": [anchor, excluded],
        })
        .to_string(),
    )
    .unwrap();

    assert_eq!(response.status, 200, "{}", response.body);
    let body: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    assert_eq!(body["track"]["id"], next);
    assert_eq!(body["track"]["audio_url"], format!("/tracks/{next}/audio"));
    assert_eq!(body["matched_genres"], serde_json::json!(["rock"]));
    assert_eq!(body["after_track_id"], next);
    assert_eq!(body["wrapped"], false);
    assert_eq!(body["exhausted"], false);
}

#[tokio::test]
async fn genre_continuation_wraps_by_track_id_and_stops_when_no_playable_match_remains() {
    let fixture = TestFixture::new();
    for (file, title, genre) in [
        ("01-anchor.flac", "Wrap Anchor", "Rock"),
        ("02-unavailable.flac", "Wrap Unavailable", "Rock"),
        ("03-next.flac", "Wrap Next", "Rock"),
        ("04-last.flac", "Wrap Last", "Rock"),
        ("05-jazz.flac", "Wrap Jazz", "Jazz"),
    ] {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(file),
            title,
            "Wrap Artist",
            "Wrap Album",
            &[genre],
        );
    }
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();

    let anchor = track_id_for(&app, "Wrap Artist", "Wrap Album", "Wrap Anchor");
    let unavailable = track_id_for(&app, "Wrap Artist", "Wrap Album", "Wrap Unavailable");
    let next = track_id_for(&app, "Wrap Artist", "Wrap Album", "Wrap Next");
    let last = track_id_for(&app, "Wrap Artist", "Wrap Album", "Wrap Last");
    let pool = app_database(&fixture.data_dir).await;
    sqlx::query("UPDATE tracks SET preferred_media_file_id = NULL WHERE id = ?")
        .bind(unavailable)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;

    let path = format!("/api/tracks/{anchor}/genre-continuation");
    let wrapped = http_post_json(
        app.port,
        &path,
        &serde_json::json!({
            "after_track_id": last,
            "exclude_track_ids": [anchor, last],
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(wrapped.status, 200, "{}", wrapped.body);
    let wrapped: serde_json::Value = serde_json::from_str(&wrapped.body).unwrap();
    assert_eq!(wrapped["track"]["id"], next);
    assert_eq!(wrapped["after_track_id"], next);
    assert_eq!(wrapped["wrapped"], true);
    assert_eq!(wrapped["exhausted"], false);

    let exhausted = http_post_json(
        app.port,
        &path,
        &serde_json::json!({
            "after_track_id": last,
            "exclude_track_ids": [anchor, next, last],
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(exhausted.status, 200, "{}", exhausted.body);
    let exhausted: serde_json::Value = serde_json::from_str(&exhausted.body).unwrap();
    assert_eq!(exhausted["track"], serde_json::Value::Null);
    assert_eq!(exhausted["matched_genres"], serde_json::json!([]));
    assert_eq!(exhausted["after_track_id"], last);
    assert_eq!(exhausted["exhausted"], true);
}

#[test]
fn genre_continuation_enforces_the_rolling_window_request_contract() {
    let fixture = TestFixture::new();
    for (file, title) in [
        ("01-anchor.flac", "Window Anchor"),
        ("02-next.flac", "Window Next"),
    ] {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(file),
            title,
            "Window Artist",
            "Window Album",
            &["Rock"],
        );
    }
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();
    let anchor = track_id_for(&app, "Window Artist", "Window Album", "Window Anchor");
    let path = format!("/api/tracks/{anchor}/genre-continuation");

    let too_many = http_post_json(
        app.port,
        &path,
        &serde_json::json!({
            "after_track_id": 0,
            "exclude_track_ids": (1..=51).collect::<Vec<_>>(),
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(too_many.status, 400, "{}", too_many.body);

    let exactly_fifty = http_post_json(
        app.port,
        &path,
        &serde_json::json!({
            "after_track_id": 0,
            "exclude_track_ids": (1..=50).collect::<Vec<_>>(),
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(exactly_fifty.status, 200, "{}", exactly_fifty.body);

    let duplicate = http_post_json(
        app.port,
        &path,
        &serde_json::json!({
            "after_track_id": 0,
            "exclude_track_ids": [anchor, anchor],
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(duplicate.status, 400, "{}", duplicate.body);

    let missing = http_post_json(
        app.port,
        "/api/tracks/999999/genre-continuation",
        &serde_json::json!({ "after_track_id": 0, "exclude_track_ids": [] }).to_string(),
    )
    .unwrap();
    assert_eq!(missing.status, 404, "{}", missing.body);
}

#[test]
fn genre_continuation_maps_json_extraction_failures_to_bad_request() {
    let fixture = TestFixture::new();
    write_tagged_flac_with_genres(
        &fixture.music_dir.join("anchor.flac"),
        "JSON Anchor",
        "JSON Artist",
        "JSON Album",
        &["Rock"],
    );
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();
    let anchor = track_id_for(&app, "JSON Artist", "JSON Album", "JSON Anchor");
    let path = format!("/api/tracks/{anchor}/genre-continuation");

    for body in [
        r#"{"after_track_id":1.5,"exclude_track_ids":[]}"#,
        r#"{"after_track_id":"1","exclude_track_ids":[]}"#,
        r#"{"exclude_track_ids":[]}"#,
        r#"{"after_track_id":0,"exclude_track_ids":"bad"}"#,
        r#"{"after_track_id":0,"exclude_track_ids":[],"unknown":true}"#,
    ] {
        let response = http_post_json(app.port, &path, body).unwrap();
        assert_eq!(response.status, 400, "{body}: {}", response.body);
        let json: serde_json::Value = serde_json::from_str(&response.body).unwrap();
        assert_eq!(json["error"]["code"], "invalid_continuation_request");
    }
}

#[test]
fn genre_continuation_matches_any_shared_genre_without_duplicate_tracks() {
    let fixture = TestFixture::new();
    for (file, title, genres) in [
        ("01-anchor.flac", "Multi Anchor", vec!["Rock", "Jazz"]),
        ("02-rock.flac", "Multi Rock", vec!["Rock"]),
        ("03-jazz.flac", "Multi Jazz", vec!["Jazz"]),
        ("04-blues.flac", "Multi Blues", vec!["Blues"]),
    ] {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(file),
            title,
            "Multi Artist",
            "Multi Album",
            &genres,
        );
    }
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();
    let anchor = track_id_for(&app, "Multi Artist", "Multi Album", "Multi Anchor");
    let rock = track_id_for(&app, "Multi Artist", "Multi Album", "Multi Rock");
    let jazz = track_id_for(&app, "Multi Artist", "Multi Album", "Multi Jazz");
    let expected = [rock, jazz].into_iter().min().unwrap();
    let other = if expected == rock { jazz } else { rock };
    let path = format!("/api/tracks/{anchor}/genre-continuation");

    let first = http_post_json(
        app.port,
        &path,
        &serde_json::json!({
            "after_track_id": 0,
            "exclude_track_ids": [anchor],
        })
        .to_string(),
    )
    .unwrap();
    let first: serde_json::Value = serde_json::from_str(&first.body).unwrap();
    assert_eq!(first["track"]["id"], expected);

    let second = http_post_json(
        app.port,
        &path,
        &serde_json::json!({
            "after_track_id": expected,
            "exclude_track_ids": [anchor, expected],
        })
        .to_string(),
    )
    .unwrap();
    let second: serde_json::Value = serde_json::from_str(&second.body).unwrap();
    assert_eq!(second["track"]["id"], other);
    assert_ne!(second["track"]["id"], first["track"]["id"]);
}

#[test]
fn genre_continuation_does_not_match_unknown_genres() {
    let fixture = TestFixture::new();
    for (file, title) in [
        ("01-unknown.flac", "Unknown Anchor"),
        ("02-unknown.flac", "Unknown Other"),
    ] {
        write_tagged_flac_with_genres(
            &fixture.music_dir.join(file),
            title,
            "Unknown Artist",
            "Unknown Album",
            &["unknown"],
        );
    }
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();
    let anchor = track_id_for(&app, "Unknown Artist", "Unknown Album", "Unknown Anchor");
    let response = http_post_json(
        app.port,
        &format!("/api/tracks/{anchor}/genre-continuation"),
        &serde_json::json!({ "after_track_id": 0, "exclude_track_ids": [] }).to_string(),
    )
    .unwrap();
    assert_eq!(response.status, 200, "{}", response.body);
    let body: serde_json::Value = serde_json::from_str(&response.body).unwrap();
    assert_eq!(body["track"], serde_json::Value::Null);
    assert_eq!(body["exhausted"], true);
}
