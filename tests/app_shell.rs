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
            if let Ok(response) = http_get(self.port, "/healthz") {
                if response.status == 200 {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("app did not become ready on port {}", self.port);
    }

    fn wait_until_scan_state(&self, state: &str) {
        let deadline = Instant::now() + Duration::from_secs(15);
        let marker = format!("data-scan-state=\"{state}\"");
        while Instant::now() < deadline {
            if let Ok(response) = http_get(self.port, "/library/fragment") {
                if response.status == 200 && response.body.contains(&marker) {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let last = http_get(self.port, "/").map(|r| r.body).unwrap_or_default();
        panic!("scan did not reach state {state:?}; last page:\n{last}");
    }

    fn wait_until_scan_completed(&self) {
        self.wait_until_scan_state("completed");
    }

    fn get(&self, path: &str) -> HttpResponse {
        http_get(self.port, path).expect("HTTP request should succeed")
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

    let page = app.get("/");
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
    assert_eq!(second_app.get("/").status, 200);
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
        let page = app.get("/");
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
    let index = app.get("/");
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

fn count_occurrences(body: &str, needle: &str) -> usize {
    body.match_indices(needle).count()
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

    let index = app.get("/");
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
    assert!(
        count_occurrences(&nested_album_page.body, ">Title flac</a>") >= 2,
        "nested Media Files should be indexed as well"
    );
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

        let index = app.get("/");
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
    let second_index = second_app.get("/");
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

    let envs = [
        ("MY_BUDDY_MATT_TEST_SCAN_BATCH_SIZE", "2"),
        ("MY_BUDDY_MATT_TEST_SCAN_DELAY_MS", "400"),
    ];
    let startup = Instant::now();
    let app = TestApp::start_with_env(&fixture.data_dir, &fixture.music_dir, &envs);
    assert!(
        startup.elapsed() < Duration::from_secs(2),
        "HTTP server should start before the background scan finishes"
    );
    assert_eq!(app.get("/healthz").status, 200);

    let first_page = app.get("/");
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

    let partial_page = app.get("/");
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
                    let response = http_get(port, "/").expect("concurrent request should succeed");
                    assert_eq!(response.status, 200);
                }
            });
        }
    });
    assert!(
        requests_start.elapsed() < Duration::from_secs(2),
        "concurrent requests should stay responsive during scanning"
    );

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

    let completed_page = app.get("/");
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
    let first_index = first_app.get("/");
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

    let rescan_page = second_app.get("/");
    assert_eq!(rescan_page.status, 200);
    assert!(rescan_page.body.contains("data-scan-state=\"scanning\""));
    assert!(rescan_page.body.contains(">Keep Artist</a>"));

    let old_artist_href = link_to(&rescan_page.body, "Old Artist");
    let old_artist_page = second_app.get(&old_artist_href);
    assert_eq!(old_artist_page.status, 200);
    assert!(old_artist_page.body.contains("Old Album"));

    second_app.wait_until_scan_completed();
    let final_index = second_app.get("/");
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
    let first_index = first_app.get("/");
    assert_eq!(first_index.status, 200);
    assert!(first_index.body.contains("2 Media Files discovered"));
    assert!(first_index.body.contains("1 added"));
    assert!(first_index.body.contains("1 skipped"));
    assert!(first_index.body.contains("corrupt.mp3"));
    drop(first_app);

    copy_fixture(&fixture.music_dir, "track.mp3", "corrupt.mp3");
    let second_app = TestApp::start(&fixture.data_dir, &fixture.music_dir);
    second_app.wait_until_scan_completed();
    let second_index = second_app.get("/");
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

    let page = app.get("/");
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

    let index = app.get("/");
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

    let index = app.get("/");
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

    let index = app.get("/");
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
    let initial_index = app.get("/");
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
    assert_eq!(response.header("location"), Some("/"));
    app.wait_until_scan_completed();

    let final_index = app.get("/");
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
        404,
        "the removed Track should no longer be browsable"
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
    assert!(page.body.contains("id=\"player-volume-value\""));
    assert!(page.body.contains(">100%</output>"));
    assert!(
        page.body
            .contains("id=\"player-mute\" type=\"button\" aria-pressed=\"false\"")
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
    assert_eq!(app.get("/static/app.js").status, 200);
}
