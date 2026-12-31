#!/usr/bin/env node
// Optional real-browser verification. Requires Firefox, geckodriver, ffmpeg,
// Node.js 22+, and a debug binary built with `cargo build --locked`.
// No npm packages or application dependencies are used.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { access, mkdir, mkdtemp, rm } from "node:fs/promises";
import net from "node:net";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const ROOT = fileURLToPath(new URL("../", import.meta.url));
const BIN = process.env.BIN || path.join(ROOT, "target/debug/my-buddy-matt");
const FIREFOX = process.env.FIREFOX;
const GECKODRIVER = process.env.GECKODRIVER || "geckodriver";
const FFMPEG = process.env.FFMPEG || "ffmpeg";
const FIXTURE = path.join(ROOT, "tests/fixtures/track.ogg");
const ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf";

let tempDir;
let appProcess;
let driverProcess;
let driverPort;
let sessionId;
let appLog = "";
let driverLog = "";

async function freePort() {
  const server = net.createServer();
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const { port } = server.address();
  server.close();
  await once(server, "close");
  return port;
}

function run(command, args) {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, { stdio: ["ignore", "ignore", "pipe"] });
    let stderr = "";
    child.stderr.on("data", (chunk) => {
      stderr += chunk;
    });
    child.on("error", reject);
    child.on("exit", (code) => {
      if (code === 0) {
        resolve();
      } else {
        reject(new Error(`${command} exited with ${code}:\n${stderr}`));
      }
    });
  });
}

function launch(command, args, env = {}) {
  const child = spawn(command, args, {
    env: { ...process.env, ...env },
    stdio: ["ignore", "ignore", "pipe"],
  });
  child.on("error", (error) => {
    console.error(`Failed to launch ${command}: ${error.message}`);
  });
  return child;
}

async function stop(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) {
    return;
  }
  child.kill("SIGTERM");
  await Promise.race([once(child, "exit"), delay(2000)]);
  if (child.exitCode === null && child.signalCode === null) {
    child.kill("SIGKILL");
  }
}

async function waitForHttp(url, predicate, description, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  let lastError;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(url);
      const body = await response.text();
      if (predicate(response, body)) {
        return body;
      }
      lastError = new Error(`HTTP ${response.status}: ${body.slice(0, 300)}`);
    } catch (error) {
      lastError = error;
    }
    await delay(50);
  }
  throw new Error(`Timed out waiting for ${description}: ${lastError || "no response"}`);
}

async function driver(method, route, body) {
  const response = await fetch(`http://127.0.0.1:${driverPort}${route}`, {
    method,
    headers: body === undefined ? undefined : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const payload = await response.json();
  const webdriverError =
    typeof payload.value?.error === "string" &&
    typeof payload.value?.message === "string" &&
    typeof payload.value?.stacktrace === "string";
  if (!response.ok || webdriverError) {
    throw new Error(
      `WebDriver ${method} ${route} failed (${response.status}): ${JSON.stringify(payload)}`,
    );
  }
  return payload.value;
}

async function execute(script) {
  return driver("POST", `/session/${sessionId}/execute/sync`, { script, args: [] });
}

async function elements(selector) {
  const result = await driver("POST", `/session/${sessionId}/elements`, {
    using: "css selector",
    value: selector,
  });
  return result.map((element) => element[ELEMENT_KEY]);
}

async function element(selector) {
  const result = await driver("POST", `/session/${sessionId}/element`, {
    using: "css selector",
    value: selector,
  });
  return result[ELEMENT_KEY];
}

async function clickElement(id) {
  await driver("POST", `/session/${sessionId}/element/${id}/click`, {});
}

async function click(selector) {
  await clickElement(await element(selector));
}

async function sendKeys(id, text) {
  await driver("POST", `/session/${sessionId}/element/${id}/value`, {
    text,
    value: [...text],
  });
}

async function waitForScript(script, description, timeoutMs = 10000) {
  const deadline = Date.now() + timeoutMs;
  let lastError;
  while (Date.now() < deadline) {
    try {
      if (await execute(script)) {
        return;
      }
    } catch (error) {
      lastError = error;
    }
    await delay(50);
  }
  let snapshot;
  try {
    snapshot = await snapshotPlayer();
  } catch {
    // Preserve the original timeout if the browser is no longer available.
  }
  throw new Error(
    `Timed out waiting for ${description}: ${lastError || "condition was false"}\n${JSON.stringify(snapshot, null, 2)}`,
  );
}

async function snapshotPlayer() {
  return execute(`
    const player = document.getElementById("player");
    const audio = document.getElementById("player-audio");
    const seek = document.getElementById("player-seek");
    const error = document.getElementById("player-error");
    if (!player || !audio || !seek) return null;
    return {
      state: player.getAttribute("data-playback-state"),
      status: document.getElementById("player-status").textContent,
      title: document.getElementById("player-track").textContent,
      artists: document.getElementById("player-artists").textContent,
      album: document.getElementById("player-album").textContent,
      thumbnail: document.getElementById("player-thumbnail").textContent,
      thumbnailSvg: Boolean(document.querySelector("#player-thumbnail svg")),
      time: document.getElementById("player-time").textContent,
      toggle: document.getElementById("player-toggle").getAttribute("data-action"),
      toggleIcon: document.querySelector("#player-toggle [data-player-icon]:not([hidden])").getAttribute("data-player-icon"),
      toggleDisabled: document.getElementById("player-toggle").disabled,
      skipDisabled: document.getElementById("player-skip").disabled,
      sessionId: player.getAttribute("data-session-id"),
      trackPlaybackId: player.getAttribute("data-track-playback-id"),
      queueState: player.getAttribute("data-queue-state"),
      queueTrackIds: player.getAttribute("data-queue-track-ids"),
      queueExhausted: player.getAttribute("data-queue-exhausted"),
      seekValue: Number(seek.value),
      seekMax: Number(seek.max),
      seekDisabled: seek.disabled,
      seekValueText: seek.getAttribute("aria-valuetext"),
      errorVisible: !error.hidden,
      error: error.textContent,
      path: location.pathname,
      audio: {
        src: audio.currentSrc,
        paused: audio.paused,
        ended: audio.ended,
        currentTime: audio.currentTime,
        duration: Number.isFinite(audio.duration) ? audio.duration : null,
        errorCode: audio.error ? audio.error.code : null
      }
    };
  `);
}

function linkHref(html, text) {
  const escaped = text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const match = html.match(new RegExp(`<a href="([^"]+)"[^>]*>${escaped}</a>`));
  assert.ok(match, `Could not find link for ${text}`);
  return match[1];
}

async function makeTrack(destination, title, trackNumber) {
  await run(FFMPEG, [
    "-v", "error",
    "-y",
    "-stream_loop", "15",
    "-i", FIXTURE,
    "-t", "8",
    "-map_metadata", "-1",
    "-c:a", "libvorbis",
    "-metadata", `title=${title}`,
    "-metadata", "artist=Browser Artist",
    "-metadata", "album=Browser Album",
    "-metadata", "album_artist=Browser Artist",
    "-metadata", `track=${trackNumber}`,
    destination,
  ]);
}

try {
  await Promise.all([access(BIN), access(FIXTURE)]);
  await mkdir("/tmp/opencode", { recursive: true });
  tempDir = await mkdtemp(path.join("/tmp/opencode", "player-status-"));
  const musicDir = path.join(tempDir, "music");
  const dataDir = path.join(tempDir, "data");
  await mkdir(musicDir);
  await mkdir(dataDir);
  const firstFile = path.join(musicDir, "first.ogg");
  const secondFile = path.join(musicDir, "second.ogg");
  await makeTrack(firstFile, "First Track", 1);
  await makeTrack(secondFile, "Second Track", 2);

  const appPort = await freePort();
  const baseUrl = `http://127.0.0.1:${appPort}`;
  appProcess = launch(BIN, [], {
    DATA_DIR: dataDir,
    MUSIC_DIR: musicDir,
    PORT: String(appPort),
  });
  appProcess.stderr.on("data", (chunk) => {
    appLog += chunk;
  });
  await waitForHttp(`${baseUrl}/healthz`, (response) => response.status === 200, "app readiness");
  await waitForHttp(
    `${baseUrl}/library/fragment`,
    (response, body) => response.status === 200 && body.includes('data-scan-state="completed"'),
    "Library scan",
  );

  const dashboard = await (await fetch(`${baseUrl}/`)).text();
  assert.ok(dashboard.includes('class="dashboard"'));
  assert.ok(dashboard.includes('class="sidebar-nav"'));
  const library = await (await fetch(`${baseUrl}/library`)).text();
  const artistPath = linkHref(library, "Browser Artist");
  const artistPage = await (await fetch(`${baseUrl}${artistPath}`)).text();
  const albumPath = linkHref(artistPage, "Browser Album");

  driverPort = await freePort();
  driverProcess = launch(GECKODRIVER, ["--host", "127.0.0.1", "--port", String(driverPort)]);
  driverProcess.stderr.on("data", (chunk) => {
    driverLog += chunk;
  });
  await waitForHttp(
    `http://127.0.0.1:${driverPort}/status`,
    (response) => response.status === 200,
    "geckodriver readiness",
  );

  const session = await driver("POST", "/session", {
    capabilities: {
      alwaysMatch: {
        browserName: "firefox",
        "moz:firefoxOptions": {
          ...(FIREFOX ? { binary: FIREFOX } : {}),
          args: ["-headless"],
          prefs: {
            "media.autoplay.default": 0,
            "media.autoplay.blocking_policy": 0,
            "media.volume_scale": "0.0"
          }
        }
      }
    }
  });
  sessionId = session.sessionId;
  await driver("POST", `/session/${sessionId}/timeouts`, {
    pageLoad: 15000,
    script: 10000,
    implicit: 0,
  });
  await driver("POST", `/session/${sessionId}/url`, { url: `${baseUrl}${albumPath}` });
  await waitForScript(
    `return document.readyState === "complete" && !!document.getElementById("player");`,
    "player page load",
  );

  // This status/layout suite intentionally isolates the immediate stale-data
  // fallback. The dedicated Up Next browser suite covers real ready responses.
  await execute(`
    const originalFetch = window.fetch.bind(window);
    window.fetch = function (input, options) {
      const raw = typeof input === "string" ? input : input.url;
      const pathname = new URL(raw, location.origin).pathname;
      const parts = pathname.split("/");
      if (parts.length === 5 && parts[1] === "api" && parts[2] === "tracks" && parts[4] === "genre-continuation") {
        const request = JSON.parse(options.body);
        return Promise.resolve(new Response(JSON.stringify({
          track: null,
          anchor_track_id: Number(parts[3]),
          matched_genres: [],
          after_track_id: request.after_track_id,
          wrapped: false,
          exhausted: true
        }), { status: 200, headers: { "Content-Type": "application/json" } }));
      }
      if (parts.length === 5 && parts[1] === "api" && parts[2] === "tracks" && parts[4] === "up-next") {
        return Promise.resolve(new Response(JSON.stringify({
          status: "stale",
          anchor_track_id: Number(parts[3]),
          candidates: [],
          provenance: null,
          current_provenance: null
        }), { status: 200, headers: { "Content-Type": "application/json" } }));
      }
      return originalFetch(input, options);
    };
    return true;
  `);

  let state = await snapshotPlayer();
  assert.equal(state.state, "idle");
  assert.equal(state.title, "");
  assert.equal(state.thumbnail, "");
  assert.equal(state.thumbnailSvg, false);
  assert.equal(state.status, "");
  assert.equal(state.toggle, "Play");
  assert.equal(state.toggleIcon, "play");
  assert.equal(state.toggleDisabled, true);
  assert.equal(state.skipDisabled, true);
  assert.equal(state.seekDisabled, true);
  assert.equal(state.sessionId, "");
  assert.equal(state.queueState, "idle");
  const semantics = await execute(`
    const status = document.getElementById("player-status");
    const statusStyle = getComputedStyle(status);
    const statusRect = status.getBoundingClientRect();
    const seek = document.getElementById("player-seek");
    return {
      role: status.getAttribute("role"),
      live: status.getAttribute("aria-live"),
      atomic: status.getAttribute("aria-atomic"),
      position: statusStyle.position,
      width: statusRect.width,
      height: statusRect.height,
      seekLabel: seek.getAttribute("aria-label"),
      seekValueText: seek.getAttribute("aria-valuetext")
    };
  `);
  assert.deepEqual(semantics, {
    role: "status",
    live: "polite",
    atomic: "true",
    position: "absolute",
    width: 1,
    height: 1,
    seekLabel: "Seek",
    seekValueText: "",
  });

  await execute(`
    window.__loadingSnapshot = null;
    document.getElementById("player-audio").addEventListener("loadstart", function () {
      const audio = document.getElementById("player-audio");
      window.__loadingSnapshot = {
        state: document.getElementById("player").getAttribute("data-playback-state"),
        time: document.getElementById("player-time").textContent,
        seekDisabled: document.getElementById("player-seek").disabled,
        durationKnown: Number.isFinite(audio.duration)
      };
    }, { once: true });
    return true;
  `);
  const playButtons = await elements("button[data-play-track]");
  assert.equal(playButtons.length, 2);
  await clickElement(playButtons[0]);
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-playback-state") === "playing" && document.getElementById("player-track").textContent === "First Track";`,
    "first Track playing",
  );
  await waitForScript(`return window.__loadingSnapshot !== null;`, "loading event snapshot");
  const loading = await execute(`return window.__loadingSnapshot;`);
  assert.equal(loading.state, "loading");
  assert.equal(loading.durationKnown, false);
  assert.match(loading.time, /\/ --:--$/);
  assert.equal(loading.seekDisabled, true);

  state = await snapshotPlayer();
  assert.equal(state.title, "First Track");
  assert.equal(state.skipDisabled, false);
  assert.match(state.sessionId, /^session-/);
  assert.match(state.trackPlaybackId, /^playback-/);
  assert.equal(state.queueState, "ready");
  assert.equal(state.queueTrackIds.split(",").length, 2);
  assert.equal(state.artists, "Browser Artist");
  assert.equal(state.album, "Browser Album");
  assert.equal(state.thumbnail, "BA");
  assert.equal(state.thumbnailSvg, true);
  assert.ok(state.audio.duration >= 7.5, `Unexpected fixture duration: ${state.audio.duration}`);
  assert.ok(state.seekMax >= 7.5);
  assert.equal(state.seekDisabled, false);
  assert.match(state.seekValueText, /elapsed of/);

  await execute(`
    window.__elapsedStart = document.getElementById("player-audio").currentTime;
    window.__elapsedLabel = document.getElementById("player-time").textContent;
    return true;
  `);
  await waitForScript(
    `return document.getElementById("player-audio").currentTime > window.__elapsedStart + 0.25 && document.getElementById("player-time").textContent !== window.__elapsedLabel;`,
    "elapsed time and its visible label to advance",
    5000,
  );
  state = await snapshotPlayer();
  assert.notEqual(state.time, await execute(`return window.__elapsedLabel;`));
  assert.ok(state.seekValue > 0);
  assert.match(state.status, /Playing First Track/);
  assert.equal(state.toggle, "Pause");
  assert.equal(state.toggleIcon, "pause");

  await click("#player-toggle");
  await waitForScript(
    `return document.getElementById("player-audio").paused && document.getElementById("player").getAttribute("data-playback-state") === "paused";`,
    "paused state",
  );
  state = await snapshotPlayer();
  assert.match(state.status, /Paused First Track/);
  assert.equal(state.toggle, "Play");
  assert.equal(state.toggleIcon, "play");

  const pausedAt = state.audio.currentTime;
  const seek = await element("#player-seek");
  await sendKeys(seek, "\uE014");
  await waitForScript(
    `return document.getElementById("player-audio").currentTime > ${pausedAt};`,
    "keyboard seek",
  );
  state = await snapshotPlayer();
  assert.equal(state.state, "paused");
  assert.ok(state.seekValue > pausedAt);
  assert.match(state.seekValueText, /elapsed of/);

  const secondUrl = await driver(
    "GET",
    `/session/${sessionId}/element/${playButtons[1]}/attribute/data-track-url`,
  );
  await clickElement(playButtons[1]);
  state = await snapshotPlayer();
  assert.equal(state.title, "Second Track");
  assert.equal(state.artists, "Browser Artist");
  assert.equal(state.album, "Browser Album");
  assert.equal(state.thumbnail, "BA");
  assert.equal(state.thumbnailSvg, true);
  assert.ok(state.audio.currentTime < pausedAt, "switching Tracks must reset elapsed time");
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-playback-state") === "playing" && document.getElementById("player-track").textContent === "Second Track";`,
    "second Track playing",
  );
  state = await snapshotPlayer();
  assert.ok(state.audio.src.endsWith(secondUrl));

  await execute(`
    window.__persistentPlayer = document.getElementById("player");
    window.__persistentAudio = document.getElementById("player-audio");
    window.__beforeHtmxTime = window.__persistentAudio.currentTime;
    return true;
  `);
  const secondTrackPath = secondUrl.replace(/\/audio$/, "");
  await click(`a[href="${secondTrackPath}"]`);
  await waitForScript(
    `return location.pathname === ${JSON.stringify(secondTrackPath)} && document.querySelector("#content h1")?.textContent === "Second Track";`,
    "HTMX Track navigation",
  );
  assert.equal(
    await execute(
      `return window.__persistentPlayer === document.getElementById("player") && window.__persistentAudio === document.getElementById("player-audio");`,
    ),
    true,
    "HTMX navigation must not remount the player or audio element",
  );
  state = await snapshotPlayer();
  assert.equal(state.title, "Second Track");
  assert.equal(state.thumbnail, "BA");
  assert.equal(state.thumbnailSvg, true);
  assert.ok(state.audio.currentTime >= await execute(`return window.__beforeHtmxTime;`));

  await driver("POST", `/session/${sessionId}/window/rect`, { width: 360, height: 640 });
  const layout = await execute(`
    const player = document.getElementById("player");
    const playerRect = player.getBoundingClientRect();
    const toggleRect = document.getElementById("player-toggle").getBoundingClientRect();
    const thumbnailRect = document.getElementById("player-thumbnail").getBoundingClientRect();
    const seekRect = document.getElementById("player-seek").getBoundingClientRect();
    return {
      clientWidth: player.clientWidth,
      scrollWidth: player.scrollWidth,
      left: playerRect.left,
      right: playerRect.right,
      viewport: window.innerWidth,
      toggleWidth: toggleRect.width,
      toggleLeft: toggleRect.left,
      toggleRight: toggleRect.right,
      thumbnailWidth: thumbnailRect.width,
      thumbnailRight: thumbnailRect.right,
      seekWidth: seekRect.width,
      seekRight: seekRect.right
    };
  `);
  assert.ok(layout.scrollWidth <= layout.clientWidth + 1, JSON.stringify(layout));
  assert.ok(layout.left >= -1 && layout.right <= layout.viewport + 1, JSON.stringify(layout));
  assert.ok(layout.toggleWidth > 0 && layout.toggleRight <= layout.right + 1);
  assert.ok(layout.thumbnailWidth > 0 && layout.thumbnailRight <= layout.toggleLeft + 1, JSON.stringify(layout));
  assert.ok(layout.seekWidth > 0 && layout.seekRight <= layout.right + 1);

  const sessionBeforeExhaustion = await execute(
    `return document.getElementById("player").getAttribute("data-session-id");`,
  );
  const playbackBeforeExhaustion = await execute(
    `return document.getElementById("player").getAttribute("data-track-playback-id");`,
  );
  await sendKeys(await element("#player-seek"), "\uE010");
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-playback-state") === "ended" && document.getElementById("player").getAttribute("data-queue-exhausted") === "true";`,
    "final Album Track Queue exhaustion",
  );
  state = await snapshotPlayer();
  assert.equal(state.title, "Second Track");
  assert.match(state.status, /Playback Queue exhausted.*Second Track/);
  assert.equal(state.toggle, "Replay");
  assert.equal(state.toggleDisabled, false, "Replay may start a new Session");
  assert.equal(state.skipDisabled, true);
  assert.equal(state.seekDisabled, true, "exhausted media must not be seekable");
  assert.equal(state.audio.paused, true, "natural exhaustion must leave audio paused");
  assert.equal(state.sessionId, "");
  assert.equal(state.queueTrackIds, "");
  assert.ok(Math.abs(state.audio.currentTime - state.audio.duration) < 0.2);

  await click("#player-toggle");
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-queue-state") === "ready" && document.getElementById("player").getAttribute("data-playback-state") === "playing";`,
    "Replay starting a new Track-only Session",
  );
  assert.notEqual(
    await execute(`return document.getElementById("player").getAttribute("data-session-id");`),
    sessionBeforeExhaustion,
  );
  assert.notEqual(
    await execute(`return document.getElementById("player").getAttribute("data-track-playback-id");`),
    playbackBeforeExhaustion,
  );
  assert.equal(await execute(`return document.getElementById("player").getAttribute("data-selection-kind");`), "track");
  assert.equal((await snapshotPlayer()).title, "Second Track");
  assert.ok((await snapshotPlayer()).audio.currentTime < 1, "Replay must not resume the exhausted Track Playback");
  const recommendationRequests = await execute(
    `return performance.getEntriesByType("resource").filter((entry) => new URL(entry.name).pathname === "/api/recommendations/local").length;`,
  );
  assert.equal(recommendationRequests, 0, "Track clicks and Replay must not request recommendations");

  await rm(secondFile);
  await click("button[data-play-track]");
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-playback-state") === "error";`,
    "missing-file error state",
  );
  state = await snapshotPlayer();
  assert.equal(state.title, "Second Track");
  assert.equal(state.artists, "Browser Artist");
  assert.equal(state.album, "Browser Album");
  assert.equal(state.thumbnail, "BA");
  assert.equal(state.thumbnailSvg, true);
  assert.match(state.status, /Playback error/);
  assert.equal(state.errorVisible, true);
  assert.ok(state.error.length > 0);
  assert.equal(state.seekDisabled, true);
  assert.equal(state.toggle, "Retry");
  assert.equal(state.toggleDisabled, false);

  await execute(`
    const status = document.getElementById("player-status");
    const error = document.getElementById("player-error");
    status.textContent = "Playback error — " + "Second Track with an exceptionally long title ".repeat(8);
    error.textContent = "The Track file could not be loaded. ".repeat(12) + "Retry after restoring the Media File.";
    error.hidden = false;
    document.getElementById("player").scrollTop = 0;
    return true;
  `);
  const errorLayout = await execute(`
    const player = document.getElementById("player");
    const playerRect = player.getBoundingClientRect();
    const toggleRect = document.getElementById("player-toggle").getBoundingClientRect();
    return {
      clientWidth: player.clientWidth,
      scrollWidth: player.scrollWidth,
      height: playerRect.height,
      top: playerRect.top,
      bottom: playerRect.bottom,
      viewportWidth: window.innerWidth,
      viewportHeight: window.innerHeight,
      mainPadding: parseFloat(getComputedStyle(document.getElementById("content")).paddingBottom),
      toggleTop: toggleRect.top,
      toggleBottom: toggleRect.bottom,
      scrollHeight: player.scrollHeight,
      clientHeight: player.clientHeight
    };
  `);
  assert.ok(errorLayout.scrollWidth <= errorLayout.clientWidth + 1, JSON.stringify(errorLayout));
  assert.ok(errorLayout.top >= -1 && errorLayout.bottom <= errorLayout.viewportHeight + 1, JSON.stringify(errorLayout));
  assert.ok(errorLayout.height <= 300, JSON.stringify(errorLayout));
  assert.ok(errorLayout.mainPadding + 1 >= errorLayout.height, JSON.stringify(errorLayout));
  assert.ok(errorLayout.toggleTop >= errorLayout.top - 1 && errorLayout.toggleBottom <= errorLayout.bottom + 1, JSON.stringify(errorLayout));
  const scrolledError = await execute(`
    const player = document.getElementById("player");
    player.scrollTop = player.scrollHeight;
    const playerRect = player.getBoundingClientRect();
    const errorRect = document.getElementById("player-error").getBoundingClientRect();
    return {
      scrollTop: player.scrollTop,
      errorTop: errorRect.top,
      errorBottom: errorRect.bottom,
      playerTop: playerRect.top,
      playerBottom: playerRect.bottom
    };
  `);
  assert.ok(scrolledError.scrollTop > 0, JSON.stringify({ errorLayout, scrolledError }));
  assert.ok(
    scrolledError.errorTop >= scrolledError.playerTop - 1 && scrolledError.errorBottom <= scrolledError.playerBottom + 1,
    JSON.stringify(scrolledError),
  );

  await click("#nav-toggle");
  await waitForScript(`return document.body.classList.contains("nav-open");`, "mobile navigation with long player error");
  const sidebarClearance = await execute(`
    const sidebar = document.getElementById("sidebar");
    sidebar.scrollTop = sidebar.scrollHeight;
    const lastLinkRect = sidebar.querySelector(".host-tools-nav a:last-child").getBoundingClientRect();
    const playerRect = document.getElementById("player").getBoundingClientRect();
    return {
      lastLinkBottom: lastLinkRect.bottom,
      playerTop: playerRect.top,
      playerHeight: playerRect.height,
      scrollTop: sidebar.scrollTop,
      scrollHeight: sidebar.scrollHeight,
      clientHeight: sidebar.clientHeight
    };
  `);
  assert.ok(sidebarClearance.scrollTop > 0, JSON.stringify(sidebarClearance));
  assert.ok(sidebarClearance.lastLinkBottom <= sidebarClearance.playerTop + 1, JSON.stringify(sidebarClearance));
  await sendKeys(await element(".sidebar-nav a"), "\uE00C");
  await waitForScript(`return !document.body.classList.contains("nav-open");`, "mobile navigation Escape dismissal");
  assert.equal(
    await execute(`return document.activeElement === document.getElementById("nav-toggle") && document.getElementById("sidebar").hasAttribute("inert");`),
    true,
  );

  const outbound = await execute(`
    return performance.getEntriesByType("resource")
      .map((entry) => entry.name)
      .filter((url) => new URL(url).origin !== location.origin);
  `);
  assert.deepEqual(outbound, [], "player must not request outbound resources");

  const rawEventResponse = await fetch(`${baseUrl}/api/play-events`);
  assert.equal(rawEventResponse.status, 404, "raw Play Events must remain removed");
  const fullListens = await (await fetch(`${baseUrl}/api/full-listens`)).json();
  assert.ok(Array.isArray(fullListens.full_listens));
  const browserApiRequests = await execute(`
    return performance.getEntriesByType("resource")
      .map((entry) => entry.name)
      .filter((url) => url.includes("/api/"));
  `);
  assert.ok(!browserApiRequests.some((url) => url.includes("/api/play-events")));

  console.log("Player status browser verification passed (Firefox + real binary + fixture-derived Ogg audio, immediate stale-data Track fallback and exhaustion).");
} catch (error) {
  console.error(error.stack || error);
  if (appLog) console.error(`App output:\n${appLog}`);
  if (driverLog) console.error(`Geckodriver output:\n${driverLog}`);
  process.exitCode = 1;
} finally {
  if (sessionId && driverPort) {
    try {
      await driver("DELETE", `/session/${sessionId}`);
    } catch {
      // Best-effort cleanup.
    }
  }
  await stop(driverProcess);
  await stop(appProcess);
  if (tempDir) {
    await rm(tempDir, { recursive: true, force: true });
  }
}
