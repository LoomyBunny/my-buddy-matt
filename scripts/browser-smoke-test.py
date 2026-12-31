#!/usr/bin/env python3
"""Exercise the persistent player in headless Firefox through WebDriver."""

import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.request
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

ROOT = Path(__file__).resolve().parent.parent
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))
ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf"
ARROW_LEFT = "\ue012"
SPACE = "\ue00d"
ESCAPE = "\ue00c"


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
        except Exception as error:  # The page or driver may still be starting.
            last_error = error
        time.sleep(0.1)
    suffix = f"; last error: {last_error}" if last_error else ""
    raise AssertionError(f"timed out waiting for {message}{suffix}")


def music_snapshot(music_dir):
    return sorted(
        (
            str(path.relative_to(music_dir)),
            path.read_bytes(),
            path.stat().st_mtime_ns,
        )
        for path in music_dir.rglob("*")
        if path.is_file()
    )


def make_music_fixture(ffmpeg, destination):
    """Create enough real audio for feedback checks without natural exhaustion."""
    subprocess.run(
        [
            ffmpeg,
            "-v",
            "error",
            "-y",
            "-stream_loop",
            "120",
            "-i",
            str(ROOT / "tests/fixtures/track.flac"),
            "-t",
            "60",
            "-map",
            "0:a:0",
            "-c:a",
            "flac",
            "-map_metadata",
            "-1",
            "-metadata",
            "title=Title flac",
            "-metadata",
            "artist=Artist flac",
            "-metadata",
            "album=Album flac",
            "-metadata",
            "album_artist=Album Artist flac",
            "-metadata",
            "track=2",
            "-metadata",
            "disc=1",
            "-metadata",
            "date=2024",
            "-metadata",
            "genre=Genre flac",
            str(destination),
        ],
        cwd=ROOT,
        check=True,
    )


class RequestCounter:
    def __init__(self):
        self.lock = threading.Lock()
        self.audio_requests = 0
        self.paths = []

    def record(self, path):
        with self.lock:
            self.paths.append(path)
            if path.startswith("/tracks/") and path.endswith("/audio"):
                self.audio_requests += 1

    def audio_count(self):
        with self.lock:
            return self.audio_requests

    def path_count(self, prefix):
        with self.lock:
            return sum(path.startswith(prefix) for path in self.paths)


class ProxyHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        self.forward()

    def do_POST(self):
        self.forward()

    def do_PUT(self):
        self.forward()

    def forward(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length) if length else None
        headers = {
            key: value
            for key, value in self.headers.items()
            if key.lower()
            not in {"host", "connection", "content-length", "accept-encoding"}
        }
        connection = HTTPConnection("127.0.0.1", self.server.app_port, timeout=30)
        connection.request(self.command, self.path, body=body, headers=headers)
        response = connection.getresponse()
        response_body = response.read()
        self.server.counter.record(self.path)

        self.send_response(response.status)
        for key, value in response.getheaders():
            if key.lower() not in {
                "connection",
                "content-length",
                "transfer-encoding",
                "keep-alive",
            }:
                self.send_header(key, value)
        self.send_header("Content-Length", str(len(response_body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(response_body)
        self.close_connection = True
        connection.close()

    def log_message(self, format, *args):
        pass


class CountingProxy(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, app_port):
        super().__init__(("127.0.0.1", 0), ProxyHandler)
        self.app_port = app_port
        self.counter = RequestCounter()


class Browser:
    def __init__(self, driver_port, storage_enabled=True, autoplay_blocked=False):
        self.base = f"http://127.0.0.1:{driver_port}"
        prefs = {
            "dom.storage.enabled": storage_enabled,
            "media.autoplay.default": 5 if autoplay_blocked else 0,
            "media.autoplay.blocking_policy": 0,
        }
        value = request_json(
            f"{self.base}/session",
            "POST",
            {
                "capabilities": {
                    "alwaysMatch": {
                        "browserName": "firefox",
                        "moz:firefoxOptions": {
                            "args": ["-headless"],
                            "prefs": prefs,
                        },
                    }
                }
            },
            timeout=60,
        )
        self.session_id = value["sessionId"]
        self.session = f"{self.base}/session/{self.session_id}"

    def close(self):
        if self.session_id:
            request_json(self.session, "DELETE")
            self.session_id = None

    def navigate(self, url):
        request_json(f"{self.session}/url", "POST", {"url": url})
        wait_until(
            lambda: self.execute("return document.readyState") == "complete",
            "page load",
        )
        wait_until(
            lambda: self.execute("return Boolean(document.getElementById('player-volume'))"),
            "player initialization",
        )

    def refresh(self):
        request_json(f"{self.session}/refresh", "POST", {})
        wait_until(
            lambda: self.execute("return document.readyState") == "complete",
            "page refresh",
        )
        wait_until(
            lambda: self.execute("return Boolean(document.getElementById('player-volume'))"),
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

    def set_window_size(self, width, height=800):
        request_json(
            f"{self.session}/window/rect",
            "POST",
            {"width": width, "height": height},
        )

    def set_volume(self, value):
        self.execute(
            "const slider = document.getElementById('player-volume');"
            "slider.value = String(arguments[0]);"
            "slider.dispatchEvent(new Event('input', {bubbles: true}));",
            value,
        )

    def volume_state(self):
        return self.execute(
            "const audio = document.getElementById('player-audio');"
            "const slider = document.getElementById('player-volume');"
            "const mute = document.getElementById('player-mute');"
            "return {volume: audio.volume, muted: audio.muted, slider: slider.value,"
            " sliderDisabled: slider.disabled,"
            " outputPresent: Boolean(document.getElementById('player-volume-value')),"
            " valueText: slider.getAttribute('aria-valuetext'),"
            " pressed: mute.getAttribute('aria-pressed'),"
            " icon: mute.querySelector('[data-volume-icon]:not([hidden])').getAttribute('data-volume-icon'),"
            " button: mute.textContent.trim(), label: mute.getAttribute('aria-label'), src: audio.src,"
            " paused: audio.paused, ended: audio.ended, currentTime: audio.currentTime};"
        )


def assert_volume(browser, volume, muted):
    state = browser.volume_state()
    if volume == 0:
        assert state["volume"] == 0, state
    else:
        assert abs(state["volume"] - volume / 100) < 0.001, state
    assert state["muted"] is muted, state
    assert state["slider"] == str(volume), state
    assert state["outputPresent"] is False, state
    assert state["pressed"] == ("true" if muted else "false"), state
    assert state["icon"] == ("muted" if muted else "volume"), state
    assert state["button"] == "", state
    assert state["label"] == "Mute", state
    expected_value_text = f"{volume} percent" + (", muted" if muted else "")
    assert state["valueText"] == expected_value_text, state


def exercise_volume_browser(browser, base_url, counter, data_dir):
    browser.navigate(base_url)
    state = browser.volume_state()
    assert_volume(browser, 100, False)
    assert state["sliderDisabled"] is False
    assert state["src"] == ""
    assert browser.execute(
        "return location.pathname === '/' && Boolean(document.querySelector('.dashboard'))"
        " && Boolean(document.querySelector('.sidebar-nav'));"
    )
    for width in [1280, 1024, 901, 900, 768, 701, 700, 375, 320]:
        browser.set_window_size(width)
        browser.execute(
            "const expand = document.getElementById('player-expand');"
            "if (expand && getComputedStyle(expand).display !== 'none'"
            " && expand.getAttribute('aria-expanded') === 'false') { expand.click(); }"
        )
        layout = browser.execute(
            "const player = document.getElementById('player').getBoundingClientRect();"
            "const slider = document.getElementById('player-volume').getBoundingClientRect();"
            "const mute = document.getElementById('player-mute').getBoundingClientRect();"
            "const sidebarPadding = parseFloat(getComputedStyle(document.getElementById('sidebar')).paddingBottom);"
            "const regions = ['.player-controls', '.player-progress', '.player-volume']"
            ".map(selector => document.querySelector(selector).getBoundingClientRect());"
            "const overlaps = (a, b) => !(a.right <= b.left || b.right <= a.left ||"
            " a.bottom <= b.top || b.bottom <= a.top);"
            "const overlap = overlaps(regions[0], regions[1]) || overlaps(regions[0], regions[2])"
            " || overlaps(regions[1], regions[2]);"
            "const outside = regions.some(region => region.left < player.left - 1"
            " || region.right > player.right + 1 || region.top < player.top - 1"
            " || region.bottom > player.bottom + 1);"
            "return {viewport: window.innerWidth, document: document.documentElement.scrollWidth,"
            " sliderLeft: slider.left, sliderRight: slider.right, muteRight: mute.right,"
            " overlap: overlap, outside: outside, playerHeight: player.height,"
            " mainPadding: parseFloat(getComputedStyle(document.getElementById('content')).paddingBottom),"
            " sidebarPadding: sidebarPadding};"
        )
        assert layout["document"] <= layout["viewport"] + 1, (width, layout)
        assert layout["sliderLeft"] >= -1, (width, layout)
        assert layout["sliderRight"] <= layout["viewport"] + 1, (width, layout)
        assert layout["muteRight"] <= layout["viewport"] + 1, (width, layout)
        assert not layout["overlap"] and not layout["outside"], (width, layout)
        assert layout["playerHeight"] <= 300, (width, layout)
        assert layout["mainPadding"] + 1 >= layout["playerHeight"], (width, layout)
        assert layout["sidebarPadding"] + 1 >= layout["playerHeight"], (width, layout)

    browser.set_window_size(375)
    browser.execute(
        "const expand = document.getElementById('player-expand');"
        "if (expand.getAttribute('aria-expanded') === 'false') { expand.click(); }"
        "document.getElementById('player-queue').open = true;"
    )
    wait_until(
        lambda: browser.execute(
            "return parseFloat(document.documentElement.style.getPropertyValue('--player-height')) + 1"
            " >= document.getElementById('player').getBoundingClientRect().height;"
        ),
        "open Queue player measurement",
    )
    queue_layout = browser.execute(
        "const player = document.getElementById('player').getBoundingClientRect();"
        "const queue = document.getElementById('player-queue').getBoundingClientRect();"
        "return {playerHeight: player.height, queueHeight: queue.height,"
        " queueVisible: queue.height > 0,"
        " measured: parseFloat(document.documentElement.style.getPropertyValue('--player-height')),"
        " mainPadding: parseFloat(getComputedStyle(document.getElementById('content')).paddingBottom),"
        " sidebarPadding: parseFloat(getComputedStyle(document.getElementById('sidebar')).paddingBottom)};"
    )
    assert queue_layout["queueVisible"] and queue_layout["queueHeight"] > 0, queue_layout
    assert queue_layout["measured"] + 1 >= queue_layout["playerHeight"], queue_layout
    assert queue_layout["mainPadding"] + 1 >= queue_layout["playerHeight"], queue_layout
    assert queue_layout["sidebarPadding"] + 1 >= queue_layout["playerHeight"], queue_layout
    browser.execute("document.getElementById('player-queue').open = false;")

    browser.set_window_size(1280)
    browser.send_keys("#player-volume", ARROW_LEFT)
    wait_until(lambda: browser.volume_state()["slider"] == "99", "keyboard volume change")
    assert_volume(browser, 99, False)
    browser.send_keys("#player-mute", SPACE)
    wait_until(lambda: browser.volume_state()["muted"], "keyboard mute")
    assert_volume(browser, 99, True)
    focus = browser.execute(
        "const mute = document.getElementById('player-mute');"
        "return {active: document.activeElement === mute, visible: mute.matches(':focus-visible'),"
        " outline: parseFloat(getComputedStyle(mute).outlineWidth)};"
    )
    assert focus["active"] and focus["visible"] and focus["outline"] >= 2, focus
    browser.send_keys("#player-mute", SPACE)
    wait_until(lambda: not browser.volume_state()["muted"], "keyboard unmute")
    assert_volume(browser, 99, False)

    browser.set_volume(35)
    assert_volume(browser, 35, False)
    browser.click("#player-mute")
    assert_volume(browser, 35, True)
    browser.click("#player-mute")
    assert_volume(browser, 35, False)

    browser.click("#player-mute")
    browser.set_volume(65)
    assert_volume(browser, 65, False)
    browser.click("#player-mute")
    assert_volume(browser, 65, True)
    browser.set_volume(0)
    assert_volume(browser, 0, True)
    browser.refresh()
    assert_volume(browser, 0, True)
    browser.click("#player-mute")
    assert_volume(browser, 65, False)
    browser.set_volume(0)
    assert_volume(browser, 0, True)
    browser.click("#player-mute")
    assert_volume(browser, 65, False)

    browser.execute(
        "const audio = document.getElementById('player-audio');"
        "audio.volume = 0.23; audio.muted = true;"
    )
    wait_until(lambda: browser.volume_state()["slider"] == "23", "native volumechange")
    assert_volume(browser, 23, True)
    browser.refresh()
    assert_volume(browser, 23, True)
    browser.click("#player-mute")
    assert_volume(browser, 23, False)

    # A native value that rounds to slider zero is silence, not an audible
    # fractional volume hidden behind a zero slider. Unmute still restores the
    # last audible nonzero volume rather than the rejected fractional value.
    browser.execute(
        "const audio = document.getElementById('player-audio');"
        "audio.volume = 0.004; audio.muted = false;"
    )
    wait_until(
        lambda: browser.volume_state()["volume"] == 0
        and browser.volume_state()["muted"],
        "native zero volume synchronization",
    )
    assert_volume(browser, 0, True)
    wait_until(
        lambda: browser.execute(
            "const preference = JSON.parse(localStorage.getItem('my-buddy-matt:volume'));"
            "return preference.volume === 0 && preference.muted;"
        ),
        "native zero volume persistence",
    )
    browser.click("#player-mute")
    assert_volume(browser, 23, False)

    browser.execute(
        "const audio = document.getElementById('player-audio');"
        "audio.volume = 0.00001; audio.muted = false;"
    )
    wait_until(
        lambda: browser.volume_state()["volume"] == 0
        and browser.volume_state()["muted"],
        "very low native volume synchronization",
    )
    assert_volume(browser, 0, True)
    browser.click("#player-mute")
    assert_volume(browser, 23, False)

    browser.execute(
        "localStorage.setItem('my-buddy-matt:volume', arguments[0])",
        json.dumps({"volume": 0.4, "muted": False, "lastNonZeroVolume": 65}),
    )
    browser.refresh()
    assert_volume(browser, 0, True)
    browser.click("#player-mute")
    assert_volume(browser, 65, False)

    browser.execute(
        "localStorage.setItem('my-buddy-matt:volume', arguments[0])",
        json.dumps({"volume": 0, "muted": True, "lastNonZeroVolume": 0.4}),
    )
    browser.refresh()
    assert_volume(browser, 0, True)
    browser.click("#player-mute")
    assert_volume(browser, 100, False)

    browser.execute("window.__originalPlayer = document.getElementById('player')")
    browser.set_window_size(375, 480)
    browser.click("#nav-toggle")
    wait_until(
        lambda: browser.execute("return document.body.classList.contains('nav-open')"),
        "mobile navigation opening",
    )
    clearance = browser.execute(
        "const sidebar = document.getElementById('sidebar');"
        "sidebar.scrollTop = sidebar.scrollHeight;"
        "const lastLink = sidebar.querySelector('.host-tools-nav a:last-child').getBoundingClientRect();"
        "const player = document.getElementById('player').getBoundingClientRect();"
        "return {lastLinkBottom: lastLink.bottom, playerTop: player.top,"
        " scrollTop: sidebar.scrollTop, scrollHeight: sidebar.scrollHeight,"
        " clientHeight: sidebar.clientHeight};"
    )
    assert clearance["scrollTop"] > 0, clearance
    assert clearance["lastLinkBottom"] <= clearance["playerTop"] + 1, clearance
    browser.send_keys(".sidebar-nav a", ESCAPE)
    wait_until(
        lambda: browser.execute("return !document.body.classList.contains('nav-open')"),
        "mobile navigation Escape dismissal",
    )
    assert browser.execute(
        "return document.getElementById('nav-toggle').getAttribute('aria-expanded') === 'false'"
        " && document.activeElement === document.getElementById('nav-toggle')"
        " && document.getElementById('sidebar').hasAttribute('inert');"
    )
    browser.set_window_size(1280)
    wait_until(
        lambda: browser.execute(
            "const sidebar = document.getElementById('sidebar');"
            "return !sidebar.hasAttribute('inert')"
            " && !sidebar.hasAttribute('aria-hidden')"
            " && sidebar.getBoundingClientRect().width > 0;"
        ),
        "desktop sidebar becoming interactable",
    )

    browser.click(".sidebar-nav a[href='/library']")
    wait_until(
        lambda: browser.execute(
            "return location.pathname === '/library'"
            " && Boolean(document.querySelector('a[href^=\"/artists/\"]'));"
        ),
        "HTMX Library navigation",
    )
    assert browser.execute(
        "return window.__originalPlayer === document.getElementById('player')"
    )

    browser.set_volume(42)
    browser.click("#player-mute")
    browser.click("a[href^='/artists/']")
    wait_until(
        lambda: "/artists/" in browser.execute("return location.pathname"),
        "HTMX Artist navigation",
    )
    wait_until(
        lambda: browser.execute(
            "return Boolean(document.querySelector('a[href^=\"/albums/\"]'))"
        ),
        "Artist Albums",
    )
    assert browser.execute(
        "return window.__originalPlayer === document.getElementById('player')"
    )
    assert_volume(browser, 42, True)

    browser.click("a[href^='/albums/']")
    wait_until(
        lambda: browser.execute(
            "return Boolean(document.querySelector('[data-play-track]'))"
        ),
        "HTMX Album navigation",
    )
    assert browser.execute(
        "return window.__originalPlayer === document.getElementById('player')"
    )
    assert_volume(browser, 42, True)

    browser.click(".sidebar-nav a[href='/mixes']")
    wait_until(
        lambda: browser.execute(
            "return location.pathname === '/mixes'"
            " && Boolean(document.querySelector('[data-play-track]'))"
        ),
        "HTMX Mix navigation",
    )
    assert browser.execute(
        "return window.__originalPlayer === document.getElementById('player')"
    )
    assert_volume(browser, 42, True)

    browser.click(".sidebar-nav a[href='/recent']")
    wait_until(
        lambda: browser.execute("return location.pathname === '/recent'"),
        "HTMX Recent navigation",
    )
    assert browser.execute(
        "return window.__originalPlayer === document.getElementById('player')"
    )
    assert_volume(browser, 42, True)
    browser.refresh()
    assert_volume(browser, 42, True)

    # Set a preference before selection, then verify it applies to real Mix
    # playback and remains immediate while that Track is playing.
    browser.click(".sidebar-nav a[href='/mixes']")
    wait_until(
        lambda: browser.execute(
            "return Boolean(document.querySelector('[data-play-track]'))"
        ),
        "Mix candidates",
    )
    browser.set_volume(37)
    browser.click("#player-mute")
    assert_volume(browser, 37, True)
    browser.execute(
        "const audio = document.getElementById('player-audio');"
        "audio.defaultPlaybackRate = 0.25; audio.playbackRate = 0.25;"
    )
    browser.click("[data-play-track]")
    wait_until(
        lambda: "/audio" in browser.volume_state()["src"]
        and not browser.volume_state()["paused"]
        and browser.volume_state()["currentTime"] > 0,
        "active playback with the preselected preference",
    )
    assert_volume(browser, 37, True)
    identity = browser.execute(
        "const thumbnail = document.getElementById('player-thumbnail');"
        "const trigger = document.querySelector('[data-play-track]');"
        "return {title: document.getElementById('player-track').textContent,"
        " artists: document.getElementById('player-artists').textContent,"
        " album: document.getElementById('player-album').textContent,"
        " thumbnail: thumbnail.textContent, hasSvg: Boolean(thumbnail.querySelector('svg')),"
        " placeholder: trigger.getAttribute('data-album-placeholder')};"
    )
    assert identity["title"], identity
    assert identity["artists"] and not identity["artists"].startswith("Artists: "), identity
    assert identity["album"] and not identity["album"].startswith("Album: "), identity
    assert identity["hasSvg"] and identity["thumbnail"], identity
    assert identity["placeholder"].startswith("<svg"), identity

    def saved_mix_candidate():
        with OPENER.open(f"{base_url}mixes", timeout=2) as response:
            page = response.read().decode()
        return "Saved Mix #" in page

    wait_until(saved_mix_candidate, "independent Mix Candidate saving")
    wait_until(
        lambda: counter.path_count("/api/mix-candidates/save") >= 1,
        "Mix Candidate save request",
    )
    queue_ids = browser.execute(
        "return document.getElementById('player').getAttribute('data-queue-track-ids')"
        ".split(',').filter(Boolean);"
    )
    assert len(queue_ids) == 1, queue_ids
    assert counter.path_count("/api/recommendations/local") == 0
    assert counter.path_count("/api/play-events") == 0

    # Recommendation feedback uses HTMX, so it must not reload the document or
    # destroy the active Session/Queue while the same audio keeps playing.
    browser.execute(
        "document.querySelector('.mix-track-list .recommendation-feedback').open = true;"
        "window.__feedbackContent = document.getElementById('content');"
        "window.__feedbackPlayer = document.getElementById('player');"
        "window.__feedbackSession = document.getElementById('player').getAttribute('data-session-id');"
        "window.__feedbackSrc = document.getElementById('player-audio').src;"
        "window.__feedbackTrackId = document.querySelector("
        "'.mix-track-list .recommendation-feedback input[name=track_id]').value;"
    )
    feedback_requests = counter.path_count("/feedback")
    browser.execute(
        "document.querySelector("
        "'.mix-track-list .recommendation-feedback button[value=like]')"
        ".scrollIntoView({block: 'center'});"
    )
    browser.click(".mix-track-list .recommendation-feedback button[value='like']")
    wait_until(
        lambda: counter.path_count("/feedback") > feedback_requests
        and browser.execute(
            "return window.__feedbackContent !== document.getElementById('content')"
        ),
        "HTMX recommendation feedback swap",
    )
    assert browser.execute(
        "const player = document.getElementById('player');"
        "return window.__feedbackPlayer === player"
        " && window.__feedbackSession === player.getAttribute('data-session-id')"
        " && window.__feedbackSrc === document.getElementById('player-audio').src"
        " && !document.getElementById('player-audio').paused;"
    ), "feedback replaced the player or interrupted playback"
    with sqlite3.connect(data_dir / "app.db") as connection:
        signal = connection.execute(
            "SELECT signal FROM recommendation_feedback WHERE track_id = ?",
            (browser.execute("return window.__feedbackTrackId"),),
        ).fetchone()
    assert signal == ("like",), signal

    browser.execute(
        "document.querySelector('.mix-track-list .recommendation-feedback').open = true;"
        "window.__feedbackContent = document.getElementById('content');"
    )
    feedback_requests = counter.path_count("/feedback")
    browser.execute(
        "document.querySelector("
        "'.mix-track-list .recommendation-feedback button[value=retract]')"
        ".scrollIntoView({block: 'center'});"
    )
    browser.click(".mix-track-list .recommendation-feedback button[value='retract']")
    wait_until(
        lambda: counter.path_count("/feedback") > feedback_requests
        and browser.execute(
            "return window.__feedbackContent !== document.getElementById('content')"
        ),
        "HTMX recommendation feedback retraction",
    )
    assert browser.execute(
        "return window.__feedbackPlayer === document.getElementById('player')"
        " && window.__feedbackSession === document.getElementById('player').getAttribute('data-session-id')"
        " && window.__feedbackSrc === document.getElementById('player-audio').src"
        " && !document.getElementById('player-audio').paused;"
    ), "feedback retraction replaced the player or interrupted playback"
    with sqlite3.connect(data_dir / "app.db") as connection:
        remaining = connection.execute(
            "SELECT COUNT(*) FROM recommendation_feedback WHERE track_id = ?",
            (browser.execute("return window.__feedbackTrackId"),),
        ).fetchone()[0]
    assert remaining == 0, remaining

    first_time = browser.volume_state()["currentTime"]
    wait_until(
        lambda: browser.volume_state()["currentTime"] != first_time,
        "advancing playback",
    )
    browser.click("#player-mute")
    assert_volume(browser, 37, False)
    browser.set_volume(27)
    assert_volume(browser, 27, False)
    assert not browser.volume_state()["paused"]
    second_time = browser.volume_state()["currentTime"]
    wait_until(
        lambda: browser.volume_state()["currentTime"] != second_time,
        "playback after a volume change",
    )

    browser.execute(
        "const audio = document.getElementById('player-audio');"
        "if (!audio.paused) { audio.pause(); }"
    )
    wait_until(lambda: browser.volume_state()["paused"], "paused playback")
    time.sleep(0.2)
    requests_before = counter.audio_count()
    selected_src = browser.volume_state()["src"]
    browser.set_volume(31)
    browser.click("#player-mute")
    browser.click("#player-mute")
    time.sleep(0.3)
    assert_volume(browser, 31, False)
    assert browser.volume_state()["src"] == selected_src
    assert counter.audio_count() == requests_before, "volume changes requested audio again"

    invalid_preferences = [
        ("{broken", 100, False),
        (json.dumps({"volume": "loud", "muted": False}), 100, False),
        (json.dumps({"volume": 20}), 100, False),
        (
            json.dumps(
                {"volume": 20, "muted": False, "lastNonZeroVolume": "high"}
            ),
            100,
            False,
        ),
        (
            json.dumps({"volume": 150, "muted": False, "lastNonZeroVolume": 150}),
            100,
            False,
        ),
        (
            json.dumps({"volume": -5, "muted": False, "lastNonZeroVolume": 65}),
            0,
            True,
        ),
    ]
    for stored, expected_volume, expected_muted in invalid_preferences:
        browser.execute(
            "localStorage.setItem('my-buddy-matt:volume', arguments[0])", stored
        )
        browser.refresh()
        assert_volume(browser, expected_volume, expected_muted)
    browser.click("#player-mute")
    assert_volume(browser, 65, False)

    # Volume preferences survive a reload, but the active Session and its
    # client-held Queue do not.
    browser.set_volume(42)
    browser.click("[data-play-track]")
    wait_until(
        lambda: browser.execute(
            "return document.getElementById('player').getAttribute('data-queue-state')"
            " === 'ready' && Boolean(document.getElementById('player').getAttribute('data-session-id'))"
        ),
        "active Session before reload",
    )
    old_session = browser.execute(
        "return document.getElementById('player').getAttribute('data-session-id')"
    )
    browser.refresh()
    assert_volume(browser, 42, False)
    assert old_session.startswith("session-")
    assert browser.execute(
        "const player = document.getElementById('player');"
        "const audio = document.getElementById('player-audio');"
        "return player.getAttribute('data-session-id') === ''"
        " && player.getAttribute('data-queue-state') === 'idle'"
        " && player.getAttribute('data-queue-track-ids') === ''"
        " && audio.src === ''"
        " && document.getElementById('player-track').textContent === '';"
    )

    external_resources = browser.execute(
        "return performance.getEntriesByType('resource').map(entry => entry.name)"
        ".filter(name => /^https?:/.test(name) && !name.startsWith(location.origin))"
    )
    assert external_resources == [], external_resources


def exercise_blocked_storage(browser, base_url):
    browser.navigate(base_url)
    assert browser.execute(
        "try { localStorage.getItem('my-buddy-matt:volume'); return false; }"
        "catch (error) { return true; }"
    ), "Firefox preference did not disable storage"
    assert_volume(browser, 100, False)
    browser.set_volume(55)
    assert_volume(browser, 55, False)
    browser.click("#player-mute")
    assert_volume(browser, 55, True)
    browser.click("#player-mute")
    assert_volume(browser, 55, False)


def exercise_blocked_autoplay(browser, base_url, counter):
    browser.navigate(f"{base_url}mixes")
    wait_until(
        lambda: browser.execute("return Boolean(document.querySelector('[data-play-track]'))"),
        "Candidate Tracks for blocked autoplay",
    )
    saves_before = counter.path_count("/api/mix-candidates/save")
    browser.execute(
        "const audio = document.getElementById('player-audio');"
        "window.__nativePlay = audio.play;"
        "audio.play = function () {"
        "  return Promise.reject(new DOMException('Blocked for browser test', 'NotAllowedError'));"
        "};"
    )
    browser.click("[data-play-track]")
    wait_until(
        lambda: browser.execute(
            "const player = document.getElementById('player');"
            "const audio = document.getElementById('player-audio');"
            "return player.getAttribute('data-queue-state') === 'ready'"
            " && player.getAttribute('data-playback-state') === 'paused'"
            " && audio.paused;"
        ),
        "autoplay-blocked Candidate playback",
    )
    time.sleep(0.3)
    assert counter.path_count("/api/mix-candidates/save") == saves_before, (
        "blocked playback must not save a Candidate"
    )

    # Restore native playback: an explicit user Play is a confirmed playing
    # boundary and may save.
    browser.execute(
        "const audio = document.getElementById('player-audio');"
        "audio.play = window.__nativePlay;"
    )
    browser.click("#player-toggle")
    wait_until(
        lambda: browser.execute(
            "const audio = document.getElementById('player-audio');"
            "return !audio.paused && audio.currentTime > 0;"
        ),
        "explicit playback after autoplay block",
    )
    wait_until(
        lambda: counter.path_count("/api/mix-candidates/save") > saves_before,
        "Candidate save after confirmed playing",
    )
    browser.click("#player-toggle")


def main():
    binary = Path(os.environ.get("BIN", ROOT / "target/debug/my-buddy-matt"))
    if os.environ.get("SKIP_BUILD") != "1":
        subprocess.run(["cargo", "build", "--locked"], cwd=ROOT, check=True)
    if not binary.exists():
        raise RuntimeError(f"application binary does not exist: {binary}")
    geckodriver = shutil.which("geckodriver")
    firefox = shutil.which("firefox")
    ffmpeg = os.environ.get("FFMPEG") or shutil.which("ffmpeg")
    if not geckodriver or not firefox or not ffmpeg:
        raise RuntimeError("Firefox, geckodriver, and ffmpeg are required (set FFMPEG to override)")

    with tempfile.TemporaryDirectory(prefix="my-buddy-matt-browser-") as temporary:
        temporary_path = Path(temporary)
        music_dir = temporary_path / "music"
        data_dir = temporary_path / "data"
        music_dir.mkdir()
        data_dir.mkdir()
        make_music_fixture(ffmpeg, music_dir / "song.flac")
        snapshot_before = music_snapshot(music_dir)

        app_port = free_port()
        app_log = (temporary_path / "app.log").open("wb")
        app_env = os.environ.copy()
        app_env.update(
            DATA_DIR=str(data_dir),
            MUSIC_DIR=str(music_dir),
            PORT=str(app_port),
            RUST_LOG="error",
        )
        app = subprocess.Popen([str(binary)], cwd=ROOT, env=app_env, stdout=app_log, stderr=app_log)
        driver = None
        browser = None
        proxy = None
        proxy_thread = None
        try:
            app_url = f"http://127.0.0.1:{app_port}"
            wait_until(
                lambda: http_ok(f"{app_url}/healthz"),
                "application readiness",
            )
            wait_until(
                lambda: 'data-scan-state="completed"'
                in OPENER.open(f"{app_url}/library/fragment", timeout=2).read().decode(),
                "initial Library scan",
            )

            proxy = CountingProxy(app_port)
            proxy_thread = threading.Thread(target=proxy.serve_forever, daemon=True)
            proxy_thread.start()
            base_url = f"http://127.0.0.1:{proxy.server_port}/"

            driver_port = free_port()
            driver_log = (temporary_path / "geckodriver.log").open("wb")
            driver_env = os.environ.copy()
            driver_env["MOZ_HEADLESS"] = "1"
            driver = subprocess.Popen(
                [geckodriver, "--host", "127.0.0.1", "--port", str(driver_port)],
                cwd=ROOT,
                env=driver_env,
                stdout=driver_log,
                stderr=driver_log,
            )
            wait_until(
                lambda: request_json(
                    f"http://127.0.0.1:{driver_port}/status", timeout=1
                ).get("ready"),
                "geckodriver readiness",
                timeout=30,
            )

            browser = Browser(driver_port)
            exercise_volume_browser(browser, base_url, proxy.counter, data_dir)
            browser.close()
            browser.close()
            browser = Browser(driver_port, storage_enabled=False)
            exercise_blocked_storage(browser, base_url)
            browser.close()
            browser = Browser(driver_port)
            exercise_blocked_autoplay(browser, base_url, proxy.counter)
            assert music_snapshot(music_dir) == snapshot_before, "Media Files changed"
            print(
                "browser smoke test passed: Candidate saving and Track-only playback, volume/mute, "
                "keyboard, native events, responsive layout, HTMX Session preservation, "
                "feedback without playback interruption, reload Session destruction with volume persistence, "
                "invalid/blocked storage, "
                "NotAllowedError Candidate safety, no raw Play Events or extra audio requests, "
                "read-only Media Files"
            )
        except Exception:
            print(f"application log: {temporary_path / 'app.log'}", file=__import__("sys").stderr)
            print(f"geckodriver log: {temporary_path / 'geckodriver.log'}", file=__import__("sys").stderr)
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
            if proxy:
                proxy.shutdown()
                proxy.server_close()
            if proxy_thread:
                proxy_thread.join(timeout=5)
            app.terminate()
            try:
                app.wait(timeout=5)
            except subprocess.TimeoutExpired:
                app.kill()
            app_log.close()


if __name__ == "__main__":
    main()
