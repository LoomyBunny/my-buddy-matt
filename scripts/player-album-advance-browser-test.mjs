#!/usr/bin/env node
// Real-browser coverage for individual Track continuation on an Album page.
// Requires Firefox, geckodriver, ffmpeg, Node.js 22+, and a debug binary.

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
    child.stderr.on("data", (chunk) => { stderr += chunk; });
    child.on("error", reject);
    child.on("exit", (code) => {
      if (code === 0) resolve();
      else reject(new Error(`${command} exited with ${code}:\n${stderr}`));
    });
  });
}

function launch(command, args, env = {}) {
  const child = spawn(command, args, {
    env: { ...process.env, ...env },
    stdio: ["ignore", "ignore", "pipe"],
  });
  child.on("error", (error) => console.error(`Failed to launch ${command}: ${error.message}`));
  return child;
}

async function stop(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  child.kill("SIGTERM");
  await Promise.race([once(child, "exit"), delay(2000)]);
  if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
}

async function waitForHttp(url, predicate, description, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  let lastError;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(url);
      const body = await response.text();
      if (predicate(response, body)) return body;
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
  const webdriverError = typeof payload.value?.error === "string" &&
    typeof payload.value?.message === "string" &&
    typeof payload.value?.stacktrace === "string";
  if (!response.ok || webdriverError) {
    throw new Error(`WebDriver ${method} ${route} failed (${response.status}): ${JSON.stringify(payload)}`);
  }
  return payload.value;
}

async function execute(script) {
  return driver("POST", `/session/${sessionId}/execute/sync`, { script, args: [] });
}

async function element(selector) {
  const result = await driver("POST", `/session/${sessionId}/element`, {
    using: "css selector",
    value: selector,
  });
  return result[ELEMENT_KEY];
}

async function click(selector) {
  const id = await element(selector);
  await driver("POST", `/session/${sessionId}/element/${id}/click`, {});
}

async function waitForScript(script, description, timeoutMs = 10000) {
  const deadline = Date.now() + timeoutMs;
  let lastError;
  while (Date.now() < deadline) {
    try {
      if (await execute(script)) return;
    } catch (error) {
      lastError = error;
    }
    await delay(50);
  }
  let state;
  try { state = await snapshotPlayer(); } catch { /* Preserve the timeout. */ }
  throw new Error(`Timed out waiting for ${description}: ${lastError || "condition was false"}\n${JSON.stringify(state, null, 2)}`);
}

async function snapshotPlayer() {
  return execute(`
    const player = document.getElementById("player");
    const audio = document.getElementById("player-audio");
    if (!player || !audio) return null;
    return {
      state: player.getAttribute("data-playback-state"),
      title: document.getElementById("player-track").textContent,
      sessionId: player.getAttribute("data-session-id"),
      playbackId: player.getAttribute("data-track-playback-id"),
      selectionKind: player.getAttribute("data-selection-kind"),
      queueIds: player.getAttribute("data-queue-track-ids").split(",").filter(Boolean).map(Number),
      queueIndex: Number(player.getAttribute("data-queue-index")),
      queueExhausted: player.getAttribute("data-queue-exhausted") === "true",
      upNextState: player.getAttribute("data-up-next-state"),
      genreState: player.getAttribute("data-genre-continuation-state"),
      paused: audio.paused,
      currentTime: audio.currentTime,
      duration: Number.isFinite(audio.duration) ? audio.duration : null
    };
  `);
}

function linkHref(html, text) {
  const escaped = text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const match = html.match(new RegExp(`<a href="([^"]+)"[^>]*>${escaped}</a>`));
  assert.ok(match, `Could not find link for ${text}`);
  return match[1];
}

async function makeTrack(
  destination,
  title,
  trackNumber,
  album = "Browser Album",
  genre = "Rock",
) {
  await run(FFMPEG, [
    "-v", "error",
    "-y",
    "-stream_loop", "15",
    "-i", FIXTURE,
    "-t", "2",
    "-map_metadata", "-1",
    "-c:a", "libvorbis",
    "-metadata", `title=${title}`,
    "-metadata", "artist=Browser Artist",
    "-metadata", `album=${album}`,
    "-metadata", "album_artist=Browser Artist",
    "-metadata", `track=${trackNumber}`,
    "-metadata", `genre=${genre}`,
    destination,
  ]);
}

async function seekNearEnd() {
  await execute(`
    const audio = document.getElementById("player-audio");
    audio.currentTime = Math.max(0, audio.duration - 0.1);
    return true;
  `);
}

async function upNextRequestCount() {
  return execute(`
    return performance.getEntriesByType("resource").filter((entry) =>
      new URL(entry.name).pathname.endsWith("/up-next")
    ).length;
  `);
}

try {
  await Promise.all([access(BIN), access(FIXTURE)]);
  await mkdir("/tmp/opencode", { recursive: true });
  tempDir = await mkdtemp(path.join("/tmp/opencode", "player-album-advance-"));
  const musicDir = path.join(tempDir, "music");
  const dataDir = path.join(tempDir, "data");
  await mkdir(musicDir);
  await mkdir(dataDir);
  await makeTrack(path.join(musicDir, "one.ogg"), "Album Track One", 1, "Browser Album", "Jazz");
  await makeTrack(path.join(musicDir, "two.ogg"), "Album Track Two", 2);
  await makeTrack(path.join(musicDir, "three.ogg"), "Album Track Three", 3);
  await makeTrack(path.join(musicDir, "radio.ogg"), "Radio Track", 1, "Radio Album", "Rock");
  await makeTrack(path.join(musicDir, "jazz.ogg"), "Jazz Track", 1, "Jazz Album", "Jazz");
  for (let first = 1; first <= 52; first += 8) {
    await Promise.all(Array.from({ length: Math.min(8, 53 - first) }, (_, offset) => {
      const number = first + offset;
      const padded = String(number).padStart(2, "0");
      return makeTrack(
        path.join(musicDir, `window-${padded}.ogg`),
        `Window Track ${padded}`,
        number,
        "Window Album",
        "Window",
      );
    }));
  }

  const appPort = await freePort();
  const baseUrl = `http://127.0.0.1:${appPort}`;
  appProcess = launch(BIN, [], {
    DATA_DIR: dataDir,
    MUSIC_DIR: musicDir,
    PORT: String(appPort),
  });
  appProcess.stderr.on("data", (chunk) => { appLog += chunk; });
  await waitForHttp(`${baseUrl}/healthz`, (response) => response.status === 200, "app readiness");
  await waitForHttp(
    `${baseUrl}/library/fragment`,
    (response, body) => response.status === 200 && body.includes('data-scan-state="completed"'),
    "Library scan",
  );

  const library = await (await fetch(`${baseUrl}/library`)).text();
  const artistPath = linkHref(library, "Browser Artist");
  const artistPage = await (await fetch(`${baseUrl}${artistPath}`)).text();
  const albumPath = linkHref(artistPage, "Browser Album");
  const windowAlbumPath = linkHref(artistPage, "Window Album");

  driverPort = await freePort();
  driverProcess = launch(GECKODRIVER, ["--host", "127.0.0.1", "--port", String(driverPort)]);
  driverProcess.stderr.on("data", (chunk) => { driverLog += chunk; });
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
            "media.volume_scale": "0.0",
          },
        },
      },
    },
  });
  sessionId = session.sessionId;
  await driver("POST", `/session/${sessionId}/timeouts`, {
    pageLoad: 15000,
    script: 10000,
    implicit: 0,
  });
  await driver("POST", `/session/${sessionId}/url`, { url: `${baseUrl}${albumPath}` });
  await waitForScript(
    `return document.readyState === "complete" && document.querySelectorAll(".album [data-play-track]").length === 3;`,
    "Album page",
  );

  const trackIds = await execute(`
    return Array.from(document.querySelectorAll(".album [data-play-track]"))
      .map((button) => Number(button.getAttribute("data-track-id")));
  `);
  assert.equal(trackIds.length, 3);
  const [firstId, secondId, thirdId] = trackIds;
  await execute(`
    const originalFetch = window.fetch.bind(window);
    window.genreRequests = [];
    window.fetch = function (input, options) {
      const raw = typeof input === "string" ? input : input.url;
      if (new URL(raw, location.origin).pathname.endsWith("/genre-continuation")) {
        window.genreRequests.push(JSON.parse(options.body));
      }
      return originalFetch(input, options);
    };
    return true;
  `);
  await click(`.album [data-play-track][data-track-id="${secondId}"]`);
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-playback-state") === "playing" && document.getElementById("player-track").textContent === "Album Track Two";`,
    "selected Album Track playing",
  );

  let state = await snapshotPlayer();
  assert.equal(state.selectionKind, "track");
  assert.deepEqual(state.queueIds, [secondId, thirdId]);
  assert.equal(state.queueIndex, 0);
  assert.equal(state.upNextState, "disabled");
  assert.equal(await upNextRequestCount(), 0, "Album continuation must not read Up Next");
  const sessionIdBeforeAdvance = state.sessionId;
  let playbackIdBeforeAdvance = state.playbackId;

  await seekNearEnd();
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-playback-state") === "playing" && document.getElementById("player-track").textContent === "Album Track Three";`,
    "automatic advance to the next Album Track",
  );
  state = await snapshotPlayer();
  assert.equal(state.sessionId, sessionIdBeforeAdvance, "auto-play must retain the Session");
  assert.notEqual(state.playbackId, playbackIdBeforeAdvance, "auto-play needs a new Track Playback");
  assert.deepEqual(state.queueIds, [secondId, thirdId]);
  assert.equal(state.queueIndex, 1);
  playbackIdBeforeAdvance = state.playbackId;

  await seekNearEnd();
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-playback-state") === "playing" && document.getElementById("player-track").textContent === "Radio Track" && document.getElementById("player").getAttribute("data-genre-continuation-state") === "ready";`,
    "same-genre continuation after the Album Queue with prefetch settled",
  );
  state = await snapshotPlayer();
  assert.equal(state.sessionId, sessionIdBeforeAdvance, "Genre continuation must retain the Session");
  assert.notEqual(state.playbackId, playbackIdBeforeAdvance, "Genre continuation needs a new Track Playback");
  assert.equal(state.queueIds.length, 1, "Continuation Queue should be bounded to its current Track");
  const radioId = state.queueIds[0];
  assert.equal(state.genreState, "ready");
  assert.equal(await upNextRequestCount(), 0, "Genre continuation must not read or refill prepared Up Next");

  let genreRequests = await execute(`return window.genreRequests;`);
  assert.ok(
    genreRequests.length >= 1 && genreRequests.length <= 2,
    `Unexpected continuation request count: ${JSON.stringify(genreRequests)}`,
  );
  assert.equal(genreRequests[0].after_track_id, thirdId);
  assert.ok(genreRequests[0].exclude_track_ids.includes(secondId));
  assert.ok(genreRequests[0].exclude_track_ids.includes(thirdId));
  assert.ok(!genreRequests[0].exclude_track_ids.includes(radioId));

  await waitForScript(
    `return window.genreRequests.length >= 2 && document.getElementById("player-track").textContent === "Radio Track";`,
    "next continuation prefetch during Radio Track playback",
  );
  genreRequests = await execute(`return window.genreRequests;`);
  assert.equal(genreRequests.length, 2);
  assert.equal(genreRequests[1].after_track_id, radioId);
  assert.ok(genreRequests[1].exclude_track_ids.includes(radioId));
  assert.ok(genreRequests[1].exclude_track_ids.length <= 50);
  assert.equal(new Set(genreRequests[1].exclude_track_ids).size, genreRequests[1].exclude_track_ids.length);

  await seekNearEnd();
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-queue-exhausted") === "true";`,
    "Genre continuation exhaustion after all Rock Tracks were played",
  );
  state = await snapshotPlayer();
  assert.equal(state.title, "Radio Track", "Jazz Track must not match the Rock anchor");
  assert.equal(state.sessionId, "");
  assert.deepEqual(state.queueIds, []);
  assert.equal(state.paused, true);
  assert.equal(state.upNextState, "closed");
  assert.equal(state.genreState, "exhausted");
  assert.equal((await execute(`return window.genreRequests;`)).length, 2, "A prefetched empty result must not cause another request");
  assert.equal(await upNextRequestCount(), 0, "Album exhaustion must not read or refill Up Next");

  // Track buttons outside the dedicated Album page retain their existing
  // single-Track selection and prepared Up Next behavior.
  await driver("POST", `/session/${sessionId}/url`, { url: `${baseUrl}/tracks/${firstId}` });
  await waitForScript(
    `return document.readyState === "complete" && Boolean(document.querySelector(".track-detail [data-play-track]"));`,
    "Track detail page",
  );
  await execute(`
    const originalFetch = window.fetch.bind(window);
    window.fetch = function (input, options) {
      const raw = typeof input === "string" ? input : input.url;
      if (new URL(raw, location.origin).pathname.endsWith("/up-next")) {
        return new Promise(function () {});
      }
      return originalFetch(input, options);
    };
    return true;
  `);
  await click(".track-detail [data-play-track]");
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-playback-state") === "playing" && document.getElementById("player-track").textContent === "Album Track One";`,
    "non-Album Track selection",
  );
  state = await snapshotPlayer();
  assert.equal(state.selectionKind, "track");
  assert.deepEqual(state.queueIds, [firstId]);
  assert.equal(state.upNextState, "loading");

  // Fifty-two starts prove actual rolling eviction, not just a length check.
  // Tracks 1 and 2 leave the window and become eligible again; Track 3 stays
  // excluded for the first continuation and leaves on the following prefetch.
  await driver("POST", `/session/${sessionId}/url`, { url: `${baseUrl}${windowAlbumPath}` });
  await waitForScript(
    `return document.readyState === "complete" && document.querySelectorAll(".album [data-play-track]").length === 52;`,
    "52-Track rolling-window Album",
  );
  const windowTracks = await execute(`
    return Array.from(document.querySelectorAll(".album [data-play-track]")).map((button) => ({
      id: Number(button.getAttribute("data-track-id")),
      title: button.getAttribute("data-track-title")
    }));
  `);
  const windowIds = windowTracks.map((track) => track.id);
  assert.equal(windowIds.length, 52);
  await execute(`
    const originalFetch = window.fetch.bind(window);
    window.genreRequests = [];
    window.fetch = function (input, options) {
      const raw = typeof input === "string" ? input : input.url;
      if (new URL(raw, location.origin).pathname.endsWith("/genre-continuation")) {
        window.genreRequests.push(JSON.parse(options.body));
      }
      return originalFetch(input, options);
    };
    return true;
  `);
  await click(`.album [data-play-track][data-track-id="${windowIds[0]}"]`);
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-playback-state") === "playing" && document.getElementById("player-track").textContent === "Window Track 01";`,
    "rolling-window playback start",
  );
  state = await snapshotPlayer();
  const windowSession = state.sessionId;
  assert.deepEqual(state.queueIds, windowIds);
  assert.equal(state.upNextState, "disabled");

  for (let index = 1; index < windowIds.length; index += 1) {
    await click("#player-skip");
    await waitForScript(
      `return document.getElementById("player").getAttribute("data-queue-index") === "${index}" && document.getElementById("player-track").textContent === ${JSON.stringify(windowTracks[index].title)};`,
      `rolling-window skip ${index}`,
    );
  }
  state = await snapshotPlayer();
  assert.equal(state.queueIndex, 51);
  const finalWindowPlayback = state.playbackId;
  await click("#player-skip");
  await waitForScript(
    `return window.genreRequests.length >= 1 && document.getElementById("player").getAttribute("data-playback-state") === "playing" && document.getElementById("player").getAttribute("data-queue-track-ids").split(",").filter(Boolean).length === 1;`,
    "continuation after rolling-window eviction",
    15000,
  );
  state = await snapshotPlayer();
  const continuedId = state.queueIds[0];
  assert.ok(
    windowIds.slice(0, 2).includes(continuedId),
    `Expected an evicted Track to be eligible again: ${JSON.stringify({ continuedId, windowIds: windowIds.slice(0, 3) })}`,
  );
  assert.notEqual(state.playbackId, finalWindowPlayback);
  assert.equal(state.sessionId, windowSession);

  let windowRequests = await execute(`return window.genreRequests;`);
  const firstWindowRequest = windowRequests[0];
  assert.equal(firstWindowRequest.after_track_id, windowIds.at(-1));
  assert.equal(firstWindowRequest.exclude_track_ids.length, 50);
  assert.deepEqual(
    new Set(firstWindowRequest.exclude_track_ids),
    new Set(windowIds.slice(2)),
    "Tracks 1 and 2 must be evicted while Tracks 3–52 remain excluded",
  );

  await waitForScript(`return window.genreRequests.length >= 2;`, "rolling-window following prefetch");
  windowRequests = await execute(`return window.genreRequests;`);
  const secondWindowRequest = windowRequests[1];
  assert.equal(secondWindowRequest.after_track_id, continuedId);
  assert.equal(secondWindowRequest.exclude_track_ids.length, 50);
  assert.deepEqual(
    new Set(secondWindowRequest.exclude_track_ids),
    new Set(windowIds.slice(3).concat(continuedId)),
    "The next prefetch must evict Track 3 and retain the continued Track",
  );
  assert.equal(await upNextRequestCount(), 0, "Rolling continuation must not read prepared Up Next");

  console.log("Album advance browser verification passed: selected-Track suffix Queue, automatic next-Track playback, same-Session genre continuation, prefetch, actual 52-Track rolling eviction and reuse, clean exhaustion, no prepared Up Next continuation, and unchanged non-Album Track selection.");
} catch (error) {
  console.error(error.stack || error);
  if (appLog) console.error(`App output:\n${appLog}`);
  if (driverLog) console.error(`Geckodriver output:\n${driverLog}`);
  process.exitCode = 1;
} finally {
  if (sessionId && driverPort) {
    try { await driver("DELETE", `/session/${sessionId}`); } catch { /* Best-effort cleanup. */ }
  }
  await stop(driverProcess);
  await stop(appProcess);
  if (tempDir) await rm(tempDir, { recursive: true, force: true });
}
