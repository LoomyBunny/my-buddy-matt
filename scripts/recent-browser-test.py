#!/usr/bin/env python3
"""Exercise track-centric Recent and optional Session grouping in headless Firefox.

Uses the real application binary, temporary fixture-derived Ogg audio, SQLite
fixtures, and the WebDriver REST API directly. No Python packages are required.
"""

import json
import os
from contextlib import contextmanager
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
from datetime import datetime, timedelta, timezone

ROOT = Path(__file__).resolve().parent.parent
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))
ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf"
TAB = "\ue004"
SPACE = "\ue00d"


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


def api(app, path, method="GET", body=None, expected=200):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(
        f"{app.base_url}{path}",
        data=data,
        method=method,
        headers={"Content-Type": "application/json"},
    )
    try:
        with OPENER.open(request, timeout=30) as response:
            status = response.status
            payload = response.read().decode()
    except urllib.error.HTTPError as error:
        status = error.code
        payload = error.read().decode()
    assert status == expected, f"{method} {path}: HTTP {status}: {payload}"
    if not payload:
        return None
    try:
        return json.loads(payload)
    except json.JSONDecodeError:
        return payload


def full_listen_body(
    track_id,
    duration_ms,
    selection_kind,
    selection_id,
    starting_track_id,
    starting_playback_id,
    started_at,
    crossed_at,
    listened_ms=None,
):
    listened_ms = duration_ms if listened_ms is None else listened_ms
    return {
        "session": {
            "selection": {"kind": selection_kind, "id": selection_id},
            "starting_track_id": starting_track_id,
            "starting_track_playback_id": starting_playback_id,
            "started_at": started_at,
        },
        "track_id": track_id,
        "duration_ms": duration_ms,
        "listened_ms": listened_ms,
        "position_ms": min(listened_ms, duration_ms),
        "crossed_at": crossed_at,
    }


def put_full_listen(app, session_id, playback_id, body, expected=201):
    return api(
        app,
        f"/api/playback-sessions/{session_id}/track-playbacks/{playback_id}/full-listen",
        "PUT",
        body,
        expected,
    )


def make_track(ffmpeg, destination, title, artist, album, track_number):
    subprocess.run(
        [
            ffmpeg,
            "-v",
            "error",
            "-y",
            "-stream_loop",
            "15",
            "-i",
            str(ROOT / "tests/fixtures/track.ogg"),
            "-t",
            "8",
            "-map_metadata",
            "-1",
            "-c:a",
            "libvorbis",
            "-metadata",
            f"title={title}",
            "-metadata",
            f"artist={artist}",
            "-metadata",
            f"album={album}",
            "-metadata",
            f"album_artist={artist}",
            "-metadata",
            f"track={track_number}",
            "-metadata",
            "genre=Rock",
            str(destination),
        ],
        cwd=ROOT,
        check=True,
    )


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
        wait_until(lambda: http_ok(f"{self.base_url}/healthz"), "application readiness")
        wait_until(
            lambda: 'data-scan-state="completed"'
            in OPENER.open(f"{self.base_url}/library/fragment", timeout=2).read().decode(),
            "Library scan",
        )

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


class Browser:
    def __init__(self, driver_port, firefox):
        self.base = f"http://127.0.0.1:{driver_port}"
        self.session_id = None
        options = {
            "args": ["-headless"],
            "prefs": {
                "media.autoplay.default": 0,
                "media.autoplay.blocking_policy": 0,
                "media.volume_scale": "0.0",
            },
        }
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
        self.execute(
            "const target = document.querySelector(arguments[0]);"
            "if (target && !target.closest('#player')) "
            "target.scrollIntoView({block: 'center', behavior: 'instant'});",
            selector,
        )
        element = self.element(selector)
        request_json(f"{self.session}/element/{element}/click", "POST", {})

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

    def set_window_size(self, width, height=800):
        request_json(
            f"{self.session}/window/rect",
            "POST",
            {"width": width, "height": height},
        )


def recent_cards(browser, root="#content"):
    return browser.execute(
        r"""
        const root = document.querySelector(arguments[0]);
        if (!root) return [];
        return Array.from(root.querySelectorAll('.recent-session')).map((session) => ({
          id: session.getAttribute('data-session-id'),
          header: session.querySelector('h3').textContent.replace(/\s+/g, ' ').trim(),
          summary: session.querySelector('summary').textContent.replace(/\s+/g, ' ').trim(),
          open: session.querySelector('details').open,
          metadata: Array.from(session.querySelectorAll('.recent-session-metadata > div')).map((row) => ({
            term: row.querySelector('dt').textContent.trim(),
            value: row.querySelector('dd').textContent.replace(/\s+/g, ' ').trim()
          })),
          listens: Array.from(session.querySelectorAll('.recent-full-listen')).map((row) => ({
            id: Number(row.getAttribute('data-full-listen-id')),
            title: row.querySelector('a').textContent.trim(),
            artist: row.querySelector('.recent-full-listen-artist').textContent.replace(/\s+/g, ' ').trim(),
            context: row.querySelector('.recent-full-listen-context').textContent.trim(),
            crossedAt: row.querySelector('time').getAttribute('datetime')
          }))
        }));
        """,
        root,
    )


def flat_recent_rows(browser):
    return browser.execute(
        r"""
        return Array.from(document.querySelectorAll('.recent-track')).map((row) => ({
          id: Number(row.getAttribute('data-full-listen-id')),
          crossedAt: row.querySelector('time').getAttribute('datetime'),
          title: row.querySelector('.recent-track-title').textContent.trim(),
          artist: row.querySelector('.recent-track-artist').textContent.trim(),
          context: row.querySelector('.recent-track-context').textContent.replace(/\s+/g, ' ').trim()
        }));
        """
    )


def card_by_id(cards, session_id):
    return next(card for card in cards if card["id"] == session_id)


def metadata_value(card, term):
    return next(row["value"] for row in card["metadata"] if row["term"] == term)


def mark_player(browser):
    browser.execute(
        "window.__recentPersistentPlayer = document.getElementById('player');"
        "window.__recentNavigationMarker = 'preserved';"
    )


def assert_htmx_player(browser):
    state = browser.execute(
        "return {player: window.__recentPersistentPlayer === document.getElementById('player'),"
        " marker: window.__recentNavigationMarker === 'preserved'};"
    )
    assert state == {"player": True, "marker": True}, state


def assert_exact_zero_volume(browser):
    state = browser.execute(
        "const audio = document.getElementById('player-audio');"
        "return {volume: audio.volume, muted: audio.muted,"
        " slider: document.getElementById('player-volume').value};"
    )
    assert state == {"volume": 0, "muted": True, "slider": "0"}, state


def set_exact_zero_volume(browser):
    browser.execute(
        "const slider = document.getElementById('player-volume');"
        "slider.value = '0'; slider.dispatchEvent(new Event('input', {bubbles: true}));"
    )
    assert_exact_zero_volume(browser)


def player_state(browser):
    return browser.execute(
        "const player = document.getElementById('player');"
        "const audio = document.getElementById('player-audio');"
        "return {sessionId: player.getAttribute('data-session-id'),"
        " playbackId: player.getAttribute('data-track-playback-id'),"
        " queueIndex: Number(player.getAttribute('data-queue-index')),"
        " queueState: player.getAttribute('data-queue-state'),"
        " playbackState: player.getAttribute('data-playback-state'),"
        " fullListenState: player.getAttribute('data-full-listen-state'),"
        " title: document.getElementById('player-track').textContent,"
        " paused: audio.paused};"
    )


@contextmanager
def database(data_dir):
    connection = sqlite3.connect(data_dir / "app.db", timeout=30)
    connection.execute("PRAGMA foreign_keys = ON")
    try:
        yield connection
        connection.commit()
    finally:
        connection.close()


def track_rows(connection):
    rows = connection.execute(
        "SELECT id, title, album_id, duration_ms FROM tracks ORDER BY id"
    ).fetchall()
    return {
        row[1]: {"id": row[0], "album_id": row[2], "duration_ms": row[3]}
        for row in rows
    }


def seed_saved_mix(connection, tracks):
    user_id = connection.execute("SELECT id FROM users WHERE role = 'host'").fetchone()[0]
    cursor = connection.execute(
        "INSERT INTO mixes (user_id, mix_type, theme, generation_key, selection_inputs_json, weights_json) "
        "VALUES (?, 'discovery', 'Browser', 'recent-browser-mix', '{}', '{}')",
        (user_id,),
    )
    mix_id = cursor.lastrowid
    for position, title in enumerate(["Start Song", "Next Song"]):
        track = tracks[title]
        connection.execute(
            "INSERT INTO mix_tracks (mix_id, position, track_id, score, snapshot_title, "
            "snapshot_artist_names, snapshot_album_title, snapshot_genres_display, snapshot_duration_ms) "
            "VALUES (?, ?, ?, 0, ?, 'Browser Artist', 'Browser Album', 'Rock', ?)",
            (mix_id, position, track["id"], title, track["duration_ms"]),
        )
    connection.commit()
    return mix_id


def seed_context_sessions(app, tracks, mix_id):
    manual = tracks["Manual Song"]
    start = tracks["Start Song"]
    next_track = tracks["Next Song"]
    post = tracks["Post Song"]
    album_id = start["album_id"]

    # Manual Track: a rejected nonqualifying callback adds nothing, and the
    # later auto-played Full Listen moves this old-starting Session to the top.
    track_start = full_listen_body(
        manual["id"], manual["duration_ms"], "track", manual["id"], manual["id"],
        "browser-track-start", "2026-12-25T08:00:00Z", "2026-12-25T08:00:00Z",
    )
    put_full_listen(app, "browser-track-session", "browser-track-start", track_start)
    rejected = full_listen_body(
        next_track["id"], next_track["duration_ms"], "track", manual["id"], manual["id"],
        "browser-track-start", "2026-12-25T08:00:00Z", "2026-12-25T08:30:00Z",
        next_track["duration_ms"] // 4,
    )
    put_full_listen(app, "browser-track-session", "browser-track-rejected", rejected, 422)
    track_auto = full_listen_body(
        next_track["id"], next_track["duration_ms"], "track", manual["id"], manual["id"],
        "browser-track-start", "2026-12-25T08:00:00Z", "2026-12-25T12:00:00Z",
    )
    put_full_listen(app, "browser-track-session", "browser-track-auto", track_auto)

    # Manual Album: the final Track is outside the Album and remains grouped
    # under the original manual Album selection.
    for suffix, track, crossed in [
        ("start", start, "2026-12-25T10:00:00Z"),
        ("next", next_track, "2026-12-25T10:02:00Z"),
        ("post", post, "2026-12-25T10:03:00Z"),
    ]:
        playback_id = "browser-album-start" if suffix == "start" else f"browser-album-{suffix}"
        body = full_listen_body(
            track["id"], track["duration_ms"], "album", album_id, start["id"],
            "browser-album-start", "2026-12-25T09:30:00Z", crossed,
        )
        put_full_listen(app, "browser-album-session", playback_id, body)

    # Manual Mix: the same outside Track is a post-Mix recommendation, not a
    # new Session and not a member of the immutable Mix snapshot.
    for suffix, track, crossed in [
        ("start", start, "2026-12-25T11:01:00Z"),
        ("next", next_track, "2026-12-25T11:02:00Z"),
        ("post", post, "2026-12-25T11:03:00Z"),
    ]:
        playback_id = "browser-mix-start" if suffix == "start" else f"browser-mix-{suffix}"
        body = full_listen_body(
            track["id"], track["duration_ms"], "mix", mix_id, start["id"],
            "browser-mix-start", "2026-12-25T11:00:00Z", crossed,
        )
        put_full_listen(app, "browser-mix-session", playback_id, body)


def seed_pagination_sessions(connection, tracks, count=105):
    user_id = connection.execute("SELECT id FROM users WHERE role = 'host'").fetchone()[0]
    manual = tracks["Manual Song"]
    media = connection.execute(
        "SELECT mf.id, mf.path FROM media_files mf WHERE mf.track_id = ? "
        "AND mf.id = (SELECT preferred_media_file_id FROM tracks WHERE id = ?)",
        (manual["id"], manual["id"]),
    ).fetchone()
    start = datetime(2026, 12, 20, tzinfo=timezone.utc)
    for index in range(1, count + 1):
        crossed = start + timedelta(seconds=index // 2)
        crossed_at = crossed.isoformat(timespec="milliseconds").replace("+00:00", "Z")
        session_id = f"page-session-{index:03d}"
        playback_id = f"page-playback-{index:03d}"
        connection.execute(
            "INSERT INTO playback_sessions (user_id, id, selection_kind, selected_track_id, "
            "selection_title, starting_track_id, starting_track_playback_id, starting_track_title, "
            "starting_track_artist_names, started_at, metadata_hash) "
            "VALUES (?, ?, 'track', ?, 'Manual Song', ?, ?, 'Manual Song', 'Manual Artist', ?, ?)",
            (user_id, session_id, manual["id"], manual["id"], playback_id, crossed_at, f"page-{index}"),
        )
        connection.execute(
            "INSERT INTO track_full_listens (user_id, session_id, track_playback_id, track_id, "
            "album_id, media_file_id, track_title, track_artist_names, album_title, media_file_path, "
            "duration_ms, reported_duration_ms, duration_source, listened_ms, position_ms, crossed_at, request_hash) "
            "VALUES (?, ?, ?, ?, ?, ?, 'Manual Song', 'Manual Artist', 'Manual Album', ?, ?, ?, 'library', ?, ?, ?, ?)",
            (
                user_id, session_id, playback_id, manual["id"], manual["album_id"], media[0], media[1],
                manual["duration_ms"], manual["duration_ms"], manual["duration_ms"],
                manual["duration_ms"], crossed_at, f"page-request-{index}",
            ),
        )
    connection.commit()


def assert_context_cards(cards):
    assert [card["id"] for card in cards[:3]] == [
        "browser-track-session",
        "browser-mix-session",
        "browser-album-session",
    ], cards[:3]
    track = card_by_id(cards, "browser-track-session")
    assert track["header"] == "Manual Song", track
    assert track["summary"] == "Session & Full Listen details (2)", track
    assert metadata_value(track, "Starting Track") == "Manual Song · Manual Artist", track
    assert metadata_value(track, "Autoplay") == "1 autoplay Full Listens", track
    assert [listen["title"] for listen in track["listens"]] == ["Manual Song", "Next Song"], track
    assert [listen["crossedAt"] for listen in track["listens"]] == [
        "2026-12-25T08:00:00.000Z", "2026-12-25T12:00:00.000Z"
    ], track
    assert [listen["context"] for listen in track["listens"]] == ["Manual start", "Autoplay"], track
    assert all(listen["id"] > 0 for listen in track["listens"]), track

    album = card_by_id(cards, "browser-album-session")
    assert album["header"] == "Browser Album", album
    assert album["summary"] == "Session & Full Listen details (3)", album
    assert metadata_value(album, "Starting Track") == "Start Song · Browser Artist", album
    assert metadata_value(album, "Autoplay") == "2 autoplay Full Listens", album
    assert [listen["title"] for listen in album["listens"]] == [
        "Start Song", "Next Song", "Post Song"
    ], album
    assert [listen["crossedAt"] for listen in album["listens"]] == [
        "2026-12-25T10:00:00.000Z", "2026-12-25T10:02:00.000Z", "2026-12-25T10:03:00.000Z"
    ], album
    assert [listen["context"] for listen in album["listens"]] == [
        "Manual start", "Autoplay", "Autoplay"
    ], album

    mix = card_by_id(cards, "browser-mix-session")
    assert mix["header"] == "Discovery · no Full Listen yet · Browser", mix
    assert mix["summary"] == "Session & Full Listen details (3)", mix
    assert metadata_value(mix, "Starting Track") == "Start Song · Browser Artist", mix
    assert metadata_value(mix, "Autoplay") == "2 autoplay Full Listens", mix
    assert [listen["title"] for listen in mix["listens"]] == [
        "Start Song", "Next Song", "Post Song"
    ], mix
    assert [listen["crossedAt"] for listen in mix["listens"]] == [
        "2026-12-25T11:01:00.000Z", "2026-12-25T11:02:00.000Z", "2026-12-25T11:03:00.000Z"
    ], mix
    assert all("Browser Artist" in listen["artist"] for listen in mix["listens"]), mix


def exercise_browser(browser, app, data_dir, album_id, tracks):
    # Empty states are server-rendered for track history and Session grouping.
    browser.navigate(f"{app.base_url}/recent")
    assert browser.execute("return Boolean(document.querySelector('[data-recent-empty]'));")
    assert "No Full Listens yet" in browser.execute(
        "return document.querySelector('[data-recent-empty]').textContent;"
    )
    browser.navigate(f"{app.base_url}/recent?view=sessions")
    assert "No Recent Sessions yet" in browser.execute(
        "return document.querySelector('[data-recent-empty]').textContent;"
    )
    browser.navigate(f"{app.base_url}/recent")
    mark_player(browser)
    browser.click(".sidebar-nav a[href='/']")
    wait_until(lambda: browser.execute("return location.pathname === '/' && Boolean(document.querySelector('.dashboard'));"), "empty dashboard")
    assert_htmx_player(browser)
    assert browser.execute("return document.querySelectorAll('.mix-preview-card').length") == 4
    assert browser.execute("return Boolean(document.querySelector('.dashboard-recent [data-recent-empty]'));")
    browser.click(".sidebar-nav a[href='/mixes']")
    wait_until(lambda: browser.execute("return location.pathname === '/mixes';"), "empty Mixes")
    assert_htmx_player(browser)
    assert browser.execute("return !document.querySelector('[data-recent-empty]');")
    assert browser.execute("return !document.body.textContent.includes('Recent Sessions');")

    with database(data_dir) as connection:
        tracks = track_rows(connection)
        mix_id = seed_saved_mix(connection, tracks)
        seed_context_sessions(app, tracks, mix_id)
        seed_pagination_sessions(connection, tracks)

    # Dashboard limits Continue Listening to five Tracks, preserves the four Mix
    # previews, and links to track-centric Recent through HTMX.
    browser.navigate(f"{app.base_url}/")
    assert browser.execute("return document.querySelectorAll('.dashboard-recent .recent-track').length") == 5
    assert browser.execute("return document.querySelectorAll('.mix-preview-card').length") == 4
    assert browser.execute("return document.querySelector('.dashboard-recent .view-all').getAttribute('href')") == "/recent"
    mark_player(browser)
    browser.click(".dashboard-recent .view-all")
    wait_until(
        lambda: browser.execute("return location.pathname === '/recent' && location.search === '';")
        and browser.execute("return document.querySelectorAll('.recent-track').length") == 25,
        "dashboard view-all HTMX navigation",
    )
    assert_htmx_player(browser)
    assert browser.execute("return document.querySelectorAll('.recent-session').length") == 0
    local_time = browser.execute(
        "const time = document.querySelector('.recent-track-header time');"
        "return {exact: time.getAttribute('datetime'), title: time.title,"
        " text: time.textContent, localized: time.hasAttribute('data-local-datetime')};"
    )
    assert local_time["localized"] and local_time["exact"] == local_time["title"], local_time
    assert local_time["text"] != local_time["exact"], local_time
    expected_flat = api(app, "/api/full-listens?limit=25")["full_listens"]
    actual_flat = flat_recent_rows(browser)
    assert [(row["id"], row["crossedAt"]) for row in actual_flat] == [
        (row["id"], row["crossed_at"]) for row in expected_flat
    ], "flat Recent must exactly match reverse-chronological IDs and timestamps, including ties"
    for older, newer in zip(actual_flat, actual_flat[1:]):
        if older["crossedAt"] == newer["crossedAt"]:
            assert older["id"] > newer["id"], (older, newer)
    for actual, expected in zip(actual_flat, expected_flat):
        track = expected["track"]
        assert actual["title"] == track["title"]
        assert actual["artist"] == track["artist_names"]
        prefix = f"Mix #{expected['mix_id']} · " if expected["mix_id"] is not None else ""
        attribution = "Autoplay" if expected["is_autoplay"] else "Manual start"
        assert actual["context"] == f"{prefix}{track['album_title']} · {attribution}", (actual, expected)

    # The optional Session view retains grouping, attribution, and disclosures.
    browser.click(".recent-view-switch a[href='/recent?view=sessions']")
    wait_until(
        lambda: browser.execute("return location.search === '?view=sessions';")
        and len(recent_cards(browser)) == 25,
        "Session view HTMX navigation",
    )
    assert_htmx_player(browser)
    cards = recent_cards(browser)
    assert len(cards) == 25, len(cards)
    assert_context_cards(cards)
    # Intentional legacy-vocabulary absence assertion; canonical selectors use
    # .recent-sessions and the avoided term appears nowhere in production.
    assert not browser.execute("return document.body.textContent.includes('Recent Plays');")
    assert browser.execute("return document.querySelectorAll('[data-play-id], .recent-event').length") == 0

    # Native disclosures are keyboard operable and retain ascending Full Listen
    # order, including post-Album/Mix recommendations under the original pick.
    track_summary = ".recent-session[data-session-id='browser-track-session'] summary"
    track_link = ".recent-session[data-session-id='browser-track-session'] h3 a"
    assert not card_by_id(recent_cards(browser), "browser-track-session")["open"]
    browser.execute("document.querySelector(arguments[0]).focus();", track_link)
    browser.key_chord(TAB)
    wait_until(
        lambda: browser.execute(
            "return document.activeElement === document.querySelector(arguments[0]);",
            track_summary,
        ),
        "keyboard focus on Full Listen disclosure",
    )
    browser.key_chord(SPACE)
    wait_until(
        lambda: card_by_id(recent_cards(browser), "browser-track-session")["open"],
        "keyboard Full Listen disclosure",
    )
    focus = browser.execute(
        "const summary = document.querySelector(arguments[0]);"
        "return {active: document.activeElement === summary,"
        " visible: summary.matches(':focus-visible'),"
        " outline: parseFloat(getComputedStyle(summary).outlineWidth)};",
        track_summary,
    )
    assert focus["active"] and focus["visible"] and focus["outline"] >= 2, focus

    # Mixes is a Mix picker and no longer embeds Recent Sessions.
    mark_player(browser)
    browser.click(".sidebar-nav a[href='/mixes']")
    wait_until(lambda: browser.execute("return location.pathname === '/mixes';"), "Mix picker")
    assert_htmx_player(browser)
    assert browser.execute("return document.querySelectorAll('.mix-card').length") == 4
    assert browser.execute("return document.querySelectorAll('[data-selected-mix-kind]').length") == 1
    assert browser.execute("return document.querySelectorAll('.recent-session, .recent-track').length") == 0

    # Follow real rendered keyset links beyond 100 Sessions. The second page is
    # an HTMX swap, preserves the player, and has no duplicate/omitted IDs.
    browser.navigate(f"{app.base_url}/recent?limit=100&view=sessions")
    first_cards = recent_cards(browser)
    assert len(first_cards) == 100, len(first_cards)
    assert_context_cards(first_cards)
    first_ids = [card["id"] for card in first_cards]
    mark_player(browser)
    browser.click(".recent-pagination a[rel='next']")
    wait_until(
        lambda: browser.execute("return location.pathname === '/recent' && location.search.includes('cursor=');")
        and len(recent_cards(browser)) == 8,
        "second Recent Session page",
    )
    assert_htmx_player(browser)
    second_cards = recent_cards(browser)
    second_ids = [card["id"] for card in second_cards]
    assert len(set(first_ids + second_ids)) == 108, (len(first_ids), len(second_ids))
    assert browser.execute("return Boolean(document.querySelector('.recent-pagination a[rel=\"first\"]'));")
    assert not browser.execute("return Boolean(document.querySelector('.recent-pagination a[rel=\"next\"]'));")
    browser.click(".recent-pagination a[rel='first']")
    wait_until(
        lambda: browser.execute("return location.search === '?limit=100&view=sessions';") and len(recent_cards(browser)) == 100,
        "newest Recent Session page",
    )
    assert_htmx_player(browser)

    # A real dedicated Album selection starts at Start Song. Skip it explicitly
    # before it qualifies; the next auto-played Track then earns the Session's
    # only Full Listen without ending or replacing the Session.
    browser.navigate(f"{app.base_url}/albums/{album_id}")
    wait_until(lambda: browser.execute("return Boolean(document.querySelector('[data-play-album]'));"), "Album Play control")
    set_exact_zero_volume(browser)
    # Slow the starting passage so WebDriver operations cannot accidentally
    # carry it across the Full Listen threshold before the explicit Skip.
    browser.execute(
        "const audio = document.getElementById('player-audio');"
        "audio.defaultPlaybackRate = 0.25; audio.playbackRate = 0.25;"
    )
    browser.click("[data-play-album]")
    wait_until(
        lambda: browser.execute(
            "const player = document.getElementById('player');"
            "return player.getAttribute('data-queue-state') === 'ready' &&"
            " player.getAttribute('data-playback-state') === 'playing' &&"
            " Boolean(player.getAttribute('data-session-id'));"
        ),
        "real Album Session start",
    )
    started = player_state(browser)
    assert started["title"] == "Start Song", started
    assert started["queueIndex"] == 0, started
    browser.click("#player-skip")
    wait_until(
        lambda: browser.execute(
            "return document.getElementById('player').getAttribute('data-queue-index') === '1' &&"
            " document.getElementById('player').getAttribute('data-playback-state') === 'playing';"
        ),
        "explicit starting-Track Skip",
    )
    skipped = player_state(browser)
    assert skipped["sessionId"] == started["sessionId"], (started, skipped)
    assert skipped["playbackId"] != started["playbackId"], (started, skipped)
    assert skipped["title"] == "Next Song", skipped
    assert skipped["fullListenState"] == "none", skipped
    browser.execute("document.getElementById('player-audio').playbackRate = 8; return true;")
    wait_until(
        lambda: browser.execute(
            "return document.getElementById('player').getAttribute('data-full-listen-state') === 'recorded';"
        ),
        "later auto-played Full Listen",
        timeout=20,
    )
    recorded = player_state(browser)
    assert recorded["sessionId"] == started["sessionId"], (started, recorded)
    if not recorded["paused"]:
        browser.click("#player-toggle")
    session_id = started["sessionId"]
    session = api(app, f"/api/playback-sessions/{session_id}")
    assert session["selection"]["kind"] == "album", session
    assert session["selection"]["id"] == album_id, session
    assert session["starting_track"]["title"] == "Start Song", session
    assert session["full_listen_count"] == 1, session
    assert session["autoplay_full_listen_count"] == 1, session
    assert len(session["full_listens"]) == 1, session
    assert session["full_listens"][0]["track"]["title"] == "Next Song", session
    assert session["full_listens"][0]["is_autoplay"] is True, session

    with database(data_dir) as connection:
        stored_tracks = connection.execute(
            "SELECT track_id FROM track_full_listens WHERE session_id = ?", (session_id,)
        ).fetchall()
        assert stored_tracks == [(tracks["Next Song"]["id"],)], stored_tracks
        assert connection.execute(
            "SELECT COUNT(*) FROM track_full_listens WHERE session_id = ? AND track_id = ?",
            (session_id, tracks["Start Song"]["id"]),
        ).fetchone()[0] == 0
        assert connection.execute(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'play_events'"
        ).fetchone()[0] == 0

    # HTMX Recent shows the original Album/start header but only the qualifying
    # later Track. Exact-zero volume and the player survive the navigation.
    mark_player(browser)
    set_exact_zero_volume(browser)
    browser.click(".sidebar-nav a[href='/recent']")
    wait_until(
        lambda: browser.execute("return location.pathname === '/recent' && location.search === '';")
        and browser.execute("return document.querySelectorAll('.recent-track').length") > 0,
        "real skipped-start Full Listen in Recent",
    )
    browser.click(".recent-view-switch a[href='/recent?view=sessions']")
    wait_until(
        lambda: browser.execute("return location.search === '?view=sessions';")
        and len(recent_cards(browser)) > 0
        and recent_cards(browser)[0]["id"] == session_id,
        "real skipped-start Session in Recent Session view",
    )
    assert_htmx_player(browser)
    assert_exact_zero_volume(browser)
    real_card = recent_cards(browser)[0]
    assert real_card["header"] == "Browser Album", real_card
    assert real_card["summary"] == "Session & Full Listen details (1)", real_card
    assert [listen["title"] for listen in real_card["listens"]] == ["Next Song"], real_card
    assert real_card["listens"][0]["title"] != "Start Song"
    assert browser.execute("return document.querySelectorAll('[data-play-id], .recent-event').length") == 0
    api(app, "/api/play-events", expected=404)

    # Narrow layouts keep disclosures and pagination inside the viewport.
    browser.set_window_size(1280)
    for width in [1280, 700, 375, 320]:
        browser.set_window_size(width)
        layout = browser.execute(
            "const summary = document.querySelector('.recent-session summary').getBoundingClientRect();"
            "const pagination = document.querySelector('.recent-pagination').getBoundingClientRect();"
            "return {viewport: window.innerWidth, document: document.documentElement.scrollWidth,"
            " summaryRight: summary.right, paginationRight: pagination.right};"
        )
        assert layout["document"] <= layout["viewport"] + 1, (width, layout)
        assert layout["summaryRight"] <= layout["viewport"] + 1, (width, layout)
        assert layout["paginationRight"] <= layout["viewport"] + 1, (width, layout)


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
        prefix="my-buddy-matt-recent-browser-", dir="/tmp/opencode"
    ) as temporary:
        temporary_path = Path(temporary)
        music_dir = temporary_path / "music"
        data_dir = temporary_path / "data"
        music_dir.mkdir()
        data_dir.mkdir()
        for filename, title, artist, album, number in [
            ("manual.ogg", "Manual Song", "Manual Artist", "Manual Album", 1),
            ("start.ogg", "Start Song", "Browser Artist", "Browser Album", 1),
            ("next.ogg", "Next Song", "Browser Artist", "Browser Album", 2),
            ("post.ogg", "Post Song", "Post Artist", "Post Album", 1),
        ]:
            make_track(ffmpeg, music_dir / filename, title, artist, album, number)

        app_log = temporary_path / "app.log"
        driver_log = temporary_path / "geckodriver.log"
        app = AppProcess(binary, music_dir, data_dir, app_log)
        driver = None
        browser = None
        try:
            app.start()
            with database(data_dir) as connection:
                tracks = track_rows(connection)
                album_id = tracks["Start Song"]["album_id"]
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
            exercise_browser(browser, app, data_dir, album_id, tracks)
            print(
                "Recent browser acceptance passed: empty states, localized "
                "track-centric history, manual Track/Album/Mix Session grouping, "
                "attribution, keyboard disclosures, dashboard limits/links, "
                "Mix picker without Recent embeds, HTMX keyset pagination beyond 100, "
                "responsive layout, real explicit-skip/auto-Full-Listen grouping, "
                "no Skip/raw rows, and exact-zero volume persistence."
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
