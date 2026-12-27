use std::fs;
use std::io::{Read, Write};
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
        let deadline = Instant::now() + Duration::from_secs(15);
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

    fn get(&self, path: &str) -> HttpResponse {
        http_get(self.port, path).expect("HTTP request should succeed")
    }
}

fn release_scan_gate(gate_dir: &Path, index: usize) {
    let waiting = gate_dir.join(format!("waiting-{index}"));
    let release = gate_dir.join(format!("release-{index}"));
    let deadline = Instant::now() + Duration::from_secs(15);
    while !waiting.exists() {
        assert!(
            Instant::now() < deadline,
            "scan did not reach test gate {index}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::write(release, b"release").expect("release scan test gate");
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

fn track_audio_url_for(app: &TestApp, artist: &str, album: &str, title: &str) -> String {
    let index = app.get("/library");
    let artist_href = link_to(&index.body, artist);
    let artist_page = app.get(&artist_href);
    let album_href = link_to(&artist_page.body, album);
    let album_page = app.get(&album_href);
    let track_href = link_to(&album_page.body, title);
    let track_page = app.get(&track_href);
    track_audio_url(&track_page.body)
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
    assert!(htmx_artist_page.body.contains("<main id=\"content\">"));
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
        ("MY_BUDDY_MATT_TEST_SCAN_DELAY_MS", "400"),
        ("MY_BUDDY_MATT_TEST_SCAN_GATE_DIR", gate_dir_env.as_str()),
    ];
    // Explicit batch gates keep the scanning states stable while HTTP is tested.
    let app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &envs);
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
    let deadline = Instant::now() + Duration::from_secs(5);
    let partial_fragment = loop {
        let fragment = app.get(&fragment_href);
        if fragment.body.contains(">Artist 01</a>") {
            assert!(
                fragment.body.contains("data-scan-state=\"scanning\""),
                "scan finished before the partial state was observed"
            );
            break fragment;
        }
        assert!(
            !fragment.body.contains("data-scan-state=\"completed\""),
            "scan completed before the first batch could be observed"
        );
        assert!(Instant::now() < deadline, "partial Artist never appeared");
        std::thread::sleep(Duration::from_millis(10));
    };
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

    let requests_start = Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            let port = app.port;
            scope.spawn(move || {
                for _ in 0..3 {
                    let response =
                        http_get(port, "/library").expect("concurrent request should succeed");
                    assert_eq!(response.status, 200);
                }
            });
        }
    });
    assert!(
        requests_start.elapsed() < Duration::from_secs(2),
        "concurrent requests should stay responsive during scanning"
    );

    release_scan_gate(&gate_dir, 1);
    let updated_fragment = loop {
        let fragment = app.get(&fragment_href);
        if fragment.body.contains(">Artist 03</a>") {
            assert!(
                fragment.body.contains("data-scan-state=\"scanning\""),
                "scan finished before the progress update was observed"
            );
            break fragment;
        }
        assert!(
            !fragment.body.contains("data-scan-state=\"completed\""),
            "scan completed before a progress update was observed"
        );
        assert!(Instant::now() < deadline, "fragment never advanced");
        std::thread::sleep(Duration::from_millis(10));
    };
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

#[test]
fn records_play_events_and_marks_full_listen_at_threshold() {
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
    let track_id = audio_url
        .strip_prefix("/tracks/")
        .and_then(|rest| rest.split('/').next())
        .expect("audio URL should contain a Track ID")
        .parse::<i64>()
        .unwrap();

    let empty = app.get("/api/play-events");
    assert_eq!(empty.status, 200);
    assert_eq!(empty.body, "[]");

    let post_event = |event_type: &str, position_ms: i64| {
        let body = format!(
            r#"{{"track_id":{track_id},"event_type":"{event_type}","position_ms":{position_ms},"duration_ms":500}}"#
        );
        http_post_json(app.port, "/api/play-events", &body).unwrap()
    };

    let mut responses = Vec::new();
    for (event_type, position_ms) in [
        ("started", 0),
        ("progress", 100),
        ("skipped", 100),
        ("started", 0),
        ("progress", 250),
        ("progress", 300),
        ("completed", 500),
    ] {
        let response = post_event(event_type, position_ms);
        assert_eq!(
            response.status, 201,
            "event {event_type} should be accepted"
        );
        let event: serde_json::Value = serde_json::from_str(&response.body).unwrap();
        assert!(!event["timestamp"].as_str().unwrap().is_empty());
        assert!(event["duration_ms"].as_i64().unwrap() > 0);
        responses.push(event);
    }

    assert_eq!(responses[0]["full_listen"].as_bool(), Some(false));
    assert_eq!(responses[1]["full_listen"].as_bool(), Some(false));
    assert_eq!(responses[4]["full_listen"].as_bool(), Some(true));
    assert_eq!(responses[5]["full_listen"].as_bool(), Some(false));

    let response = app.get("/api/play-events");
    assert_eq!(response.status, 200);
    let events: Vec<serde_json::Value> = serde_json::from_str(&response.body).unwrap();
    assert_eq!(events.len(), 7);
    assert!(events.iter().all(|event| {
        event["user"]["display_name"].as_str() == Some("Host")
            && event["track"]["id"].as_i64() == Some(track_id)
            && !event["timestamp"].as_str().unwrap().is_empty()
    }));
    assert!(events.iter().any(|event| {
        event["event_type"].as_str() == Some("skipped")
            && event["position_ms"].as_i64() == Some(100)
    }));
    assert!(events.iter().any(|event| {
        event["event_type"].as_str() == Some("progress")
            && event["position_ms"].as_i64() == Some(100)
            && event["full_listen"].as_bool() == Some(false)
    }));
    assert_eq!(
        events
            .iter()
            .filter(|event| event["full_listen"].as_bool() == Some(true))
            .count(),
        1
    );
}

#[test]
fn manual_rescan_reconciles_library_and_retains_play_events() {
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
    let event_body = format!(
        r#"{{"track_id":{old_track_id},"event_type":"started","position_ms":0,"duration_ms":500}}"#
    );
    let event_response = http_post_json(app.port, "/api/play-events", &event_body).unwrap();
    assert_eq!(event_response.status, 201);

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

    let events_response = app.get("/api/play-events");
    let events: Vec<serde_json::Value> = serde_json::from_str(&events_response.body).unwrap();
    assert!(events.iter().any(|event| {
        event["track_id"].as_i64() == Some(old_track_id)
            && event["track"]["path"].as_str() == Some("b.flac")
    }));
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
    app.wait_until_scan_completed();

    let page = app.get("/");
    assert_eq!(page.status, 200);
    assert!(page.body.contains("for=\"player-volume\">Volume</label>"));
    assert!(page.body.contains(
        "id=\"player-volume\" type=\"range\" min=\"0\" max=\"100\" value=\"100\" step=\"1\""
    ));
    assert!(
        page.body
            .contains("id=\"player-volume-value\" for=\"player-volume\"")
    );
    assert!(page.body.contains(">100%</output>"));
    assert!(
        page.body.contains(
            "id=\"player-mute\" type=\"button\" aria-pressed=\"false\" aria-label=\"Mute\""
        )
    );
    assert!(page.body.contains(">Mute</button>"));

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
async fn upgrades_0004_with_legacy_history_isolated_from_reused_track_ids() {
    let fixture = TestFixture::new();
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(fixture.data_dir.join("app.db"))
        .create_if_missing(true)
        .foreign_keys(true);
    let legacy_pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();

    let migration_dir = fixture._temp.path().join("migrations-0004");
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
    ] {
        fs::write(migration_dir.join(filename), sql).unwrap();
    }
    sqlx::migrate::Migrator::new(migration_dir.as_path())
        .await
        .unwrap()
        .run(&legacy_pool)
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
          id, path, file_size, modified_ns, title, album_id, duration_ms
        ) VALUES (1, 'old.flac', 1, 1, 'Legacy Title', 20, 1000);
        INSERT INTO track_artists (track_id, artist_id, position) VALUES (1, 10, 0);
        INSERT INTO scan_status (id, state, started_at, finished_at)
          VALUES (1, 'completed', '2024-01-01T00:00:00Z', '2024-01-01T00:00:00Z');
        INSERT INTO play_events (
          id, user_id, track_id, track_title, track_path, event_type,
          recorded_at, position_ms, duration_ms, full_listen
        ) VALUES
          (101, 7, 1, 'Legacy Title', 'old.flac', 'progress',
           '2024-01-02T00:00:00Z', 600, 1000, 1),
          (102, 7, 1, 'Legacy Title', 'old.flac', 'started',
           '2024-01-03T00:00:00Z', 0, 1000, 0);
        "#,
    )
    .execute(&legacy_pool)
    .await
    .unwrap();
    legacy_pool.close().await;

    // The upgraded Library starts empty and is rebuilt only by the normal scan.
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();
    let empty_index = app.get("/library");
    assert!(empty_index.body.contains("Your Library is empty"));
    assert!(empty_index.body.contains("0 Tracks indexed"));
    assert!(empty_index.body.contains("0 Media Files indexed"));

    let pool = app_database(&fixture.data_dir).await;
    let legacy_rows = sqlx::query_as::<_, (i64, i64, i64, i64)>(
        "SELECT id, track_id, legacy_track_id, is_legacy FROM play_events ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(legacy_rows, vec![(101, 1, 1, 1), (102, 1, 1, 1)]);

    let api_events: Vec<serde_json::Value> =
        serde_json::from_str(&app.get("/api/play-events").body).unwrap();
    assert_eq!(api_events.len(), 2);
    assert!(api_events.iter().all(|event| {
        event["track_id"].is_null()
            && event["track"]["id"].is_null()
            && event["legacy_track_id"].as_i64() == Some(1)
            && event["track"]["title"].as_str() == Some("Legacy Title")
            && event["track"]["path"].as_str() == Some("old.flac")
    }));
    assert_eq!(api_events[0]["full_listen"].as_bool(), Some(true));
    assert_eq!(api_events[1]["full_listen"].as_bool(), Some(false));

    write_tagged_flac(
        &fixture.music_dir.join("new.flac"),
        "New Title",
        &["New Artist"],
        Some("New Album"),
        None,
        Some(1),
        Some(1),
        Some(2024),
        Some("Rock"),
    );
    let snapshot_before = music_snapshot(&fixture.music_dir);
    let response = http_request(app.port, "POST", "/rescan", &[], None).unwrap();
    assert_eq!(response.status, 303);
    app.wait_until_scan_completed();

    let audio_url = track_audio_url_for(&app, "New Artist", "New Album", "New Title");
    let current_track_id = track_id_from_audio_url(&audio_url);
    assert_eq!(
        current_track_id, 1,
        "the fixture must exercise reuse of the legacy numeric Track ID"
    );

    // A legacy Full Listen for numeric ID 1 must not suppress this new Track's
    // first Full Listen, nor may the old API rows become attached to it.
    let new_event_body = format!(
        r#"{{"track_id":{current_track_id},"event_type":"progress","position_ms":1000000,"duration_ms":500}}"#
    );
    let new_event_response = http_post_json(app.port, "/api/play-events", &new_event_body).unwrap();
    assert_eq!(new_event_response.status, 201);
    let new_event: serde_json::Value = serde_json::from_str(&new_event_response.body).unwrap();
    assert_eq!(new_event["track_id"].as_i64(), Some(current_track_id));
    assert!(new_event["legacy_track_id"].is_null());
    assert_eq!(new_event["full_listen"].as_bool(), Some(true));

    let api_events: Vec<serde_json::Value> =
        serde_json::from_str(&app.get("/api/play-events").body).unwrap();
    assert_eq!(api_events.len(), 3);
    assert!(
        api_events
            .iter()
            .filter(|event| event["id"].as_i64() <= Some(102))
            .all(|event| event["track_id"].is_null()
                && event["track"]["id"].is_null()
                && event["legacy_track_id"].as_i64() == Some(1))
    );
    assert_eq!(
        api_events
            .iter()
            .filter(|event| event["full_listen"].as_bool() == Some(true))
            .count(),
        2
    );
    let current_rows = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM play_events WHERE is_legacy = 0 AND track_id = ?",
    )
    .bind(current_track_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(current_rows, 1);
    pool.close().await;

    assert_eq!(music_snapshot(&fixture.music_dir), snapshot_before);
}

// ---------------------------------------------------------------------------
// Mix / Enrichment integration tests
// ---------------------------------------------------------------------------

fn mix_card_section<'a>(body: &'a str, kind: &str) -> &'a str {
    let marker = format!("data-mix-kind=\"{kind}\"");
    let start = body
        .find(&marker)
        .unwrap_or_else(|| panic!("mix card {kind:?} not found in page"));
    let end = body[start..]
        .find("</section>")
        .expect("mix card should have a closing tag")
        + start;
    &body[start..end]
}

fn mix_track_ids(body: &str, kind: &str) -> Vec<i64> {
    let section = mix_card_section(body, kind);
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

/// Insert a Play Event with a controlled `recorded_at` timestamp directly into
/// the database. The Mix eligibility SQL recomputes Full Listens from
/// `position_ms * 2 >= duration_ms`; the `full_listen` column is left at 0 so
/// the single-Full-Listen unique index does not constrain fixture setup.
#[allow(clippy::too_many_arguments)]
async fn insert_play_event_at(
    pool: &sqlx::SqlitePool,
    user_id: i64,
    track_id: i64,
    track_title: &str,
    track_path: &str,
    event_type: &str,
    recorded_at: &str,
    position_ms: i64,
    duration_ms: i64,
) {
    sqlx::query(
        "INSERT INTO play_events \
         (user_id, track_id, legacy_track_id, track_title, track_path, event_type, \
          recorded_at, position_ms, duration_ms, full_listen, is_legacy, mix_id) \
         VALUES (?, ?, NULL, ?, ?, ?, ?, ?, ?, 0, 0, NULL)",
    )
    .bind(user_id)
    .bind(track_id)
    .bind(track_title)
    .bind(track_path)
    .bind(event_type)
    .bind(recorded_at)
    .bind(position_ms)
    .bind(duration_ms)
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
    app.wait_until_scan_completed();

    let page = app.get("/mixes");
    assert_eq!(page.status, 200);
    for kind in ["popular_30", "popular_90", "deep_cuts", "discovery"] {
        assert!(
            page.body.contains(&format!("data-mix-kind=\"{kind}\"")),
            "page should render the {kind} Mix card"
        );
    }

    // No listening history yet: Popular/Deep Cuts have zero eligible tracks
    // but are filled with available tracks to reach MIX_SIZE. Discovery has
    // both tracks as eligible. All four mixes show both tracks.
    for kind in ["popular_30", "popular_90", "deep_cuts", "discovery"] {
        let ids = mix_track_ids(&page.body, kind);
        assert_eq!(
            ids.len(),
            2,
            "{kind} should show both tracks (eligible + fill)"
        );
    }
    let discovery_ids = mix_track_ids(&page.body, "discovery");
    assert_eq!(
        discovery_ids.len(),
        2,
        "both Tracks should be Discovery-eligible"
    );

    // Every playable candidate button carries its identity and generation key.
    assert_play_triggers_expose_identity(&page.body);
    assert!(page.body.contains("data-track-artists=\"Alpha Artist\""));
    assert!(page.body.contains("data-track-album=\"Alpha Album\""));
    assert!(page.body.contains("data-track-artists=\"Beta Artist\""));
    assert!(page.body.contains("data-track-album=\"Beta Album\""));
    let generation_key = mix_generation_key(&page.body, "discovery");
    assert!(!generation_key.is_empty());
    assert!(page.body.contains("Candidate only · not saved"));

    // Viewing candidates must not persist anything.
    let pool = app_database(&fixture.data_dir).await;
    for table in ["mixes", "mix_tracks", "play_events", "track_enrichment"] {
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

    let recent = app.get("/recent");
    assert_eq!(recent.status, 200);
    assert!(recent.body.contains("No Recent Plays yet"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mix_save_on_started_play_is_idempotent_and_recent_plays_link_the_mix() {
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
    app.wait_until_scan_completed();

    let page = app.get("/mixes");
    assert_eq!(page.status, 200);
    let generation_key = mix_generation_key(&page.body, "discovery");
    let discovery_ids = mix_track_ids(&page.body, "discovery");
    assert_eq!(discovery_ids.len(), 2);
    let track_id = discovery_ids[0];

    let pool = app_database(&fixture.data_dir).await;

    // A `progress` event with an unsaved candidate generation key must neither
    // save the Mix nor associate the event.
    let early_progress_body = format!(
        r#"{{"track_id":{track_id},"event_type":"progress","position_ms":100,"duration_ms":1000,"mix_generation_key":"{generation_key}"}}"#
    );
    let early_progress =
        http_post_json(app.port, "/api/play-events", &early_progress_body).unwrap();
    assert_eq!(early_progress.status, 201);
    let early_event: serde_json::Value = serde_json::from_str(&early_progress.body).unwrap();
    assert!(
        early_event["mix_id"].is_null(),
        "progress on an unsaved candidate must not associate"
    );
    let mix_count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mixes")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(mix_count, 0, "progress must not save the candidate");

    // First `started` with the candidate generation key saves the Mix.
    let first_body = format!(
        r#"{{"track_id":{track_id},"event_type":"started","position_ms":0,"duration_ms":1000,"mix_generation_key":"{generation_key}"}}"#
    );
    let first = http_post_json(app.port, "/api/play-events", &first_body).unwrap();
    assert_eq!(
        first.status, 201,
        "first started should be accepted: {}",
        first.body
    );
    let first_event: serde_json::Value = serde_json::from_str(&first.body).unwrap();
    let mix_id = first_event["mix_id"]
        .as_i64()
        .expect("response should carry mix_id");

    let mix_count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mixes")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(mix_count, 1);
    let mix_track_count =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mix_tracks WHERE mix_id = ?")
            .bind(mix_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        mix_track_count, 2,
        "the saved snapshot should contain both candidate Tracks"
    );
    let event_mix_id = sqlx::query_scalar::<_, Option<i64>>(
        "SELECT mix_id FROM play_events WHERE track_id = ? AND event_type = 'started' ORDER BY id LIMIT 1",
    )
    .bind(track_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(event_mix_id, Some(mix_id));

    // Replaying `started` with the same generation key reuses the saved Mix.
    let second = http_post_json(app.port, "/api/play-events", &first_body).unwrap();
    assert_eq!(second.status, 201);
    let second_event: serde_json::Value = serde_json::from_str(&second.body).unwrap();
    assert_eq!(second_event["mix_id"].as_i64(), Some(mix_id));
    let mix_count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mixes")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(mix_count, 1, "replay must not duplicate the saved Mix");
    let play_event_count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM play_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        play_event_count, 3,
        "early progress + two started replays are three distinct Play Events"
    );

    // Once the Mix is saved, the generation key is a durable reference:
    // a `progress` event carrying it associates with the saved Mix.
    let progress_body = format!(
        r#"{{"track_id":{track_id},"event_type":"progress","position_ms":100,"duration_ms":1000,"mix_generation_key":"{generation_key}"}}"#
    );
    let progress = http_post_json(app.port, "/api/play-events", &progress_body).unwrap();
    assert_eq!(progress.status, 201);
    let progress_event: serde_json::Value = serde_json::from_str(&progress.body).unwrap();
    assert_eq!(
        progress_event["mix_id"].as_i64(),
        Some(mix_id),
        "a saved generation key should associate subsequent events"
    );

    // A `progress` event carrying the saved mix_id does associate.
    let linked_body = format!(
        r#"{{"track_id":{track_id},"event_type":"progress","position_ms":600,"duration_ms":1000,"mix_id":{mix_id}}}"#
    );
    let linked = http_post_json(app.port, "/api/play-events", &linked_body).unwrap();
    assert_eq!(linked.status, 201);
    let linked_event: serde_json::Value = serde_json::from_str(&linked.body).unwrap();
    assert_eq!(linked_event["mix_id"].as_i64(), Some(mix_id));

    // A mix_id for a Track not in the Mix is rejected.
    let other_track_id = discovery_ids[1];
    let bad_body = format!(
        r#"{{"track_id":{other_track_id},"event_type":"progress","position_ms":0,"duration_ms":1000,"mix_id":999999}}"#
    );
    let bad = http_post_json(app.port, "/api/play-events", &bad_body).unwrap();
    assert_eq!(bad.status, 400);

    pool.close().await;

    // Saved Mix detail renders the immutable snapshot.
    let detail = app.get(&format!("/mixes/{mix_id}"));
    assert_eq!(detail.status, 200);
    assert!(detail.body.contains(&format!("Saved Mix #{mix_id}")));
    assert!(detail.body.contains("immutable snapshot"));
    assert!(detail.body.contains(&generation_key));
    assert!(detail.body.contains("Alpha Song"));
    assert!(detail.body.contains("Beta Song"));
    assert!(detail.body.contains(&format!("data-mix-id=\"{mix_id}\"")));
    assert_play_triggers_expose_identity(&detail.body);
    assert!(detail.body.contains("data-track-artists=\"Alpha Artist\""));
    assert!(detail.body.contains("data-track-album=\"Alpha Album\""));
    assert!(detail.body.contains("data-track-artists=\"Beta Artist\""));
    assert!(detail.body.contains("data-track-album=\"Beta Album\""));

    // Recent Plays shows the events with the Mix link.
    let recent = app.get("/recent");
    assert_eq!(recent.status, 200);
    assert!(recent.body.contains("Alpha Song") || recent.body.contains("Beta Song"));
    assert!(recent.body.contains(&format!("/mixes/{mix_id}")));

    // The Mixes page now marks the candidate as saved.
    let page_after = app.get("/mixes");
    assert!(page_after.body.contains(&format!("Saved Mix #{mix_id}")));

    assert_eq!(app.get("/mixes/999999").status, 404);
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
    app.wait_until_scan_completed();

    let pool = app_database(&fixture.data_dir).await;
    let user_id = host_user_id(&pool).await;

    let recent_id = track_id_by_title(&pool, "Recent Hit").await;
    let mid_id = track_id_by_title(&pool, "Mid Hit").await;
    let old_id = track_id_by_title(&pool, "Old Favorite").await;
    let fresh_id = track_id_by_title(&pool, "Fresh Track").await;

    // Full Listen 10 days ago: inside both the 30-day and 90-day windows.
    insert_play_event_at(
        &pool,
        user_id,
        recent_id,
        "Recent Hit",
        "recent.flac",
        "completed",
        &rfc3339_days_ago(10),
        600,
        1000,
    )
    .await;
    // Full Listen 60 days ago: inside 90 days but outside 30 days.
    insert_play_event_at(
        &pool,
        user_id,
        mid_id,
        "Mid Hit",
        "mid.flac",
        "completed",
        &rfc3339_days_ago(60),
        600,
        1000,
    )
    .await;
    // Full Listen 120 days ago: outside 90 days, so Deep Cuts only.
    insert_play_event_at(
        &pool,
        user_id,
        old_id,
        "Old Favorite",
        "old.flac",
        "completed",
        &rfc3339_days_ago(120),
        600,
        1000,
    )
    .await;
    // Fresh Track: only a short start (below 50%), so still Discovery-eligible.
    insert_play_event_at(
        &pool,
        user_id,
        fresh_id,
        "Fresh Track",
        "fresh.flac",
        "started",
        &rfc3339_days_ago(1),
        100,
        1000,
    )
    .await;
    pool.close().await;

    // First /mixes call after fixture setup; the candidate cache is cold.
    let page = app.get("/mixes");
    assert_eq!(page.status, 200);

    // With fill behaviour, every mix contains all 4 library tracks:
    // eligible tracks ranked first, then fill tracks appended.
    // Verify eligible tracks appear in the correct leading positions.

    let popular_30 = mix_track_ids(&page.body, "popular_30");
    assert_eq!(popular_30.len(), 4, "filled to all available tracks");
    assert_eq!(
        popular_30[0], recent_id,
        "10-day-old Full Listen ranks first in Popular 30"
    );

    let popular_90 = mix_track_ids(&page.body, "popular_90");
    assert_eq!(popular_90.len(), 4, "filled to all available tracks");
    assert!(
        popular_90[..2].contains(&recent_id) && popular_90[..2].contains(&mid_id),
        "both 10-day and 60-day Full Listens rank in the top 2 for Popular 90"
    );

    let deep_cuts = mix_track_ids(&page.body, "deep_cuts");
    assert_eq!(deep_cuts.len(), 4, "filled to all available tracks");
    assert_eq!(
        deep_cuts[0], old_id,
        "120-day-old Full Listen ranks first in Deep Cuts"
    );

    let discovery = mix_track_ids(&page.body, "discovery");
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
    app.wait_until_scan_completed();

    let pool = app_database(&fixture.data_dir).await;
    let user_id = host_user_id(&pool).await;
    let heard_id = track_id_by_title(&pool, "Track 0").await;

    // Only Track 0 gets a Full Listen (10 days ago).
    insert_play_event_at(
        &pool,
        user_id,
        heard_id,
        "Track 0",
        "track0.flac",
        "completed",
        &rfc3339_days_ago(10),
        600,
        1000,
    )
    .await;
    pool.close().await;

    let page = app.get("/mixes");
    assert_eq!(page.status, 200);

    // Popular 30 has only 1 eligible track but MIX_SIZE=4, so it fills
    // with 3 more available tracks.
    let popular_30 = mix_track_ids(&page.body, "popular_30");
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
    let discovery = mix_track_ids(&page.body, "discovery");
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
    app.wait_until_scan_completed();

    let with_genre = app.get("/mixes");
    assert_eq!(with_genre.status, 200);
    assert!(with_genre.body.contains("Compare without genre"));
    assert!(!mix_track_ids(&with_genre.body, "discovery").is_empty());

    let without_genre = app.get("/mixes?genre=off");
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

    let pool = app_database(&fixture.data_dir).await;
    let track_id = track_id_by_title(&pool, "Same Song").await;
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
    let sidecar = build_valid_sidecar(&actual_sha);

    // Valid import against the preferred Media File succeeds.
    let import_body = serde_json::json!({
        "media_file_id": preferred_id,
        "sidecar": sidecar,
    });
    let ok = http_post_json(app.port, "/api/enrichment/import", &import_body.to_string()).unwrap();
    assert_eq!(ok.status, 201, "valid import should succeed: {}", ok.body);
    let summary: serde_json::Value = serde_json::from_str(&ok.body).unwrap();
    assert_eq!(summary["track_id"].as_i64(), Some(track_id));
    assert_eq!(summary["genre_count"].as_i64(), Some(87));
    assert_eq!(summary["source_sha256"].as_str(), Some(actual_sha.as_str()));
    assert_eq!(summary["analyzer_version"].as_str(), Some("2.1-beta6-test"));

    // The row is readable back with sonic descriptors and provenance.
    let stored = sqlx::query_as::<_, (String, String, Option<f64>, Option<String>, String)>(
        "SELECT analyzer_name, analyzer_version, bpm, musical_key, source_sha256 \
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

    // Failed imports did not create additional rows.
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
    app.wait_until_scan_completed();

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

    // The Mix candidate shows sonic descriptors from the enrichment.
    let page = app.get("/mixes");
    assert_eq!(page.status, 200);
    let discovery_section = mix_card_section(&page.body, "discovery");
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
    let page_after = app.get("/mixes");
    assert_eq!(page_after.status, 200);
    let discovery_after = mix_card_section(&page_after.body, "discovery");
    assert!(
        !discovery_after.contains("120.0 BPM"),
        "candidate must not show enrichment from a non-preferred source"
    );
    assert!(
        discovery_after.contains("BPM: Unknown")
            || discovery_after.contains("BPM: Unknown".to_string().as_str()),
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
        "Recent Plays",
        "Daily Mixes",
        "Random Artists",
        "id=\"sidebar\"",
        "id=\"nav-toggle\"",
        "href=\"/library\"",
        "href=\"/artists\"",
        "href=\"/albums\"",
        "id=\"player-thumbnail\"",
    ] {
        assert!(
            dashboard.body.contains(expected),
            "dashboard should contain {expected:?}"
        );
    }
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
    }
    assert!(!dashboard.body.contains("Your Library is empty"));
    assert!(dashboard.body.contains("No Recent Plays yet."));
    assert!(dashboard.body.contains("No Artists in your Library yet."));
    assert_eq!(
        count_occurrences(&dashboard.body, "class=\"artist-card\""),
        0
    );

    for path in ["/", "/artists", "/albums"] {
        let fragment = http_get_hx(app.port, path).unwrap();
        assert_eq!(fragment.status, 200, "HTMX route {path}");
        assert!(fragment.body.contains("<main id=\"content\">"));
        assert!(!fragment.body.contains("<!doctype html>"));
        assert!(!fragment.body.contains("id=\"sidebar\""));
    }

    let library = app.get("/library");
    assert_eq!(library.status, 200);
    assert!(library.body.contains("Your Library is empty"));
    assert_eq!(app.get("/artists").status, 200);
    assert_eq!(app.get("/albums").status, 200);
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
    app.wait_until_scan_completed();

    let first_dashboard = app.get("/");
    let second_dashboard = app.get("/");
    assert_eq!(first_dashboard.status, 200);
    assert_eq!(
        first_dashboard.body, second_dashboard.body,
        "daily artist selection should be stable across requests"
    );
    let random_count = count_occurrences(&first_dashboard.body, "class=\"artist-card\"");
    assert!((6..=8).contains(&random_count));

    let artists = app.get("/artists");
    assert_eq!(artists.status, 200);
    assert!(artists.body.contains("id=\"artist-search\""));
    assert!(artists.body.contains("for=\"artist-search\""));
    assert_eq!(count_occurrences(&artists.body, "class=\"artist-card\""), 9);
    assert!(artists.body.contains("<svg"));
    assert!(
        artists
            .body
            .contains("aria-hidden=\"true\" focusable=\"false\"")
    );
    assert!(artists.body.contains(">A0</text>"));

    let artists_fragment = http_get_hx(app.port, "/artists").unwrap();
    assert_eq!(artists_fragment.status, 200);
    assert!(artists_fragment.body.contains("<main id=\"content\">"));
    assert!(!artists_fragment.body.contains("<!doctype html>"));
    assert!(!artists_fragment.body.contains("id=\"sidebar\""));
    assert_eq!(
        count_occurrences(&artists_fragment.body, "class=\"artist-card\""),
        9
    );

    // Issue #12 requires an Albums destination but explicitly defers album
    // grid thumbnails and does not request album-grid search.
    let albums = app.get("/albums");
    assert_eq!(albums.status, 200);
    assert_eq!(count_occurrences(&albums.body, "class=\"list-meta\""), 9);
    assert!(!albums.body.contains("album-card"));
    assert!(!albums.body.contains("id=\"album-search\""));
    assert!(!albums.body.contains("<svg"));

    let library = app.get("/library");
    let artist_href = link_to(&library.body, "Artist 0");
    let artist_page = app.get(&artist_href);
    assert!(artist_page.body.contains("artist-header-image"));
    assert!(artist_page.body.contains("<svg"));

    let album_href = link_to(&artist_page.body, "Album 0");
    let album_page = app.get(&album_href);
    assert!(album_page.body.contains("album-header-image"));
    assert!(album_page.body.contains("data-album-placeholder=\"&lt;svg"));

    let track_href = link_to(&album_page.body, "Track 0");
    let track_page = app.get(&track_href);
    assert!(track_page.body.contains("data-album-placeholder=\"&lt;svg"));

    let mixes = app.get("/mixes");
    assert!(mixes.body.contains("data-album-placeholder=\"&lt;svg"));

    let javascript = app.get("/static/app.js");
    assert!(javascript.body.contains("data-album-placeholder"));
    assert!(
        !javascript.body.contains("function placeholderHash"),
        "the browser should consume server SVG rather than duplicate Unicode logic"
    );
}

#[test]
fn dashboard_recent_preview_is_limited_to_five_plays() {
    let fixture = TestFixture::new();
    write_tagged_flac(
        &fixture.music_dir.join("track.flac"),
        "Track",
        &["Artist"],
        Some("Album"),
        None,
        Some(1),
        Some(1),
        Some(2024),
        Some("Test"),
    );
    let app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    app.wait_until_scan_completed();

    let audio_url = track_audio_url_for(&app, "Artist", "Album", "Track");
    let track_id = track_id_from_audio_url(&audio_url);
    for _ in 0..7 {
        let body = format!(
            "{{\"track_id\":{track_id},\"event_type\":\"started\",\"position_ms\":0,\"duration_ms\":1000}}"
        );
        let response = http_post_json(app.port, "/api/play-events", &body).unwrap();
        assert_eq!(response.status, 201, "{}", response.body);
    }

    let dashboard = app.get("/");
    assert_eq!(dashboard.status, 200);
    assert_eq!(count_occurrences(&dashboard.body, "data-play-id="), 5);
    assert!(dashboard.body.contains("href=\"/recent\""));

    let recent = app.get("/recent");
    assert_eq!(count_occurrences(&recent.body, "data-play-id="), 7);

    let fragment = http_get_hx(app.port, "/").unwrap();
    assert_eq!(fragment.status, 200);
    assert_eq!(count_occurrences(&fragment.body, "data-play-id="), 5);
    assert!(!fragment.body.contains("id=\"sidebar\""));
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
    assert!(
        dashboard
            .body
            .contains("aria-valuetext=\"No Track selected\"")
    );
    assert!(dashboard.body.contains("Idle — no Track selected"));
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
    assert_eq!(
        count_occurrences(&album_page.body, "<footer id=\"player\""),
        1
    );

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
