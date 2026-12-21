use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tempfile::tempdir;

const BIN: &str = env!("CARGO_BIN_EXE_my-buddy-matt");

struct HttpResponse {
    status: u16,
    body: String,
}

struct TestApp {
    child: Option<Child>,
    port: u16,
}

impl TestApp {
    fn start(data_dir: &Path, music_dir: &Path) -> Self {
        let port = free_port();
        let child = Command::new(BIN)
            .env("DATA_DIR", data_dir)
            .env("MUSIC_DIR", music_dir)
            .env("PORT", port.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("app binary should start");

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

    fn get(&self, path: &str) -> HttpResponse {
        http_get(self.port, path).expect("HTTP request should succeed")
    }

    fn stop(mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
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
    let mut stream = TcpStream::connect_timeout(
        &format!("127.0.0.1:{port}").parse().unwrap(),
        Duration::from_secs(2),
    )?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )?;
    stream.flush()?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    let response = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = response
        .split_once("\r\n\r\n")
        .expect("HTTP response should have header separator");
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("HTTP response should have status code");

    Ok(HttpResponse {
        status,
        body: body.to_string(),
    })
}

#[test]
fn serves_empty_library_shell_and_creates_database() {
    let temp = tempdir().expect("temp dir");
    let music_dir = temp.path().join("music");
    let data_dir = temp.path().join("data");
    fs::create_dir_all(&music_dir).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    let sentinel = music_dir.join("untouched.txt");
    fs::write(&sentinel, "original contents").unwrap();

    let app = TestApp::start(&data_dir, &music_dir);

    let page = app.get("/");
    assert_eq!(page.status, 200);
    assert!(page.body.contains("Your Library is empty"));
    assert!(page.body.contains("No playable Tracks"));
    assert!(page.body.contains("id=\"player\""));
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
    assert!(data_dir.join("app.db").exists());

    let music_entries: Vec<_> = fs::read_dir(&music_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(
        music_entries,
        vec![std::ffi::OsString::from("untouched.txt")]
    );
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "original contents");

    app.stop();
}

#[test]
fn default_host_user_and_data_persist_across_restart() {
    let temp = tempdir().expect("temp dir");
    let music_dir = temp.path().join("music");
    let data_dir = temp.path().join("data");
    fs::create_dir_all(&music_dir).unwrap();
    fs::create_dir_all(&data_dir).unwrap();

    let first_app = TestApp::start(&data_dir, &music_dir);
    let first_status = first_app.get("/api/status");
    assert_eq!(first_status.status, 200);
    assert!(first_status.body.contains("\"display_name\":\"Host\""));
    assert!(first_status.body.contains("\"role\":\"host\""));
    assert!(first_status.body.contains("\"user_count\":1"));
    first_app.stop();

    assert!(data_dir.join("app.db").exists());

    let second_app = TestApp::start(&data_dir, &music_dir);
    let second_status = second_app.get("/api/status");
    assert_eq!(second_status.status, 200);
    assert_eq!(
        second_status.body, first_status.body,
        "the same default Host User should be reused after restart"
    );
    assert_eq!(second_app.get("/").status, 200);
    second_app.stop();
}

#[test]
fn starts_against_a_read_only_music_folder() {
    use std::os::unix::fs::PermissionsExt;

    let temp = tempdir().expect("temp dir");
    let music_dir = temp.path().join("music");
    let data_dir = temp.path().join("data");
    fs::create_dir_all(&music_dir).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    let sentinel = music_dir.join("song.txt");
    fs::write(&sentinel, "original contents").unwrap();
    fs::set_permissions(&sentinel, fs::Permissions::from_mode(0o444)).unwrap();
    fs::set_permissions(&music_dir, fs::Permissions::from_mode(0o555)).unwrap();

    let app = TestApp::start(&data_dir, &music_dir);
    let page = app.get("/");
    assert_eq!(page.status, 200);
    app.stop();

    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "original contents");
    let music_entries: Vec<_> = fs::read_dir(&music_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(music_entries, vec![std::ffi::OsString::from("song.txt")]);

    fs::set_permissions(&music_dir, fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(&sentinel, fs::Permissions::from_mode(0o644)).unwrap();
}
