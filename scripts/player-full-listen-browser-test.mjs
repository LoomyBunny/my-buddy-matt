#!/usr/bin/env node
// Focused issue #15 acceptance coverage using Firefox, the real binary, and
// fixture-derived Ogg audio. Prepared reads are forced stale so this suite
// isolates Full Listen behavior on the immediate context-only fallback.
// Issue #21's companion suite covers ready prepared Queues. No npm packages.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { access, mkdir, mkdtemp, rename, rm } from "node:fs/promises";
import http from "node:http";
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
let proxyServer;
let driverPort;
let sessionId;
let appLog = "";
let driverLog = "";
let dropFullListenResponses = 0;
const requests = [];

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

async function waitForNode(predicate, description, timeoutMs = 10000) {
  const deadline = Date.now() + timeoutMs;
  let lastError;
  while (Date.now() < deadline) {
    try {
      const value = await predicate();
      if (value) return value;
    } catch (error) {
      lastError = error;
    }
    await delay(50);
  }
  throw new Error(`Timed out waiting for ${description}${lastError ? `: ${lastError}` : ""}`);
}

async function driver(method, route, body) {
  const response = await fetch(`http://127.0.0.1:${driverPort}${route}`, {
    method,
    headers: body === undefined ? undefined : { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const payload = await response.json();
  const webdriverError = typeof payload.value?.error === "string" &&
    typeof payload.value?.message === "string" && typeof payload.value?.stacktrace === "string";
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
  await execute(`
    const target = document.querySelector(${JSON.stringify(selector)});
    if (target && !target.closest("#player")) {
      target.scrollIntoView({ block: "center", behavior: "instant" });
    }
    return true;
  `);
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
  let snapshot;
  try { snapshot = await playerState(); } catch { /* Preserve the original error. */ }
  throw new Error(`Timed out waiting for ${description}: ${lastError || "condition was false"}\n${JSON.stringify(snapshot, null, 2)}`);
}

async function playerState() {
  return execute(`
    const player = document.getElementById("player");
    const audio = document.getElementById("player-audio");
    if (!player || !audio) return null;
    return {
      state: player.getAttribute("data-playback-state"),
      status: document.getElementById("player-status").textContent,
      title: document.getElementById("player-track").textContent,
      sessionId: player.getAttribute("data-session-id"),
      playbackId: player.getAttribute("data-track-playback-id"),
      selectionKind: player.getAttribute("data-selection-kind"),
      selectionId: Number(player.getAttribute("data-selection-id")),
      queueState: player.getAttribute("data-queue-state"),
      upNextState: player.getAttribute("data-up-next-state"),
      queueIds: player.getAttribute("data-queue-track-ids")
        .split(",").filter(Boolean).map(Number),
      queueIndex: Number(player.getAttribute("data-queue-index")),
      queueExhausted: player.getAttribute("data-queue-exhausted") === "true",
      listenedMs: Number(player.getAttribute("data-listened-ms")),
      fullListenState: player.getAttribute("data-full-listen-state"),
      skipDisabled: document.getElementById("player-skip").disabled,
      toggle: document.getElementById("player-toggle").getAttribute("data-action"),
      toggleDisabled: document.getElementById("player-toggle").disabled,
      seekDisabled: document.getElementById("player-seek").disabled,
      currentTime: audio.currentTime,
      duration: Number.isFinite(audio.duration) ? audio.duration : null,
      paused: audio.paused,
      ended: audio.ended,
      src: audio.src,
      volume: audio.volume,
      muted: audio.muted
    };
  `);
}

async function waitForPlaying(description = "Track playback") {
  await waitForScript(`
    const player = document.getElementById("player");
    return player.getAttribute("data-queue-state") === "ready" &&
      player.getAttribute("data-playback-state") === "playing" &&
      Boolean(player.getAttribute("data-session-id"));
  `, description, 15000);
  return playerState();
}

async function clickTrackImmediately(selector, trackId, description) {
  await execute(`
    const audio = document.getElementById("player-audio");
    if (window.__immediatePlaybackProbe?.audio === audio) return true;

    const probe = window.__immediatePlaybackProbe = { audio, active: null, records: [] };
    const pathFor = (value) => {
      if (!value) return "";
      try { return new URL(String(value), document.baseURI).pathname; }
      catch { return String(value); }
    };
    const record = (operation, url) => {
      if (probe.active) {
        probe.active.operations.push({ operation, path: pathFor(url) });
      }
    };

    const srcDescriptor = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, "src");
    Object.defineProperty(audio, "src", {
      configurable: true,
      enumerable: srcDescriptor.enumerable,
      get() { return srcDescriptor.get.call(this); },
      set(value) {
        record("src", value);
        return srcDescriptor.set.call(this, value);
      },
    });
    for (const method of ["load", "play"]) {
      const original = audio[method].bind(audio);
      audio[method] = function (...args) {
        record(method, audio.src);
        return original(...args);
      };
    }
    const originalFetch = window.fetch.bind(window);
    window.fetch = function (...args) {
      const input = args[0];
      record("fetch", typeof input === "string" ? input : input?.url);
      return originalFetch(...args);
    };

    // Capture before the app's handlers and snapshot afterwards. Operations
    // deferred to a Promise or timer fall outside this dispatch record.
    document.addEventListener("click", function (event) {
      const trigger = event.target.closest?.("[data-play-track], #player-toggle");
      if (trigger) probe.active = { operations: [] };
    }, true);
    document.addEventListener("click", function () {
      if (!probe.active) return;
      probe.records.push(probe.active);
      probe.active = null;
    });
    return true;
  `);

  const recordIndex = await execute(`return window.__immediatePlaybackProbe.records.length;`);
  await click(selector);
  const record = await execute(
    `return window.__immediatePlaybackProbe.records[${recordIndex}] || null;`,
  );
  assert.ok(record, `${description}: click dispatch was not observed`);
  const expectedPath = `/tracks/${trackId}/audio`;
  const selected = record.operations
    .map((operation, index) => ({ ...operation, index }))
    .filter((operation) => operation.path === expectedPath);
  const srcIndex = selected.findIndex((operation) => operation.operation === "src");
  const loadIndex = selected.findIndex((operation, index) =>
    operation.operation === "load" && index > srcIndex && srcIndex >= 0);
  const playIndex = selected.findIndex((operation, index) =>
    operation.operation === "play" && index > loadIndex && loadIndex >= 0);
  assert.ok(
    srcIndex >= 0 && loadIndex >= 0 && playIndex >= 0,
    `${description}: selected src/load/play must occur synchronously in the click dispatch: ${JSON.stringify(record)}`,
  );
  assert.equal(
    record.operations.some((operation) =>
      /^\/tracks\/\d+\/audio$/.test(operation.path) && operation.path !== expectedPath),
    false,
    `${description}: another Track's audio was requested: ${JSON.stringify(record)}`,
  );
  assert.equal(
    record.operations.some((operation) =>
      operation.operation === "fetch" && operation.path === "/api/recommendations/local"),
    false,
    `${description}: recommendations were requested in the click dispatch`,
  );
}

async function pausePlayback() {
  const state = await playerState();
  if (!state.paused) await click("#player-toggle");
  await waitForScript(`return document.getElementById("player-audio").paused;`, "paused playback");
  return playerState();
}

async function seekTo(seconds) {
  await execute(`
    const audio = document.getElementById("player-audio");
    audio.currentTime = ${Number(seconds)};
    return true;
  `);
  await waitForScript(`
    const audio = document.getElementById("player-audio");
    return !audio.seeking && Math.abs(audio.currentTime - ${Number(seconds)}) < 0.25;
  `, `seek to ${seconds}`);
}

async function setVolume(value) {
  await execute(`
    const slider = document.getElementById("player-volume");
    slider.value = String(${Number(value)});
    slider.dispatchEvent(new Event("input", { bubbles: true }));
    return true;
  `);
}

async function stopPeriodicSamplingForBoundary() {
  return execute(`
    if (!window.__boundaryStopTimeupdate) {
      window.__boundaryStopTimeupdate = function (event) {
        event.stopImmediatePropagation();
      };
      window.addEventListener("timeupdate", window.__boundaryStopTimeupdate, true);
    }
    for (let id = 0; id < 10000; id += 1) {
      window.clearInterval(id);
      if (typeof window.cancelAnimationFrame === "function") {
        window.cancelAnimationFrame(id);
      }
    }
    const audio = document.getElementById("player-audio");
    const player = document.getElementById("player");
    audio.playbackRate = 16;
    const listened = Number(player.getAttribute("data-listened-ms"));
    window.__boundaryTarget = audio.currentTime + Math.max(0, 4000 - listened) / 1000 + 0.08;
    return { before: listened, target: window.__boundaryTarget };
  `);
}

async function waitForBoundaryTarget() {
  await waitForScript(`
    const audio = document.getElementById("player-audio");
    const player = document.getElementById("player");
    return audio.currentTime >= window.__boundaryTarget &&
      Number(player.getAttribute("data-listened-ms")) < 4000;
  `, "real media crossing before the boundary sample", 15000);
}

function matchingRequests(prefix) {
  return requests.filter((request) => request.path.startsWith(prefix));
}

function upNextRequests() {
  return requests.filter((request) => /^\/api\/tracks\/\d+\/up-next$/.test(request.path));
}

function refillRequests() {
  return requests.filter((request) => request.method === "POST" &&
    /^\/api\/playback-sessions\/[^/]+\/up-next\/refill$/.test(request.path));
}

function fullListenRequests() {
  return requests.filter((request) => request.path.includes("/full-listen"));
}

function jsonBody(record, field = "body") {
  return JSON.parse(record[field]);
}

async function makeTrack(destination, title, album, trackNumber) {
  await run(FFMPEG, [
    "-v", "error", "-y", "-stream_loop", "15", "-i", FIXTURE,
    "-t", "8", "-map_metadata", "-1", "-c:a", "libvorbis",
    "-metadata", `title=${title}`,
    "-metadata", "artist=Browser Artist",
    "-metadata", `album=${album}`,
    "-metadata", "album_artist=Browser Artist",
    "-metadata", `track=${trackNumber}`,
    destination,
  ]);
}

function linkHref(html, text) {
  const escaped = text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const match = html.match(new RegExp(`<a href="([^"]+)"[^>]*>${escaped}</a>`));
  assert.ok(match, `Could not find link for ${text}`);
  return match[1];
}

async function startProxy(appPort) {
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on("data", (chunk) => chunks.push(chunk));
    req.on("end", () => {
      const body = Buffer.concat(chunks);
      const record = {
        index: requests.length,
        method: req.method,
        path: req.url,
        body: body.toString(),
        upstreamStatus: null,
        responseBody: null,
      };
      requests.push(record);
      const genreMatch = req.url.match(/^\/api\/tracks\/(\d+)\/genre-continuation$/);
      if (req.method === "POST" && genreMatch) {
        // Full Listen coverage uses context-only fallback Queues; genre
        // continuation has its own real-endpoint browser scenario.
        const request = JSON.parse(body.toString());
        const payload = Buffer.from(JSON.stringify({
          track: null,
          anchor_track_id: Number(genreMatch[1]),
          matched_genres: [],
          after_track_id: request.after_track_id,
          wrapped: false,
          exhausted: true,
        }));
        record.responseBody = payload.toString();
        res.writeHead(200, {
          "Content-Type": "application/json",
          "Content-Length": String(payload.length),
          Connection: "close",
        });
        res.end(payload);
        return;
      }
      const headers = { ...req.headers, host: `127.0.0.1:${appPort}`, connection: "close" };
      delete headers["content-length"];
      if (body.length > 0) headers["content-length"] = String(body.length);
      const upstream = http.request({
        host: "127.0.0.1",
        port: appPort,
        path: req.url,
        method: req.method,
        headers,
      }, (response) => {
        const responseChunks = [];
        response.on("data", (chunk) => responseChunks.push(chunk));
        response.on("end", () => {
          const responseBody = Buffer.concat(responseChunks);
          record.upstreamStatus = response.statusCode;
          record.responseBody = responseBody.toString();
          const upNextMatch = req.url.match(/^\/api\/tracks\/(\d+)\/up-next$/);
          if (upNextMatch) {
            // Keep this Full Listen suite deterministic and focused on the
            // immediate fallback. The dedicated Up Next suite exercises real
            // ready responses, ordering, filtering, and every player control.
            const stale = Buffer.from(JSON.stringify({
              status: "stale",
              anchor_track_id: Number(upNextMatch[1]),
              candidates: [],
              provenance: null,
              current_provenance: null,
            }));
            record.responseBody = stale.toString();
            res.writeHead(200, {
              "Content-Type": "application/json",
              "Content-Length": String(stale.length),
              Connection: "close",
            });
            res.end(stale);
            return;
          }
          if (req.url.includes("/full-listen") && dropFullListenResponses > 0) {
            dropFullListenResponses -= 1;
            const injected = Buffer.from(JSON.stringify({ error: "injected retry" }));
            res.writeHead(503, {
              "Content-Type": "application/json",
              "Content-Length": String(injected.length),
              Connection: "close",
            });
            res.end(injected);
            return;
          }
          const responseHeaders = { ...response.headers, connection: "close" };
          delete responseHeaders["transfer-encoding"];
          delete responseHeaders["keep-alive"];
          responseHeaders["content-length"] = String(responseBody.length);
          res.writeHead(response.statusCode, responseHeaders);
          res.end(responseBody);
        });
      });
      upstream.on("error", (error) => {
        res.writeHead(502, { "Content-Type": "text/plain", Connection: "close" });
        res.end(String(error));
      });
      upstream.end(body);
    });
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return server;
}

let appUrl;
let browserUrl;

async function api(pathname, expectedStatus = 200) {
  const response = await fetch(`${appUrl}${pathname}`);
  const body = await response.text();
  assert.equal(response.status, expectedStatus, `${pathname}: ${body}`);
  return body ? JSON.parse(body) : null;
}

try {
  await Promise.all([access(BIN), access(FIXTURE)]);
  await mkdir("/tmp/opencode", { recursive: true });
  tempDir = await mkdtemp(path.join("/tmp/opencode", "player-full-listen-"));
  const musicDir = path.join(tempDir, "music");
  const dataDir = path.join(tempDir, "data");
  await mkdir(musicDir);
  await mkdir(dataDir);
  await makeTrack(path.join(musicDir, "a1.ogg"), "Album A One", "Album A", 1);
  await makeTrack(path.join(musicDir, "a2.ogg"), "Album A Two", "Album A", 2);
  await makeTrack(path.join(musicDir, "b1.ogg"), "Album B One", "Album B", 1);
  await makeTrack(path.join(musicDir, "b2.ogg"), "Album B Two", "Album B", 2);

  const appPort = await freePort();
  appUrl = `http://127.0.0.1:${appPort}`;
  appProcess = launch(BIN, [], {
    DATA_DIR: dataDir,
    MUSIC_DIR: musicDir,
    PORT: String(appPort),
    // Prevent the filesystem watcher from invalidating the Mix cache mid-test.
    // This suite renames media files to exercise missing-file handling; the
    // default 250ms debounce would trigger a rescan that stales cached Mix
    // candidates before the Candidate-save assertions run.
    SCAN_EVENT_DEBOUNCE_MS: "60000",
    SCAN_RECONCILE_INTERVAL_SECS: "3600",
  });
  appProcess.stderr.on("data", (chunk) => { appLog += chunk; });
  await waitForHttp(`${appUrl}/healthz`, (response) => response.status === 200, "app readiness");
  await waitForHttp(
    `${appUrl}/library/fragment`,
    (response, body) => response.status === 200 && body.includes('data-scan-state="completed"'),
    "Library scan",
  );

  proxyServer = await startProxy(appPort);
  const proxyPort = proxyServer.address().port;
  browserUrl = `http://127.0.0.1:${proxyPort}`;
  const library = await (await fetch(`${appUrl}/library`)).text();
  const artistPath = linkHref(library, "Browser Artist");
  const artistPage = await (await fetch(`${appUrl}${artistPath}`)).text();
  const albumPath = linkHref(artistPage, "Album A");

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
  await driver("POST", `/session/${sessionId}/url`, { url: `${browserUrl}${albumPath}` });
  await waitForScript(`return document.readyState === "complete" && Boolean(document.getElementById("player"));`, "Album page");

  const albumTrackIds = await execute(`
    return Array.from(document.querySelectorAll("[data-play-track]"))
      .map((button) => Number(button.getAttribute("data-track-id")));
  `);
  assert.equal(albumTrackIds.length, 2);
  const [a1, a2] = albumTrackIds;
  const albumId = Number(await execute(`return document.querySelector("[data-play-album]").getAttribute("data-album-id");`));

  // Track-detail buttons immediately play a one-item Session. No recommendation
  // request or pre-playback Queue construction is permitted.
  await driver("POST", `/session/${sessionId}/url`, { url: `${browserUrl}/tracks/${a1}` });
  await waitForScript(`return document.readyState === "complete" && Boolean(document.querySelector(".track-detail [data-play-track]"));`, "Track detail");
  await clickTrackImmediately(`.track-detail [data-play-track]`, a1, "initial Track click");
  let state = await waitForPlaying("initial Track-only Session");
  assert.equal(state.selectionKind, "track");
  assert.equal(state.selectionId, a1);
  assert.equal(state.title, "Album A One");
  assert.equal(state.skipDisabled, false);
  assert.equal(state.seekDisabled, false);
  const initialQueue = [a1];
  assert.deepEqual(state.queueIds, initialQueue);
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);
  const firstAudio = requests.find((request) => /^\/tracks\/\d+\/audio/.test(request.path));
  assert.ok(firstAudio, "the selected Track audio must be requested immediately");
  assert.equal(new URL(firstAudio.path, appUrl).pathname, `/tracks/${a1}/audio`);
  const originalSession = state.sessionId;
  const originalPlayback = state.playbackId;
  assert.match(originalSession, /^session-/);
  assert.match(originalPlayback, /^playback-/);

  // A direct seek past halfway is not listening. Pauses add nothing, and the
  // same Session/Track Playback IDs survive all of these boundaries.
  await seekTo(6);
  await delay(150);
  state = await playerState();
  assert.equal(state.fullListenState, "none");
  assert.ok(state.listenedMs < 4000, JSON.stringify(state));
  assert.equal(state.sessionId, originalSession);
  assert.equal(state.playbackId, originalPlayback);
  state = await pausePlayback();
  const pausedListened = state.listenedMs;
  await delay(350);
  assert.equal((await playerState()).listenedMs, pausedListened, "pause wall time must be excluded");
  await seekTo(0);
  assert.equal((await playerState()).listenedMs, pausedListened, "seeks must be excluded");

  // At 4x, two real passages of roughly two seconds each accumulate toward
  // the four-second threshold. Media content, not wall time, drives the rate.
  const beforeFastPassage = (await playerState()).listenedMs;
  await execute(`
    window.__rateWallStart = performance.now();
    document.getElementById("player-audio").playbackRate = 4;
    return true;
  `);
  await click("#player-toggle");
  await waitForScript(`return document.getElementById("player-audio").currentTime >= 1.5;`, "first repeated passage");
  state = await pausePlayback();
  const fastWallMs = await execute(`return performance.now() - window.__rateWallStart;`);
  const fastContentMs = state.listenedMs - beforeFastPassage;
  assert.ok(fastContentMs >= 1200 && fastContentMs < 3500, JSON.stringify({ fastContentMs, state }));
  assert.ok(fastWallMs < fastContentMs, JSON.stringify({ fastWallMs, fastContentMs }));
  assert.equal(state.fullListenState, "none", "one passage must remain below threshold");
  await seekTo(0);
  assert.equal((await playerState()).listenedMs, state.listenedMs);

  // Drop the first response after the app commits it. The client's identical
  // retry must receive the server's idempotent 200 and create only one row.
  dropFullListenResponses = 1;
  await click("#player-toggle");
  await waitForScript(`return document.getElementById("player").getAttribute("data-full-listen-state") === "recorded";`, "retry-safe Full Listen", 15000);
  state = await pausePlayback();
  assert.ok(state.listenedMs >= 4000, JSON.stringify(state));
  assert.equal(state.sessionId, originalSession);
  assert.equal(state.playbackId, originalPlayback);
  await waitForNode(() => fullListenRequests().length === 2, "identical Full Listen retry");
  const fullListenAttempts = fullListenRequests();
  assert.equal(fullListenAttempts[0].body, fullListenAttempts[1].body);
  assert.deepEqual(fullListenAttempts.map((request) => request.upstreamStatus), [201, 200]);
  let fullListens = await api("/api/full-listens?limit=100");
  assert.equal(fullListens.full_listens.length, 1);
  assert.equal(fullListens.full_listens[0].track.id, a1);
  assert.equal(jsonBody(fullListenAttempts[0]).session.starting_track_playback_id, originalPlayback);
  const queueAfterFullListen = (await playerState()).queueIds;
  assert.deepEqual(queueAfterFullListen, initialQueue, "Full Listen must not re-rank the Queue");
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);

  await click("#player-toggle");
  await delay(300);
  await pausePlayback();
  assert.equal(fullListenRequests().length, 2, "one Track Playback earns at most one Full Listen");
  assert.equal((await api("/api/full-listens?limit=100")).full_listens.length, 1);

  // Simulate a buffering boundary in the real media element. Start at a known
  // position so natural end cannot reset the Playback during the wall-clock wait.
  // Position advances during the wait, but none of that content is accumulated.
  await seekTo(0);
  await execute(`document.getElementById("player-audio").playbackRate = 1; return true;`);
  await click("#player-toggle");
  await delay(200);
  await execute(`
    const audio = document.getElementById("player-audio");
    audio.dispatchEvent(new Event("waiting"));
    window.__bufferListened = Number(document.getElementById("player").getAttribute("data-listened-ms"));
    return true;
  `);
  const bufferListened = await execute(`return window.__bufferListened;`);
  await delay(450);
  assert.equal((await playerState()).listenedMs, bufferListened, "buffering wall time must be excluded");
  await execute(`document.getElementById("player-audio").dispatchEvent(new Event("playing")); return true;`);
  await delay(300);
  state = await pausePlayback();
  assert.ok(state.listenedMs > bufferListened, "playback must resume accumulation");
  assert.ok(state.listenedMs - bufferListened < 600, "the buffering interval must not be backfilled");
  assert.equal(fullListenRequests().length, 2);

  // Explicit Skip exhausts a Track-only Session without recording a Skip.
  await click("#player-skip");
  await waitForScript(`
    return document.getElementById("player").getAttribute("data-playback-state") === "ended" &&
      document.getElementById("player").getAttribute("data-queue-exhausted") === "true";
  `, "Track-only explicit-skip exhaustion");
  state = await playerState();
  assert.equal(state.sessionId, "");
  assert.deepEqual(state.queueIds, []);
  assert.equal(state.queueExhausted, true);
  assert.equal(state.skipDisabled, true);
  assert.equal((await api("/api/full-listens?limit=100")).full_listens.length, 1);
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);

  await clickTrackImmediately("#player-toggle", a1, "Replay after explicit-skip exhaustion");
  state = await waitForPlaying("Replay after explicit-skip exhaustion");
  assert.notEqual(state.sessionId, originalSession);
  assert.notEqual(state.playbackId, originalPlayback);
  assert.equal(state.selectionKind, "track");
  assert.deepEqual(state.queueIds, initialQueue);
  assert.ok(state.currentTime < 1, "Replay must not resume the skipped Track Playback");
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);
  const replaySession = state.sessionId;
  const replayPlayback = state.playbackId;

  // Natural end is the same hard boundary and Replay still creates fresh IDs.
  await execute(`
    const audio = document.getElementById("player-audio");
    audio.currentTime = Math.max(0, audio.duration - 0.15);
    return true;
  `);
  await waitForScript(`
    return document.getElementById("player").getAttribute("data-playback-state") === "ended" &&
      document.getElementById("player").getAttribute("data-queue-exhausted") === "true";
  `, "Track-only natural-end exhaustion");
  state = await playerState();
  assert.equal(state.sessionId, "");
  assert.equal(state.queueExhausted, true);
  assert.equal((await api("/api/full-listens?limit=100")).full_listens.length, 1);
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);

  await clickTrackImmediately("#player-toggle", a1, "Replay after natural-end exhaustion");
  state = await waitForPlaying("Replay after natural-end exhaustion");
  assert.notEqual(state.sessionId, replaySession);
  assert.notEqual(state.playbackId, replayPlayback);
  assert.deepEqual(state.queueIds, initialQueue);
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);
  const secondReplaySession = state.sessionId;

  // A new manual pick starts another fresh Track-only Session. The final Album
  // Track has a one-item continuation Queue, so its prepared state is disabled.
  await click(`a[href="${albumPath}"]`);
  await waitForScript(`return location.pathname === ${JSON.stringify(albumPath)} && Boolean(document.querySelector("[data-play-album]"));`, "HTMX Album navigation");
  await clickTrackImmediately(`[data-play-track][data-track-id="${a2}"]`, a2, "manual Track pick");
  state = await waitForPlaying("manual-pick boundary");
  assert.notEqual(state.sessionId, secondReplaySession);
  assert.equal(state.selectionKind, "track");
  assert.equal(state.selectionId, a2);
  assert.deepEqual(state.queueIds, [a2]);
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);
  assert.equal((await api("/api/full-listens?limit=100")).full_listens.length, 1);

  // HTMX preserves the exact player, audio, Session, and Queue. A full reload
  // destroys them while preserving exact-zero volume behavior and preference.
  const htmxSession = state.sessionId;
  const htmxQueue = state.queueIds;
  await execute(`
    window.__persistentPlayer = document.getElementById("player");
    window.__persistentAudio = document.getElementById("player-audio");
    return true;
  `);
  await click(`a[href="/tracks/${a2}"]`);
  await waitForScript(`return location.pathname === "/tracks/${a2}" && document.querySelector("#content h1")?.textContent === "Album A Two";`, "HTMX Track navigation");
  assert.equal(await execute(`return window.__persistentPlayer === document.getElementById("player") && window.__persistentAudio === document.getElementById("player-audio");`), true);
  state = await playerState();
  assert.equal(state.sessionId, htmxSession);
  assert.deepEqual(state.queueIds, htmxQueue);
  await setVolume(0);
  state = await playerState();
  assert.equal(state.volume, 0);
  assert.equal(state.muted, true);
  await driver("POST", `/session/${sessionId}/refresh`, {});
  await waitForScript(`return document.readyState === "complete" && Boolean(document.getElementById("player"));`, "full reload");
  state = await playerState();
  assert.equal(state.sessionId, "");
  assert.equal(state.queueState, "idle");
  assert.deepEqual(state.queueIds, []);
  assert.equal(state.src, "");
  assert.equal(state.state, "idle");
  assert.equal(state.volume, 0);
  assert.equal(state.muted, true);
  await setVolume(100);

  // Dedicated Play Album immediately preserves Album order. A stale prepared
  // read leaves exactly that context and never invokes click-path ranking.
  await driver("POST", `/session/${sessionId}/url`, { url: `${browserUrl}${albumPath}` });
  await waitForScript(`return document.readyState === "complete" && Boolean(document.querySelector("[data-play-album]"));`, "Album reload");
  const readsBeforeAlbum = upNextRequests().length;
  const refillsBeforeAlbum = refillRequests().length;
  await click("[data-play-album]");
  state = await waitForPlaying("dedicated Play Album fallback");
  await waitForScript(`return document.getElementById("player").getAttribute("data-up-next-state") === "fallback";`, "stale Album prepared read");
  state = await playerState();
  assert.equal(state.selectionKind, "album");
  assert.equal(state.selectionId, albumId);
  assert.equal(state.title, "Album A One");
  const albumQueue = [a1, a2];
  assert.deepEqual(state.queueIds, albumQueue);
  assert.equal(upNextRequests().length, readsBeforeAlbum + 1);
  const albumUpNext = upNextRequests().at(-1);
  assert.equal(albumUpNext.path, `/api/tracks/${a1}/up-next`);
  assert.equal(jsonBody(albumUpNext, "responseBody").status, "stale");
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);
  const albumSession = state.sessionId;
  const albumPlayback = state.playbackId;

  await click("#player-skip");
  state = await waitForPlaying("Album explicit skip");
  assert.equal(state.sessionId, albumSession);
  assert.equal(state.queueIndex, 1);
  assert.equal(state.title, "Album A Two");
  assert.notEqual(state.playbackId, albumPlayback);
  assert.equal((await api("/api/full-listens?limit=100")).full_listens.length, 1);

  // Natural end exhausts the context-only fallback. Seeking near the end does
  // not manufacture a Full Listen or lazily request recommendations/refill.
  await execute(`
    const audio = document.getElementById("player-audio");
    audio.currentTime = Math.max(0, audio.duration - 0.15);
    return true;
  `);
  await waitForScript(`return document.getElementById("player").getAttribute("data-queue-exhausted") === "true";`, "Album fallback Queue exhaustion");
  state = await playerState();
  assert.equal(state.queueState, "exhausted");
  assert.equal(state.sessionId, "");
  assert.deepEqual(state.queueIds, []);
  assert.equal(state.skipDisabled, true);
  assert.equal(state.seekDisabled, true, "exhaustion must disable seeking");
  assert.equal(state.paused, true);
  assert.equal(state.toggle, "Replay");
  assert.equal(state.toggleDisabled, false, "Replay may start a new Session");
  assert.match(state.status, /Playback Queue exhausted/);
  assert.equal(new Set(albumQueue).size, 2);
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);
  assert.equal(upNextRequests().length, readsBeforeAlbum + 1, "fallback must not re-read");
  assert.equal(
    refillRequests().length,
    refillsBeforeAlbum,
    "stale fallback exhaustion must not refill",
  );
  assert.equal((await api("/api/full-listens?limit=100")).full_listens.length, 1);

  // Candidate Track buttons are Track-only but independently save the Mix.
  await driver("POST", `/session/${sessionId}/url`, { url: `${browserUrl}/mixes?candidate=discovery#mix-candidate-discovery` });
  await waitForScript(`return document.readyState === "complete" && Boolean(document.querySelector('[data-selected-mix-kind="discovery"] [data-play-track]'));`, "selected Discovery Candidate");
  const candidateIds = await execute(`
    return Array.from(document.querySelectorAll('[data-selected-mix-kind="discovery"] [data-play-track]'))
      .map((button) => Number(button.getAttribute("data-track-id")));
  `);
  assert.equal(candidateIds.length, 4);

  // Missing media must fail before any Candidate save. Track-only fallback
  // must not construct a recommendation Queue before attempting the audio.
  const failedCandidateId = await execute(`
    return Number(document.querySelector('[data-mix-kind="popular_30"] [data-play-track]')
      .getAttribute("data-track-id"));
  `);
  const titleToFile = {
    "Album A One": "a1.ogg",
    "Album A Two": "a2.ogg",
    "Album B One": "b1.ogg",
    "Album B Two": "b2.ogg",
  };
  const mediaEntries = await execute(`
    return Array.from(document.querySelectorAll("[data-play-track]")).map((button) => [
      Number(button.getAttribute("data-track-id")),
      button.getAttribute("data-track-title")
    ]);
  `);
  const allMediaFiles = new Map(mediaEntries.map(([id, title]) => [id, titleToFile[title]]));
  const failedFile = path.join(musicDir, allMediaFiles.get(failedCandidateId));
  const missingFile = path.join(tempDir, "missing-candidate.ogg");
  await rename(failedFile, missingFile);
  const saveCountBeforeFailure = matchingRequests("/api/mix-candidates/save").length;
  const recommendationCountBeforeFailure = matchingRequests("/api/recommendations/local").length;
  await clickTrackImmediately(
    `[data-mix-kind="popular_30"] [data-play-track][data-track-id="${failedCandidateId}"]`,
    failedCandidateId,
    "missing Candidate Track click",
  );
  await waitForScript(`return document.getElementById("player").getAttribute("data-playback-state") === "error";`, "missing Candidate audio failure");
  await delay(300);
  assert.equal(matchingRequests("/api/mix-candidates/save").length, saveCountBeforeFailure, "failed audio must not save a Candidate");
  assert.equal(matchingRequests("/api/recommendations/local").length, recommendationCountBeforeFailure);
  assert.equal((await api("/api/full-listens?limit=100")).full_listens.length, 1);
  await rename(missingFile, failedFile);

  await clickTrackImmediately(
    `[data-selected-mix-kind="discovery"] [data-play-track][data-track-id="${candidateIds[0]}"]`,
    candidateIds[0],
    "Candidate Track click",
  );
  state = await waitForPlaying("Candidate Track-only Session");
  assert.equal(state.selectionKind, "track");
  assert.equal(state.selectionId, candidateIds[0]);
  assert.deepEqual(state.queueIds, [candidateIds[0]]);
  await waitForNode(() => matchingRequests("/api/mix-candidates/save").length === 1, "Candidate save");
  const firstSave = matchingRequests("/api/mix-candidates/save")[0];
  assert.equal(firstSave.upstreamStatus, 201);
  const firstSaveResponse = jsonBody(firstSave, "responseBody");
  const mixId = firstSaveResponse.mix_id;
  assert.equal(firstSaveResponse.created, true);
  assert.equal((await api("/api/full-listens?limit=100")).full_listens.length, 1, "Candidate saving is independent of Full Listens");
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);

  // Saved Mix Track buttons use the immediate Track fallback; dedicated Play
  // Mix preserves the immutable saved order rather than inferring context.
  await driver("POST", `/session/${sessionId}/url`, { url: `${browserUrl}/mixes/${mixId}` });
  await waitForScript(`return document.readyState === "complete" && Boolean(document.querySelector(".mix-detail [data-play-mix]"));`, "saved Mix detail");
  const savedIds = await execute(`
    return Array.from(document.querySelectorAll(".mix-detail [data-play-track]"))
      .map((button) => Number(button.getAttribute("data-track-id")));
  `);
  assert.deepEqual(savedIds, candidateIds);
  await clickTrackImmediately(
    `.mix-detail [data-play-track][data-track-id="${savedIds[0]}"]`,
    savedIds[0],
    "saved Mix Track click",
  );
  state = await waitForPlaying("saved Mix Track fallback button");
  assert.equal(state.selectionKind, "track");
  assert.equal(state.selectionId, savedIds[0]);
  assert.deepEqual(state.queueIds, [savedIds[0]]);
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);
  await click(".mix-detail [data-play-mix]");
  state = await waitForPlaying("dedicated saved Play Mix fallback");
  await waitForScript(`return document.getElementById("player").getAttribute("data-up-next-state") === "fallback";`, "stale Mix prepared read");
  state = await playerState();
  assert.equal(state.selectionKind, "mix");
  assert.equal(state.selectionId, mixId);
  assert.deepEqual(state.queueIds, savedIds);
  assert.equal(state.queueIndex, 0);
  const mixUpNext = upNextRequests().at(-1);
  assert.equal(mixUpNext.path, `/api/tracks/${savedIds[0]}/up-next`);
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);

  // A fresh page's Candidate save is an idempotent retry of the same immutable
  // Mix, not another Mix or a raw started event.
  await driver("POST", `/session/${sessionId}/url`, { url: `${browserUrl}/mixes?candidate=discovery#mix-candidate-discovery` });
  await waitForScript(`return document.readyState === "complete" && Boolean(document.querySelector('[data-selected-mix-kind="discovery"] [data-play-track]'));`, "selected Candidate reload");
  await clickTrackImmediately(
    `[data-selected-mix-kind="discovery"] [data-play-track][data-track-id="${candidateIds[0]}"]`,
    candidateIds[0],
    "Candidate save retry Track click",
  );
  await waitForPlaying("Candidate save retry playback");
  await waitForNode(() => matchingRequests("/api/mix-candidates/save").length === 2, "idempotent Candidate save retry");
  const secondSave = matchingRequests("/api/mix-candidates/save")[1];
  assert.equal(secondSave.upstreamStatus, 200);
  assert.equal(secondSave.body, firstSave.body);
  const secondSaveResponse = jsonBody(secondSave, "responseBody");
  assert.equal(secondSaveResponse.mix_id, mixId);
  assert.equal(secondSaveResponse.created, false);
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);

  // The Track detail surface is Track-only too. At 0.5x, wall time grows faster
  // than accumulated media content, confirming rate-independent measurement.
  await driver("POST", `/session/${sessionId}/url`, { url: `${browserUrl}/tracks/${a1}` });
  await waitForScript(`return document.readyState === "complete" && Boolean(document.querySelector(".track-detail [data-play-track]"));`, "Track detail");
  await clickTrackImmediately(".track-detail [data-play-track]", a1, "Track detail click");
  state = await waitForPlaying("Track detail Track-only Session");
  assert.equal(state.selectionKind, "track");
  assert.equal(state.selectionId, a1);
  assert.deepEqual(state.queueIds, [a1]);
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);
  const slowStart = await playerState();
  await execute(`
    window.__slowWallStart = performance.now();
    window.__slowListenedStart = Number(document.getElementById("player").getAttribute("data-listened-ms"));
    document.getElementById("player-audio").playbackRate = 0.5;
    return true;
  `);
  await waitForScript(`
    return Number(document.getElementById("player").getAttribute("data-listened-ms")) - window.__slowListenedStart >= 800;
  `, "half-rate media accumulation", 10000);
  state = await pausePlayback();
  const slowWallMs = await execute(`return performance.now() - window.__slowWallStart;`);
  const slowContentMs = state.listenedMs - slowStart.listenedMs;
  assert.ok(slowContentMs >= 800 && slowContentMs < 4000, JSON.stringify({ slowContentMs, state }));
  assert.ok(slowWallMs > slowContentMs * 1.2, JSON.stringify({ slowWallMs, slowContentMs }));
  assert.equal(state.fullListenState, "none");

  fullListens = await api("/api/full-listens?limit=100");
  assert.equal(fullListens.full_listens.length, 1, "all skips and nonqualifying playbacks remain unrecorded");
  const sessions = await api("/api/playback-sessions?limit=100");
  assert.equal(sessions.sessions.length, 1);
  assert.equal(sessions.sessions[0].full_listen_count, 1);
  assert.equal(matchingRequests("/api/recommendations/local").length, 0, "no player control may rank a Queue");
  assert.equal(matchingRequests("/api/play-events").length, 0);
  await api("/api/play-events", 404);
  const outbound = await execute(`
    return performance.getEntriesByType("resource").map((entry) => entry.name)
      .filter((url) => new URL(url).origin !== location.origin);
  `);
  assert.deepEqual(outbound, []);

  // Explicit-skip exhaustion is also a hard boundary. Replay must create a
  // new Session/Track Playback rather than resume the old media or Queue.
  let explicitSession = null;
  let explicitPlayback = null;
  for (;;) {
    state = await playerState();
    if (state.queueExhausted) break;
    explicitSession = state.sessionId;
    explicitPlayback = state.playbackId;
    const previousIndex = state.queueIndex;
    await click("#player-skip");
    await waitForScript(`
      return document.getElementById("player").getAttribute("data-queue-exhausted") === "true" ||
        document.getElementById("player").getAttribute("data-queue-index") !== ${JSON.stringify(String(previousIndex))};
    `, "explicit-skip exhaustion boundary");
    if (!(await playerState()).queueExhausted) await waitForPlaying("Track before final explicit skip");
  }
  state = await playerState();
  assert.equal(state.paused, true);
  assert.equal(state.seekDisabled, true);
  assert.equal(state.sessionId, "");
  const explicitTrack = Number(state.src.match(/\/tracks\/(\d+)\/audio/)[1]);
  await clickTrackImmediately("#player-toggle", explicitTrack, "later Replay after explicit-skip exhaustion");
  state = await waitForPlaying("Replay after explicit-skip exhaustion");
  assert.notEqual(state.sessionId, explicitSession);
  assert.notEqual(state.playbackId, explicitPlayback);
  assert.equal(state.selectionKind, "track");
  assert.equal(state.selectionId, explicitTrack);
  assert.deepEqual(state.queueIds, [explicitTrack]);
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);
  assert.ok(state.currentTime < 1, "Replay must not resume the skipped Track Playback");
  await pausePlayback();

  // Suppress periodic/timeupdate sampling while real media advances across the
  // threshold, then seek. The currentTime boundary must sample the old position
  // before applying the seek destination.
  state = await playerState();
  const directBoundarySession = state.sessionId;
  const directBoundaryPlayback = state.playbackId;
  const directBoundaryTrack = Number(state.src.match(/\/tracks\/(\d+)\/audio/)[1]);
  const directRequestCount = fullListenRequests().length;
  await click("#player-toggle");
  await waitForPlaying("playback before direct-seek threshold boundary");
  await stopPeriodicSamplingForBoundary();
  await waitForBoundaryTarget();
  const directBoundary = await execute(`
    const audio = document.getElementById("player-audio");
    const player = document.getElementById("player");
    const before = Number(player.getAttribute("data-listened-ms"));
    const position = audio.currentTime;
    audio.currentTime = 0;
    return {
      before: before,
      after: Number(player.getAttribute("data-listened-ms")),
      position: position,
      target: window.__boundaryTarget
    };
  `);
  assert.ok(directBoundary.before < 4000, JSON.stringify(directBoundary));
  assert.ok(directBoundary.position >= directBoundary.target - 0.1, JSON.stringify(directBoundary));
  assert.ok(directBoundary.after >= 4000, JSON.stringify(directBoundary));
  await waitForScript(`return document.getElementById("player").getAttribute("data-full-listen-state") === "recorded";`, "direct-seek boundary Full Listen");
  await pausePlayback();
  assert.equal(fullListenRequests().length, directRequestCount + 1);
  const directRequest = fullListenRequests()[fullListenRequests().length - 1];
  const directPayload = jsonBody(directRequest);
  assert.equal(directRequest.upstreamStatus, 201);
  assert.equal(directRequest.path, `/api/playback-sessions/${directBoundarySession}/track-playbacks/${directBoundaryPlayback}/full-listen`);
  assert.equal(directPayload.session.starting_track_playback_id, directBoundaryPlayback);
  assert.equal(directPayload.track_id, directBoundaryTrack);
  assert.ok(directPayload.listened_ms >= 4000, JSON.stringify(directPayload));
  assert.ok(directPayload.position_ms >= Math.round(directBoundary.position * 1000) - 100, JSON.stringify(directPayload));
  assert.equal((await api("/api/full-listens?limit=100")).full_listens.length, 2);

  // Restore the player's normal sampling before the independent unload case.
  await driver("POST", `/session/${sessionId}/refresh`, {});
  await waitForScript(`return document.readyState === "complete" && Boolean(document.querySelector(".track-detail [data-play-track]"));`, "player reset after direct-seek boundary");

  // The same deterministic crossing immediately before unload must be flushed
  // with keepalive before the Session ends, then stored across a real reload.
  await clickTrackImmediately(".track-detail [data-play-track]", a1, "Track detail click before unload boundary");
  state = await waitForPlaying("playback before unload threshold boundary");
  const unloadSession = state.sessionId;
  const unloadPlayback = state.playbackId;
  const unloadRequestCount = fullListenRequests().length;
  await execute(`
    window.__boundaryOriginalFetch = window.fetch;
    window.fetch = function (input, options) {
      if (String(input).includes("/full-listen")) {
        window.__boundaryKeepalive = Boolean(options && options.keepalive);
      }
      return window.__boundaryOriginalFetch(input, options);
    };
    return true;
  `);
  await stopPeriodicSamplingForBoundary();
  await waitForBoundaryTarget();
  const unloadBoundary = await execute(`
    const audio = document.getElementById("player-audio");
    const player = document.getElementById("player");
    const before = Number(player.getAttribute("data-listened-ms"));
    const position = audio.currentTime;
    window.dispatchEvent(new Event("beforeunload"));
    return {
      before: before,
      after: Number(player.getAttribute("data-listened-ms")),
      position: position,
      target: window.__boundaryTarget,
      keepalive: Boolean(window.__boundaryKeepalive)
    };
  `);
  assert.ok(unloadBoundary.before < 4000, JSON.stringify(unloadBoundary));
  assert.ok(unloadBoundary.position >= unloadBoundary.target - 0.1, JSON.stringify(unloadBoundary));
  assert.ok(unloadBoundary.after >= 4000, JSON.stringify(unloadBoundary));
  assert.equal(unloadBoundary.keepalive, true, "final Full Listen must use fetch keepalive");
  await driver("POST", `/session/${sessionId}/refresh`, {});
  await waitForScript(`return document.readyState === "complete" && Boolean(document.getElementById("player"));`, "reload after final listening sample");
  state = await playerState();
  assert.equal(state.state, "idle");
  assert.equal(state.sessionId, "");
  assert.equal(state.queueState, "idle");
  assert.equal(state.src, "");
  await waitForNode(() => fullListenRequests().length === unloadRequestCount + 1 &&
    fullListenRequests()[fullListenRequests().length - 1].upstreamStatus === 201,
  "keepalive Full Listen stored across reload");
  const unloadRequest = fullListenRequests()[fullListenRequests().length - 1];
  const unloadPayload = jsonBody(unloadRequest);
  assert.equal(unloadRequest.path, `/api/playback-sessions/${unloadSession}/track-playbacks/${unloadPlayback}/full-listen`);
  assert.equal(unloadPayload.session.starting_track_playback_id, unloadPlayback);
  assert.ok(unloadPayload.listened_ms >= 4000, JSON.stringify(unloadPayload));
  assert.ok(unloadPayload.position_ms >= Math.round(unloadBoundary.position * 1000) - 100, JSON.stringify(unloadPayload));
  assert.equal((await api("/api/full-listens?limit=100")).full_listens.length, 3);
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);
  assert.equal(matchingRequests("/api/play-events").length, 0);

  console.log("Focused Full Listen browser verification passed: accumulation, threshold seek/unload boundaries, retry idempotency, synchronous selected-Track dispatch, Track-only fallback, dedicated Album/Mix Queues, skips, exhaustion, HTMX/reload, Candidate saving, and exact-zero volume.");
} catch (error) {
  console.error(error.stack || error);
  if (appLog) console.error(`App output:\n${appLog}`);
  if (driverLog) console.error(`Geckodriver output:\n${driverLog}`);
  process.exitCode = 1;
} finally {
  if (sessionId && driverPort) {
    try { await driver("DELETE", `/session/${sessionId}`); } catch { /* Best effort. */ }
  }
  await stop(driverProcess);
  await stop(appProcess);
  if (proxyServer) {
    proxyServer.close();
    await once(proxyServer, "close");
  }
  if (tempDir) await rm(tempDir, { recursive: true, force: true });
}
