#!/usr/bin/env python3
"""Exercise Artist search and Daily Artists in headless Firefox.

Uses the real application binary, temporary fixture-derived Ogg files, and the
WebDriver REST API directly. No Python or npm packages are required.
"""

import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
from http.client import HTTPConnection

ROOT = Path(__file__).resolve().parent.parent
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))
ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf"
TAB = "\ue004"
ENTER = "\ue007"
BACKSPACE = "\ue003"
CONTROL = "\ue009"
ARTISTS = [
    "Alpha Artist",
    "Alphabet Soup",
    "Beta Artist",
    "Gamma Waves",
    "Delta Strings",
    "Epsilon Echo",
    "Zeta Zone",
    "Eta Heat",
    "Theta Theory",
    "Iota Island",
]


def free_port():
    import socket

    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def request_json(url, method="GET", body=None, timeout=30):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(
        url,
        data=data,
        method=method,
        headers={"Content-Type": "application/json"},
    )
    try:
        with OPENER.open(request, timeout=timeout) as response:
            payload = json.load(response)
    except urllib.error.HTTPError as error:
        raise RuntimeError(f"{method} {url}: {error.read().decode()}") from error
    if isinstance(payload.get("value"), dict) and payload["value"].get("error"):
        raise RuntimeError(f"{method} {url}: {payload['value']}")
    return payload.get("value")


def http_ok(url):
    try:
        with OPENER.open(url, timeout=1) as response:
            return 200 <= response.status < 400
    except Exception:
        return False


def wait_until(predicate, message, timeout=15):
    deadline = time.monotonic() + timeout
    last_error = None
    while time.monotonic() < deadline:
        try:
            value = predicate()
            if value:
                return value
        except Exception as error:
            last_error = error
        time.sleep(0.1)
    suffix = f"; last error: {last_error}" if last_error else ""
    raise AssertionError(f"timed out waiting for {message}{suffix}")


def make_track(ffmpeg, fixture, destination, artist, index):
    subprocess.run(
        [
            ffmpeg,
            "-v",
            "error",
            "-y",
            "-i",
            str(fixture),
            "-map_metadata",
            "-1",
            "-c:a",
            "copy",
            "-metadata",
            f"title=Track {index}",
            "-metadata",
            f"artist={artist}",
            "-metadata",
            f"album=Album {index}",
            "-metadata",
            f"album_artist={artist}",
            "-metadata",
            f"track={index}",
            str(destination),
        ],
        cwd=ROOT,
        check=True,
    )


def database_schema(data_dir):
    database = data_dir / "app.db"
    with sqlite3.connect(f"file:{database}?mode=ro", uri=True) as connection:
        return connection.execute(
            "SELECT type, name, tbl_name, sql FROM sqlite_master "
            "ORDER BY type, name"
        ).fetchall()


class AppProcess:
    def __init__(self, binary, music_dir, data_dir, log_path):
        self.binary = binary
        self.music_dir = music_dir
        self.data_dir = data_dir
        self.log_path = log_path
        self.process = None
        self.log = None
        self.port = None

    @property
    def base_url(self):
        return f"http://127.0.0.1:{self.port}"

    def start(self):
        self.port = free_port()
        self.log = self.log_path.open("ab")
        env = os.environ.copy()
        env.update(
            DATA_DIR=str(self.data_dir),
            MUSIC_DIR=str(self.music_dir),
            PORT=str(self.port),
            RUST_LOG="error",
        )
        self.process = subprocess.Popen(
            [str(self.binary)],
            cwd=ROOT,
            env=env,
            stdout=self.log,
            stderr=self.log,
        )
        wait_until(
            lambda: http_ok(f"{self.base_url}/healthz"),
            "application readiness",
        )
        self.wait_until_scan_completed()

    def wait_until_scan_completed(self):
        def completed():
            with OPENER.open(f"{self.base_url}/library/fragment", timeout=2) as response:
                return 'data-scan-state="completed"' in response.read().decode()

        wait_until(completed, "Library scan completion")

    def rescan(self):
        connection = HTTPConnection("127.0.0.1", self.port, timeout=10)
        connection.request("POST", "/rescan", body=b"", headers={"Content-Length": "0"})
        response = connection.getresponse()
        response.read()
        status = response.status
        connection.close()
        assert status == 303, f"POST /rescan returned {status}, expected 303"
        self.wait_until_scan_completed()

    def stop(self):
        if self.process:
            self.process.terminate()
            try:
                self.process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=5)
            self.process = None
        if self.log:
            self.log.close()
            self.log = None

    def restart(self):
        self.stop()
        self.start()


class Browser:
    def __init__(self, driver_port, firefox):
        self.base = f"http://127.0.0.1:{driver_port}"
        self.session_id = None
        options = {"args": ["-headless"]}
        if firefox:
            options["binary"] = firefox
        value = request_json(
            f"{self.base}/session",
            "POST",
            {
                "capabilities": {
                    "alwaysMatch": {
                        "browserName": "firefox",
                        "moz:firefoxOptions": options,
                    }
                }
            },
            timeout=60,
        )
        self.session_id = value["sessionId"]
        self.session = f"{self.base}/session/{self.session_id}"
        request_json(
            f"{self.session}/timeouts",
            "POST",
            {"pageLoad": 15000, "script": 10000, "implicit": 0},
        )

    def close(self):
        if self.session_id:
            request_json(self.session, "DELETE")
            self.session_id = None

    def navigate(self, url):
        request_json(f"{self.session}/url", "POST", {"url": url})
        self.wait_until_page_ready()

    def refresh(self):
        request_json(f"{self.session}/refresh", "POST", {})
        self.wait_until_page_ready()

    def wait_until_page_ready(self):
        wait_until(
            lambda: self.execute("return document.readyState") == "complete",
            "page load",
        )
        wait_until(
            lambda: self.execute("return Boolean(document.getElementById('player'))"),
            "player initialization",
        )

    def execute(self, script, *args):
        return request_json(
            f"{self.session}/execute/sync", "POST", {"script": script, "args": list(args)}
        )

    def element(self, selector):
        value = request_json(
            f"{self.session}/element",
            "POST",
            {"using": "css selector", "value": selector},
        )
        return value[ELEMENT_KEY]

    def click(self, selector):
        element = self.element(selector)
        request_json(f"{self.session}/element/{element}/click", "POST", {})

    def send_keys(self, selector, text):
        element = self.element(selector)
        request_json(
            f"{self.session}/element/{element}/value",
            "POST",
            {"text": text, "value": list(text)},
        )

    def key(self, key):
        self.key_chord(key)

    def key_chord(self, *keys):
        actions = [{"type": "keyDown", "value": key} for key in keys]
        actions.extend(
            {"type": "keyUp", "value": key} for key in reversed(keys)
        )
        request_json(
            f"{self.session}/actions",
            "POST",
            {"actions": [{"type": "key", "id": "keyboard", "actions": actions}]},
        )


def daily_artists(browser):
    return browser.execute(
        "return Array.from(document.querySelectorAll('.dashboard-artist-row .artist-chip'))"
        ".map(card => ({name: card.querySelector('.artist-chip-name').textContent.trim(),"
        " href: card.getAttribute('href')}));"
    )


def visible_artist_names(browser):
    return browser.execute(
        "return Array.from(document.querySelectorAll('#artist-grid .artist-card'))"
        ".map(card => card.querySelector('.artist-card-name').textContent.trim());"
    )


def wait_for_visible_artists(browser, expected, message):
    expected = sorted(expected)
    wait_until(
        lambda: sorted(visible_artist_names(browser)) == expected
        and browser.execute(
            "return !document.querySelector('[data-search-form]').hasAttribute('aria-busy');"
        ),
        message,
    )
    assert sorted(visible_artist_names(browser)) == expected


def clear_search_with_keyboard(browser):
    browser.key_chord(CONTROL, "a")
    browser.key(BACKSPACE)
    wait_until(
        lambda: browser.execute("return document.getElementById('artist-search').value")
        == "",
        "keyboard search clearing",
    )


def submit_artist_search(browser, query):
    browser.execute("document.getElementById('artist-search').focus();")
    clear_search_with_keyboard(browser)
    if query:
        browser.send_keys("#artist-search", query)
    browser.key(ENTER)
    expected = query.strip()
    wait_until(
        lambda: browser.execute(
            "const expected = arguments[0];"
            "const params = new URLSearchParams(location.search);"
            "return location.pathname === '/artists'"
            " && (expected ? params.get('q') === expected : location.search === '')"
            " && document.getElementById('artist-search').value === expected"
            " && Boolean(document.querySelector('[data-search-results]'));",
            expected,
        ),
        f"submit Artist search {query!r}",
    )


def assert_htmx_preserved(browser):
    state = browser.execute(
        "return {marker: window.__artistAcceptanceMarker === 'preserved',"
        " player: window.__persistentPlayer === document.getElementById('player')};"
    )
    assert state == {"marker": True, "player": True}, state


def wait_for_artists_page(browser):
    wait_until(
        lambda: browser.execute(
            "return location.pathname === '/artists'"
            " && Boolean(document.getElementById('artist-search'));"
        ),
        "Artists page",
    )


def exercise_browser(browser, app, artist_files, data_dir):
    schema_before = database_schema(data_dir)
    browser.navigate(f"{app.base_url}/")
    initial_daily = daily_artists(browser)
    assert len(initial_daily) == 8, initial_daily
    assert len({artist["href"] for artist in initial_daily}) == 8, initial_daily

    browser.refresh()
    assert daily_artists(browser) == initial_daily, "Daily Artists changed within one Instance process"

    browser.execute(
        "window.__persistentPlayer = document.getElementById('player');"
        "window.__artistAcceptanceMarker = 'preserved';"
    )
    browser.click(".sidebar-nav a[href='/artists']")
    wait_for_artists_page(browser)
    assert_htmx_preserved(browser)
    assert browser.execute(
        "return document.querySelector('.sidebar-nav a[href=\"/artists\"]')"
        ".getAttribute('aria-current') === 'page';"
    )

    semantics = browser.execute(
        "const input = document.getElementById('artist-search');"
        "const empty = document.getElementById('artist-search-empty');"
        "return {type: input.type, autocomplete: input.autocomplete,"
        " labels: Array.from(input.labels).map(label => label.textContent.trim()),"
        " cards: document.querySelectorAll('#artist-grid .artist-card').length,"
        " required: input.required, emptyPresent: Boolean(empty),"
        " busy: document.querySelector('[data-search-form]').hasAttribute('aria-busy')};"
    )
    assert semantics == {
        "type": "search",
        "autocomplete": "off",
        "labels": ["Search Artists"],
        "cards": len(ARTISTS),
        "required": False,
        "emptyPresent": False,
        "busy": False,
    }, semantics

    # Start on the persistent Artists navigation link, then use real Tab key
    # events to reach the search field through Albums and secondary Host tools.
    browser.execute("document.querySelector('.sidebar-nav a[href=\"/artists\"]').focus();")
    browser.key(TAB)
    assert browser.execute(
        "return document.activeElement === document.querySelector('.sidebar-nav a[href=\"/albums\"]');"
    )
    browser.key(TAB)
    assert browser.execute(
        "return document.activeElement === document.querySelector('.host-tools-nav a[href=\"/host-tools\"]');"
    )
    browser.key(TAB)
    wait_until(
        lambda: browser.execute(
            "return document.activeElement === document.getElementById('artist-search');"
        ),
        "keyboard focus on Artist search",
    )
    focus = browser.execute(
        "const input = document.getElementById('artist-search');"
        "const style = getComputedStyle(input);"
        "return {visible: input.matches(':focus-visible'),"
        " outline: parseFloat(style.outlineWidth), outlineStyle: style.outlineStyle};"
    )
    assert focus["visible"] and focus["outline"] >= 2 and focus["outlineStyle"] != "none", focus

    # Search is submit-based. Whitespace is normalized by the server, and a
    # blank browse submission is allowed to restore the unfiltered page.
    submit_artist_search(browser, "  BETA  ")
    wait_for_visible_artists(browser, ["Beta Artist"], "case-insensitive trimmed submit")
    assert browser.execute("return document.getElementById('artist-search').value") == "BETA"
    assert browser.execute("return document.getElementById('artist-search-empty') === null")
    assert_htmx_preserved(browser)

    submit_artist_search(browser, "")
    wait_for_visible_artists(browser, ARTISTS, "blank submit restores every Artist")
    assert browser.execute("return location.search") == ""
    assert browser.execute("return document.getElementById('artist-search-empty') === null")

    submit_artist_search(browser, "alpha")
    wait_for_visible_artists(
        browser,
        ["Alpha Artist", "Alphabet Soup"],
        "substring submit with multiple matches",
    )
    assert browser.execute("return new URLSearchParams(location.search).get('q')") == "alpha"
    assert browser.execute("return document.getElementById('artist-search').value") == "alpha"

    submit_artist_search(browser, "alpha zz")
    wait_for_visible_artists(browser, [], "nonmatching submit empty state")
    empty = browser.execute(
        "const empty = document.getElementById('artist-search-empty');"
        "return {present: Boolean(empty),"
        " visible: Boolean(empty && empty.getClientRects().length > 0),"
        " cards: document.querySelectorAll('#artist-grid .artist-card').length,"
        " role: empty && empty.getAttribute('role'),"
        " live: empty && empty.getAttribute('aria-live'),"
        " text: empty ? empty.textContent.trim() : ''};"
    )
    assert empty["present"] and empty["visible"] and empty["cards"] == 0, empty
    assert empty["role"] == "status" and empty["live"] == "polite", empty
    assert "alpha zz" in empty["text"], empty

    submit_artist_search(browser, "")
    wait_for_visible_artists(browser, ARTISTS, "empty state clears with blank submit")
    assert browser.execute("return document.getElementById('artist-search-empty') === null")

    # Follow a filtered Artist card and return through HTMX, then submit again
    # to prove the final server-rendered form works after repeated content swaps.
    submit_artist_search(browser, "beta")
    wait_for_visible_artists(browser, ["Beta Artist"], "unique submit before Artist navigation")
    artist_href = browser.execute(
        "return document.querySelector('.artist-card[data-artist-name=\"Beta Artist\"]').getAttribute('href');"
    )
    browser.click(".artist-card[data-artist-name='Beta Artist']")
    wait_until(
        lambda: browser.execute(
            "return location.pathname === arguments[0]"
            " && document.querySelector('#content h1')?.textContent === 'Beta Artist';",
            artist_href,
        ),
        "HTMX Artist card navigation",
    )
    assert_htmx_preserved(browser)

    browser.click(".breadcrumbs a[href='/artists']")
    wait_for_artists_page(browser)
    wait_for_visible_artists(browser, ARTISTS, "breadcrumb restores unfiltered Artists")
    assert_htmx_preserved(browser)
    submit_artist_search(browser, "gamma")
    wait_for_visible_artists(browser, ["Gamma Waves"], "submit after repeated HTMX swaps")

    browser.click(".sidebar-nav a[href='/']")
    wait_until(
        lambda: browser.execute(
            "return location.pathname === '/' && Boolean(document.querySelector('.dashboard-artist-row'));"
        ),
        "HTMX Home navigation",
    )
    assert_htmx_preserved(browser)
    assert daily_artists(browser) == initial_daily, "HTMX navigation reshuffled Daily Artists"
    assert database_schema(data_dir) == schema_before, "dashboard requests changed the persistent schema"

    # A new Instance process must reproduce the same ordered IDs for an
    # unchanged Library and local day; no cache table or migration is allowed.
    app.restart()
    browser.navigate(f"{app.base_url}/")
    assert daily_artists(browser) == initial_daily, "Daily Artists were not deterministic after restart"
    assert database_schema(data_dir) == schema_before, "restart added Daily Artists persistence"

    # Removing a selected Artist permits recomputation: retained IDs keep their
    # order, the removed ID disappears, and a vacancy is filled from the Library.
    removed = initial_daily[0]
    artist_files[removed["name"]].unlink()
    app.rescan()
    browser.refresh()
    changed_daily = daily_artists(browser)
    retained = [artist for artist in initial_daily if artist["href"] != removed["href"]]
    assert len(changed_daily) == 8, changed_daily
    assert changed_daily[: len(retained)] == retained, (initial_daily, changed_daily)
    assert all(artist["href"] != removed["href"] for artist in changed_daily), changed_daily
    assert changed_daily[-1] not in initial_daily, (initial_daily, changed_daily)
    assert database_schema(data_dir) == schema_before, "Library rescan added Daily Artists persistence"

    outbound = browser.execute(
        "return performance.getEntriesByType('resource').map(entry => entry.name)"
        ".filter(url => new URL(url).origin !== location.origin);"
    )
    assert outbound == [], outbound


def print_log(path, label):
    if path.exists():
        content = path.read_text(errors="replace")
        print(f"{label}:\n{content[-8000:]}", file=__import__("sys").stderr)


def main():
    binary = Path(os.environ.get("BIN", ROOT / "target/debug/my-buddy-matt")).resolve()
    if os.environ.get("SKIP_BUILD") != "1":
        subprocess.run(["cargo", "build", "--locked"], cwd=ROOT, check=True)
    if not binary.exists():
        raise RuntimeError(f"application binary does not exist: {binary}")

    firefox = os.environ.get("FIREFOX") or shutil.which("firefox")
    geckodriver = os.environ.get("GECKODRIVER") or shutil.which("geckodriver")
    ffmpeg = os.environ.get("FFMPEG") or shutil.which("ffmpeg")
    missing = [
        name
        for name, executable in [
            ("Firefox (set FIREFOX)", firefox),
            ("geckodriver (set GECKODRIVER)", geckodriver),
            ("ffmpeg (set FFMPEG)", ffmpeg),
        ]
        if not executable
    ]
    if missing:
        raise RuntimeError("Missing required executables: " + ", ".join(missing))

    Path("/tmp/opencode").mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(
        prefix="my-buddy-matt-artist-browser-", dir="/tmp/opencode"
    ) as temporary:
        temporary_path = Path(temporary)
        music_dir = temporary_path / "music"
        data_dir = temporary_path / "data"
        music_dir.mkdir()
        data_dir.mkdir()
        artist_files = {}
        for index, artist in enumerate(ARTISTS, start=1):
            destination = music_dir / f"{index:02d}.ogg"
            make_track(
                ffmpeg,
                ROOT / "tests/fixtures/track.ogg",
                destination,
                artist,
                index,
            )
            artist_files[artist] = destination

        app_log = temporary_path / "app.log"
        driver_log = temporary_path / "geckodriver.log"
        app = AppProcess(binary, music_dir, data_dir, app_log)
        driver = None
        browser = None
        try:
            app.start()
            driver_port = free_port()
            driver_env = os.environ.copy()
            driver_env["MOZ_HEADLESS"] = "1"
            with driver_log.open("wb") as log:
                driver = subprocess.Popen(
                    [geckodriver, "--host", "127.0.0.1", "--port", str(driver_port)],
                    cwd=ROOT,
                    env=driver_env,
                    stdout=log,
                    stderr=log,
                )
            wait_until(
                lambda: request_json(
                    f"http://127.0.0.1:{driver_port}/status", timeout=1
                ).get("ready"),
                "geckodriver readiness",
                timeout=30,
            )
            browser = Browser(driver_port, os.environ.get("FIREFOX"))
            exercise_browser(browser, app, artist_files, data_dir)
            print(
                "Artist browser acceptance passed: keyboard focus and submit-based "
                "matching/nonmatching/blank searches, empty state, repeated HTMX navigation, "
                "Daily Artists process/restart/rescan semantics, and unchanged SQLite schema."
            )
        except Exception:
            print_log(app_log, "application log")
            print_log(driver_log, "geckodriver log")
            raise
        finally:
            if browser:
                try:
                    browser.close()
                except Exception:
                    pass
            if driver:
                driver.terminate()
                try:
                    driver.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    driver.kill()
            app.stop()


if __name__ == "__main__":
    main()
