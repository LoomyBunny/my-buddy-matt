#!/usr/bin/env node
// Issue #21 acceptance coverage using Firefox, the real binary, real prepared
// Up Next reads, and fixture-derived Ogg audio. No npm packages are required.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import {
  access,
  mkdir,
  mkdtemp,
  readFile,
  readdir,
  rm,
  stat,
} from "node:fs/promises";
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
let appUrl;
let browserUrl;
let upNextMode = "passthrough";
let upNextTransform = null;
const heldUpNext = [];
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

async function navigate(pathname) {
  await driver("POST", `/session/${sessionId}/url`, { url: `${browserUrl}${pathname}` });
  await waitForScript(
    `return document.readyState === "complete" && Boolean(document.getElementById("player"));`,
    `page ${pathname}`,
  );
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
      fullListenState: player.getAttribute("data-full-listen-state"),
      currentTime: audio.currentTime,
      paused: audio.paused,
      src: audio.src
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
  // Prevent long WebDriver assertions from accidentally earning a Full Listen
  // before the final, explicit Full Listen scenario.
  await execute(`document.getElementById("player-audio").playbackRate = 0.25; return true;`);
  return playerState();
}

async function pausePlayback() {
  const state = await playerState();
  if (!state.paused) await click("#player-toggle");
  await waitForScript(`return document.getElementById("player-audio").paused;`, "paused playback");
  return playerState();
}

async function clickImmediately(selector, trackId, description, anchorId = trackId) {
  await execute(`
    const audio = document.getElementById("player-audio");
    if (window.__upNextImmediateProbe?.audio === audio) return true;

    const probe = window.__upNextImmediateProbe = { audio, active: null, records: [] };
    const pathFor = (value) => {
      if (!value) return "";
      try { return new URL(String(value), document.baseURI).pathname; }
      catch { return String(value); }
    };
    const record = (operation, url) => {
      if (probe.active) probe.active.operations.push({ operation, path: pathFor(url) });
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
    document.addEventListener("click", function (event) {
      const trigger = event.target.closest?.(
        "[data-play-track], [data-play-album], [data-play-mix], #player-toggle"
      );
      if (trigger) probe.active = { operations: [] };
    }, true);
    document.addEventListener("click", function () {
      if (!probe.active) return;
      probe.records.push(probe.active);
      probe.active = null;
    });
    return true;
  `);

  const recordIndex = await execute(`return window.__upNextImmediateProbe.records.length;`);
  await click(selector);
  const record = await execute(
    `return window.__upNextImmediateProbe.records[${recordIndex}] || null;`,
  );
  assert.ok(record, `${description}: click dispatch was not observed`);
  const expectedAudio = `/tracks/${trackId}/audio`;
  const selected = record.operations
    .map((operation, index) => ({ ...operation, index }))
    .filter((operation) => operation.path === expectedAudio);
  const srcIndex = selected.findIndex((operation) => operation.operation === "src");
  const loadIndex = selected.findIndex((operation, index) =>
    operation.operation === "load" && index > srcIndex && srcIndex >= 0);
  const playIndex = selected.findIndex((operation, index) =>
    operation.operation === "play" && index > loadIndex && loadIndex >= 0);
  assert.ok(
    srcIndex >= 0 && loadIndex >= 0 && playIndex >= 0,
    `${description}: selected src/load/play must be synchronous: ${JSON.stringify(record)}`,
  );
  const selectedPlayIndex = selected[playIndex].index;
  const preparedFetchIndex = record.operations.findIndex((operation) =>
    operation.operation === "fetch" && operation.path === `/api/tracks/${anchorId}/up-next`);
  assert.ok(
    preparedFetchIndex > selectedPlayIndex,
    `${description}: selected play must precede the prepared read: ${JSON.stringify(record)}`,
  );
  assert.equal(
    record.operations.some((operation) =>
      /^\/tracks\/\d+\/audio$/.test(operation.path) && operation.path !== expectedAudio),
    false,
    `${description}: another Track's audio was requested: ${JSON.stringify(record)}`,
  );
  assert.equal(
    record.operations.some((operation) =>
      operation.operation === "fetch" && operation.path === "/api/recommendations/local"),
    false,
    `${description}: click-path ranking was requested`,
  );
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

function assertNoClickPathRanking() {
  assert.equal(matchingRequests("/api/recommendations/local").length, 0);
}

function assertUniqueQueue(state) {
  assert.equal(new Set(state.queueIds).size, state.queueIds.length, JSON.stringify(state));
}

async function api(pathname, expectedStatus = 200) {
  const response = await fetch(`${appUrl}${pathname}`);
  const body = await response.text();
  assert.equal(response.status, expectedStatus, `${pathname}: ${body}`);
  return body ? JSON.parse(body) : null;
}

function expectedQueue(response, context) {
  assert.equal(response.status, "ready", JSON.stringify(response));
  assert.equal(Number(response.anchor_track_id), context[0]);
  const queue = [];
  const seen = new Set();
  for (const id of context) {
    if (!seen.has(id)) {
      seen.add(id);
      queue.push(id);
    }
  }
  for (const candidate of response.candidates) {
    const id = Number(candidate.id);
    if (!seen.has(id)) {
      seen.add(id);
      queue.push(id);
    }
  }
  return queue;
}

async function preparedQueue(anchorId, context = [anchorId]) {
  const response = await api(`/api/tracks/${anchorId}/up-next`);
  assert.equal(Number(response.anchor_track_id), anchorId);
  return expectedQueue(response, context);
}

async function waitForReadyQueue(expected, description) {
  const csv = expected.join(",");
  await waitForScript(`
    const player = document.getElementById("player");
    return player.getAttribute("data-up-next-state") === "ready" &&
      player.getAttribute("data-queue-track-ids") === ${JSON.stringify(csv)};
  `, description);
  const state = await playerState();
  assert.deepEqual(state.queueIds, expected);
  assertUniqueQueue(state);
  return state;
}

async function waitForFallback(description) {
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-up-next-state") === "fallback";`,
    description,
  );
  return playerState();
}

async function releaseHeldUpNext() {
  assert.equal(heldUpNext.length, 1, "exactly one prepared response should be held");
  const held = heldUpNext.shift();
  held.send();
  return held.path;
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
    "-metadata", "genre=Rock",
    destination,
  ]);
}

async function musicSnapshot(musicDir) {
  const names = (await readdir(musicDir)).sort();
  return Promise.all(names.map(async (name) => {
    const filename = path.join(musicDir, name);
    return [name, await readFile(filename), (await stat(filename)).mtimeMs];
  }));
}

function linkHref(html, text) {
  const escaped = text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const match = html.match(new RegExp(`<a href="([^"]+)"[^>]*>${escaped}</a>`));
  assert.ok(match, `Could not find link for ${text}`);
  return match[1];
}

function sendProxyResponse(res, response, record, status, body) {
  const headers = { ...response.headers, connection: "close" };
  delete headers["transfer-encoding"];
  delete headers["keep-alive"];
  headers["content-length"] = String(body.length);
  record.clientStatus = status;
  record.responseBody = body.toString();
  res.writeHead(status, headers);
  res.end(body);
}

async function startProxy(appPort) {
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on("data", (chunk) => chunks.push(chunk));
    req.on("end", () => {
      const body = Buffer.concat(chunks);
      const record = {
        method: req.method,
        path: req.url,
        body: body.toString(),
        upstreamStatus: null,
        clientStatus: null,
        responseBody: null,
      };
      requests.push(record);
      const genreMatch = req.url.match(/^\/api\/tracks\/(\d+)\/genre-continuation$/);
      if (req.method === "POST" && genreMatch) {
        // Keep this suite focused on prepared Up Next. The dedicated Album
        // continuation suite exercises the real genre endpoint and player.
        const request = JSON.parse(body.toString());
        const payload = Buffer.from(JSON.stringify({
          track: null,
          anchor_track_id: Number(genreMatch[1]),
          matched_genres: [],
          after_track_id: request.after_track_id,
          wrapped: false,
          exhausted: true,
        }));
        record.clientStatus = 200;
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
          record.clientStatus = response.statusCode;
          record.responseBody = responseBody.toString();
          const upNextMatch = req.url.match(/^\/api\/tracks\/(\d+)\/up-next$/);
          if (upNextMatch && (upNextMode !== "passthrough" || upNextTransform)) {
            let status = response.statusCode;
            let responseBodyForClient = responseBody;
            if (upNextTransform && response.statusCode === 200) {
              const transformed = upNextTransform(JSON.parse(responseBody.toString()));
              responseBodyForClient = Buffer.from(JSON.stringify(transformed));
            }
            if (upNextMode.includes("stale")) {
              responseBodyForClient = Buffer.from(JSON.stringify({
                status: "stale",
                anchor_track_id: Number(upNextMatch[1]),
                candidates: [],
                provenance: null,
                current_provenance: null,
              }));
            }
            if (upNextMode.includes("missing")) {
              status = 404;
              responseBodyForClient = Buffer.alloc(0);
            }
            const send = () => sendProxyResponse(
              res, response, record, status, responseBodyForClient,
            );
            if (upNextMode.startsWith("hold")) {
              heldUpNext.push({ path: req.url, send });
              return;
            }
            send();
            return;
          }
          sendProxyResponse(res, response, record, response.statusCode, responseBody);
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

try {
  await Promise.all([access(BIN), access(FIXTURE)]);
  await mkdir("/tmp/opencode", { recursive: true });
  tempDir = await mkdtemp(path.join("/tmp/opencode", "player-up-next-"));
  const musicDir = path.join(tempDir, "music");
  const dataDir = path.join(tempDir, "data");
  await mkdir(musicDir);
  await mkdir(dataDir);
  for (const [filename, title, album, number] of [
    ["a1.ogg", "Album A One", "Album A", 1],
    ["a2.ogg", "Album A Two", "Album A", 2],
    ["b1.ogg", "Album B One", "Album B", 1],
    ["b2.ogg", "Album B Two", "Album B", 2],
    ["c1.ogg", "Album C One", "Album C", 1],
  ]) {
    await makeTrack(path.join(musicDir, filename), title, album, number);
  }
  const snapshotBefore = await musicSnapshot(musicDir);

  const appPort = await freePort();
  appUrl = `http://127.0.0.1:${appPort}`;
  appProcess = launch(BIN, [], {
    DATA_DIR: dataDir,
    MUSIC_DIR: musicDir,
    PORT: String(appPort),
    RUST_LOG: "error",
  });
  appProcess.stderr.on("data", (chunk) => { appLog += chunk; });
  await waitForHttp(`${appUrl}/healthz`, (response) => response.status === 200, "app readiness");
  await waitForHttp(
    `${appUrl}/library/fragment`,
    (response, body) => response.status === 200 && body.includes('data-scan-state="completed"'),
    "Library scan",
  );
  await waitForHttp(
    `${appUrl}/api/up-next/status`,
    (response, body) => response.status === 200 && JSON.parse(body).state === "completed",
    "prepared Up Next completion",
  );

  proxyServer = await startProxy(appPort);
  browserUrl = `http://127.0.0.1:${proxyServer.address().port}`;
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

  // Individual Track on Track detail: audio and the one-Track fallback start
  // while the real prepared response is held; candidates append without restarting.
  await navigate(albumPath);
  await waitForScript(`return Boolean(document.querySelector("[data-play-album]"));`, "Album controls");
  const albumTrackIds = await execute(`
    return Array.from(document.querySelectorAll("[data-play-track]"))
      .map((button) => Number(button.getAttribute("data-track-id")));
  `);
  assert.equal(albumTrackIds.length, 2);
  const [a1, a2] = albumTrackIds;
  const albumId = Number(await execute(
    `return document.querySelector("[data-play-album]").getAttribute("data-album-id");`,
  ));
  await navigate(`/tracks/${a1}`);
  await waitForScript(`return Boolean(document.querySelector(".track-detail [data-play-track]"));`, "Track detail control");
  const initialExpected = await preparedQueue(a1);
  upNextMode = "hold";
  await clickImmediately(`.track-detail [data-play-track]`, a1, "individual Track");
  let state = await waitForPlaying("individual Track before prepared response");
  assert.deepEqual(state.queueIds, [a1]);
  assert.equal(state.upNextState, "loading");
  const initialSession = state.sessionId;
  await pausePlayback();
  await execute(`window.__pendingUpNextPlayer = document.getElementById("player"); return true;`);
  await click(`a[href="${albumPath}"]`);
  await waitForScript(`return location.pathname === ${JSON.stringify(albumPath)} && Boolean(document.querySelector("[data-play-album]"));`, "HTMX navigation with pending prepared read");
  assert.equal(await execute(
    `return window.__pendingUpNextPlayer === document.getElementById("player");`,
  ), true);
  state = await playerState();
  assert.equal(state.sessionId, initialSession);
  assert.deepEqual(state.queueIds, [a1]);
  assert.equal(state.upNextState, "loading");
  assert.equal(await releaseHeldUpNext(), `/api/tracks/${a1}/up-next`);
  upNextMode = "passthrough";
  state = await waitForReadyQueue(initialExpected, "individual Track prepared Queue");
  assert.equal(state.sessionId, initialSession);
  assert.equal(state.queueIndex, 0);
  assert.equal(state.paused, true);
  assertNoClickPathRanking();

  await navigate(`/tracks/${a1}`);
  await waitForScript(`return Boolean(document.querySelector(".track-detail [data-play-track]"));`, "Track race controls");

  // A late response from an older manual selection must not mutate the newer
  // Session, even when the newer prepared Queue has already completed.
  const newerExpected = await preparedQueue(a2);
  upNextMode = "hold";
  await clickImmediately(`.track-detail [data-play-track]`, a1, "superseded Track");
  state = await waitForPlaying("superseded Track playback");
  await pausePlayback();
  upNextMode = "passthrough";
  await execute(`
    htmx.ajax("GET", ${JSON.stringify(`/tracks/${a2}`)}, { target: "#content", swap: "outerHTML" });
    return true;
  `);
  await waitForScript(`return document.querySelector(".track-detail h1")?.textContent === "Album A Two";`, "HTMX newer Track navigation");
  await clickImmediately(`.track-detail [data-play-track]`, a2, "newer Track");
  state = await waitForPlaying("newer Track playback");
  await pausePlayback();
  state = await waitForReadyQueue(newerExpected, "newer Track prepared Queue");
  const newerSession = state.sessionId;
  await releaseHeldUpNext();
  await delay(200);
  state = await playerState();
  assert.equal(state.sessionId, newerSession);
  assert.deepEqual(state.queueIds, newerExpected);

  // A response arriving after exhaustion must not resurrect the closed Queue.
  await navigate(`/tracks/${a1}`);
  await waitForScript(`return Boolean(document.querySelector(".track-detail [data-play-track]"));`, "Track exhaustion controls");
  upNextMode = "hold";
  await clickImmediately(`.track-detail [data-play-track]`, a1, "Track exhausted before prepared response");
  state = await waitForPlaying("Track before pending-response exhaustion");
  assert.deepEqual(state.queueIds, [a1]);
  await pausePlayback();
  await click("#player-skip");
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-queue-exhausted") === "true";`,
    "exhaustion with prepared read pending",
  );
  await releaseHeldUpNext();
  upNextMode = "passthrough";
  await delay(200);
  state = await playerState();
  assert.equal(state.queueExhausted, true);
  assert.equal(state.queueState, "exhausted");
  assert.equal(state.upNextState, "closed");
  assert.deepEqual(state.queueIds, []);
  assert.equal(state.sessionId, "");
  assertNoClickPathRanking();

  // Dedicated Album: skip within the existing context while the response is
  // held. Injected anchor/context/already-queued duplicates must be stably
  // filtered without changing the current Track or prepared candidate order.
  await navigate(albumPath);
  await waitForScript(`return Boolean(document.querySelector("[data-play-album]"));`, "Album controls");
  const albumPrepared = await api(`/api/tracks/${a1}/up-next`);
  const albumExpected = expectedQueue(albumPrepared, [a1, a2]);
  upNextTransform = (body) => {
    assert.equal(body.status, "ready");
    assert.ok(body.candidates.length > 0);
    const template = body.candidates[0];
    const contextDuplicate = {
      ...template,
      id: a2,
      audio_url: `/tracks/${a2}/audio`,
      title: "Album A Two",
    };
    const anchorDuplicate = {
      ...template,
      id: a1,
      audio_url: `/tracks/${a1}/audio`,
      title: "Album A One",
    };
    return {
      ...body,
      candidates: [
        contextDuplicate,
        anchorDuplicate,
        ...body.candidates.flatMap((candidate) => [candidate, { ...candidate }]),
      ],
    };
  };
  upNextMode = "hold";
  await clickImmediately("[data-play-album]", a1, "dedicated Album", a1);
  state = await waitForPlaying("Album context before prepared response");
  assert.deepEqual(state.queueIds, [a1, a2]);
  assert.equal(state.selectionKind, "album");
  assert.equal(state.selectionId, albumId);
  const albumSession = state.sessionId;
  await pausePlayback();
  await click("#player-skip");
  state = await waitForPlaying("Album already-queued context Track");
  assert.equal(state.sessionId, albumSession);
  assert.equal(state.queueIndex, 1);
  assert.equal(state.title, "Album A Two");
  await pausePlayback();
  await releaseHeldUpNext();
  upNextMode = "passthrough";
  upNextTransform = null;
  state = await waitForReadyQueue(albumExpected, "filtered Album prepared Queue");
  assert.equal(state.sessionId, albumSession);
  assert.equal(state.queueIndex, 1);
  assert.equal(state.title, "Album A Two");
  assert.deepEqual(state.queueIds.slice(0, 2), [a1, a2]);
  assertNoClickPathRanking();

  // Candidate Track: prepared candidates are used and Candidate saving remains
  // independent of Queue construction and Full Listens.
  await navigate("/mixes?candidate=discovery#mix-candidate-discovery");
  await waitForScript(
    `return Boolean(document.querySelector('[data-selected-mix-kind="discovery"] [data-play-track]'));`,
    "selected Discovery Candidate",
  );
  const candidateIds = await execute(`
    return Array.from(document.querySelectorAll('[data-selected-mix-kind="discovery"] [data-play-track]'))
      .map((button) => Number(button.getAttribute("data-track-id")));
  `);
  assert.ok(candidateIds.length > 0);
  const candidateId = candidateIds[0];
  const candidateExpected = await preparedQueue(candidateId);
  await clickImmediately(
    `[data-selected-mix-kind="discovery"] [data-play-track][data-track-id="${candidateId}"]`,
    candidateId,
    "Candidate Track",
  );
  state = await waitForPlaying("Candidate Track playback");
  await pausePlayback();
  state = await waitForReadyQueue(candidateExpected, "Candidate prepared Queue");
  assert.equal(state.selectionKind, "track");
  assert.equal(state.selectionId, candidateId);
  await waitForNode(() => matchingRequests("/api/mix-candidates/save").length === 1, "Candidate save");
  const save = matchingRequests("/api/mix-candidates/save")[0];
  const mixId = JSON.parse(save.responseBody).mix_id;
  assertNoClickPathRanking();

  // Saved-Mix Track buttons remain individual Track selections, while the
  // dedicated Mix control restores immutable context order before candidates.
  await navigate(`/mixes/${mixId}`);
  await waitForScript(`return Boolean(document.querySelector(".mix-detail [data-play-mix]"));`, "saved Mix controls");
  const savedIds = await execute(`
    return Array.from(document.querySelectorAll(".mix-detail [data-play-track]"))
      .map((button) => Number(button.getAttribute("data-track-id")));
  `);
  assert.deepEqual(savedIds, candidateIds);
  const savedTrackExpected = await preparedQueue(savedIds[0]);
  await clickImmediately(
    `.mix-detail [data-play-track][data-track-id="${savedIds[0]}"]`,
    savedIds[0],
    "saved-Mix Track",
  );
  state = await waitForPlaying("saved-Mix Track playback");
  await pausePlayback();
  state = await waitForReadyQueue(savedTrackExpected, "saved-Mix Track prepared Queue");
  assert.equal(state.selectionKind, "track");
  assert.equal(state.selectionId, savedIds[0]);

  const mixExpected = await preparedQueue(savedIds[0], savedIds);
  await clickImmediately(".mix-detail [data-play-mix]", savedIds[0], "dedicated Mix", savedIds[0]);
  state = await waitForPlaying("dedicated Mix playback");
  await pausePlayback();
  state = await waitForReadyQueue(mixExpected, "dedicated Mix prepared Queue");
  assert.equal(state.selectionKind, "mix");
  assert.equal(state.selectionId, mixId);
  assert.deepEqual(state.queueIds.slice(0, savedIds.length), savedIds);
  assert.equal(state.queueIndex, 0);
  assertNoClickPathRanking();

  // Track detail and Replay both consume prepared data. Skips perform no reads;
  // ready exhaustion makes one refill request. Replay starts a fresh Session.
  await navigate(`/tracks/${a1}`);
  await waitForScript(`return Boolean(document.querySelector(".track-detail [data-play-track]"));`, "Track detail control");
  const detailExpected = await preparedQueue(a1);
  await clickImmediately(".track-detail [data-play-track]", a1, "Track detail");
  state = await waitForPlaying("Track detail playback");
  await pausePlayback();
  state = await waitForReadyQueue(detailExpected, "Track detail prepared Queue");
  const detailSession = state.sessionId;
  const readsBeforeExhaustion = upNextRequests().length;
  const refillsBeforeExhaustion = refillRequests().length;
  for (;;) {
    state = await playerState();
    if (state.queueExhausted) break;
    const previousIndex = state.queueIndex;
    await click("#player-skip");
    await waitForScript(`
      return document.getElementById("player").getAttribute("data-queue-exhausted") === "true" ||
        document.getElementById("player").getAttribute("data-queue-index") !== ${JSON.stringify(String(previousIndex))};
    `, "explicit-skip boundary");
    if (!(await playerState()).queueExhausted) {
      await waitForPlaying("Track before final skip");
      await pausePlayback();
    }
  }
  state = await playerState();
  assert.equal(state.queueState, "exhausted");
  assert.deepEqual(state.queueIds, []);
  assert.equal(upNextRequests().length, readsBeforeExhaustion, "exhaustion must not re-read");
  assert.equal(
    refillRequests().length,
    refillsBeforeExhaustion + 1,
    "a ready Session makes exactly one exhaustion refill request",
  );
  const replayTrack = Number(state.src.match(/\/tracks\/(\d+)\/audio/)[1]);
  assert.equal(replayTrack, detailExpected.at(-1));
  const replayExpected = await preparedQueue(replayTrack);
  await clickImmediately("#player-toggle", replayTrack, "Replay", replayTrack);
  state = await waitForPlaying("Replay playback");
  await pausePlayback();
  state = await waitForReadyQueue(replayExpected, "Replay prepared Queue");
  assert.notEqual(state.sessionId, detailSession);
  assert.equal(state.selectionKind, "track");
  assert.equal(state.selectionId, replayTrack);
  assertNoClickPathRanking();

  // Missing Track data falls back immediately to one Track, even while the
  // 404 response is deliberately held back.
  await navigate(`/tracks/${a2}`);
  await waitForScript(`return Boolean(document.querySelector(".track-detail [data-play-track]"));`, "Track fallback controls");
  upNextMode = "hold-missing";
  await clickImmediately(`.track-detail [data-play-track]`, a2, "missing prepared Track");
  state = await waitForPlaying("missing prepared Track immediate fallback");
  assert.deepEqual(state.queueIds, [a2]);
  assert.equal(state.upNextState, "loading");
  const missingSession = state.sessionId;
  await pausePlayback();
  await releaseHeldUpNext();
  upNextMode = "passthrough";
  state = await waitForFallback("missing Track response");
  assert.deepEqual(state.queueIds, [a2]);
  assert.equal(state.sessionId, missingSession);
  assert.equal(state.state, "paused");

  // Stale Album data retains only existing context, in its original order.
  await navigate(albumPath);
  await waitForScript(`return Boolean(document.querySelector("[data-play-album]"));`, "Album stale controls");
  upNextMode = "hold-stale";
  await clickImmediately("[data-play-album]", a1, "stale prepared Album", a1);
  state = await waitForPlaying("stale Album immediate fallback");
  assert.deepEqual(state.queueIds, [a1, a2]);
  assert.equal(state.upNextState, "loading");
  await pausePlayback();
  await releaseHeldUpNext();
  upNextMode = "passthrough";
  state = await waitForFallback("stale Album response");
  assert.deepEqual(state.queueIds, [a1, a2]);
  assert.equal(state.selectionKind, "album");

  // Missing Mix data likewise retains only the immutable saved context.
  await navigate(`/mixes/${mixId}`);
  await waitForScript(`return Boolean(document.querySelector(".mix-detail [data-play-mix]"));`, "Mix fallback controls");
  upNextMode = "hold-missing";
  await clickImmediately(".mix-detail [data-play-mix]", savedIds[0], "missing prepared Mix", savedIds[0]);
  state = await waitForPlaying("missing Mix immediate fallback");
  assert.deepEqual(state.queueIds, savedIds);
  assert.equal(state.upNextState, "loading");
  await pausePlayback();
  await releaseHeldUpNext();
  upNextMode = "passthrough";
  state = await waitForFallback("missing Mix response");
  assert.deepEqual(state.queueIds, savedIds);
  assert.equal(state.selectionKind, "mix");
  assertNoClickPathRanking();

  // Finally advance naturally into a prepared candidate and earn its real Full
  // Listen. The Queue must remain ordered with no new read, and Recent must
  // retain the original manual Track Session through HTMX navigation.
  await navigate(`/tracks/${a1}`);
  await waitForScript(`return Boolean(document.querySelector(".track-detail [data-play-track]"));`, "Full Listen Track control");
  const fullListenExpected = await preparedQueue(a1);
  assert.ok(fullListenExpected.length > 1, "the scenario needs a prepared candidate");
  await clickImmediately(".track-detail [data-play-track]", a1, "Full Listen Track");
  state = await waitForPlaying("Full Listen prepared playback");
  state = await waitForReadyQueue(fullListenExpected, "Full Listen prepared Queue");
  const fullListenSession = state.sessionId;
  const readsBeforeFullListen = upNextRequests().length;
  await execute(`
    const audio = document.getElementById("player-audio");
    audio.currentTime = Math.max(0, audio.duration - 0.15);
    return true;
  `);
  await waitForScript(`
    return document.getElementById("player").getAttribute("data-queue-index") === "1" &&
      document.getElementById("player").getAttribute("data-playback-state") === "playing";
  `, "natural advancement into prepared candidate");
  state = await playerState();
  assert.equal(state.sessionId, fullListenSession);
  assert.deepEqual(state.queueIds, fullListenExpected);
  assert.equal(upNextRequests().length, readsBeforeFullListen);
  await execute(`document.getElementById("player-audio").playbackRate = 8; return true;`);
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-full-listen-state") === "recorded";`,
    "prepared candidate Full Listen",
    20000,
  );
  await execute(`
    const audio = document.getElementById("player-audio");
    if (!audio.paused) audio.pause();
    return true;
  `);
  await waitForScript(`return document.getElementById("player-audio").paused;`, "pause after Full Listen");
  state = await playerState();
  assert.deepEqual(state.queueIds, fullListenExpected, "Full Listen must not reorder the Queue");
  assert.equal(state.sessionId, fullListenSession);
  assert.equal(upNextRequests().length, readsBeforeFullListen, "Full Listen must not re-read or rank");
  await delay(300);
  assert.deepEqual((await playerState()).queueIds, fullListenExpected);
  assertNoClickPathRanking();
  const storedSession = await api(`/api/playback-sessions/${fullListenSession}`);
  assert.equal(storedSession.selection.kind, "track");
  assert.equal(storedSession.selection.id, a1);
  assert.equal(storedSession.starting_track.id, a1);
  assert.equal(storedSession.full_listen_count, 1);
  assert.equal(storedSession.autoplay_full_listen_count, 1);
  assert.equal(storedSession.full_listens[0].track.id, fullListenExpected[1]);
  assert.equal(storedSession.full_listens[0].is_autoplay, true);

  await execute(`window.__upNextPersistentPlayer = document.getElementById("player"); return true;`);
  await click(".sidebar-nav a[href='/recent']");
  await waitForScript(`
    return location.pathname === "/recent" && Boolean(
      document.querySelector('[data-session-id="${fullListenSession}"]')
    );
  `, "Recent prepared Session");
  assert.equal(await execute(
    `return window.__upNextPersistentPlayer === document.getElementById("player");`,
  ), true);
  assert.deepEqual((await playerState()).queueIds, fullListenExpected);
  assert.equal(upNextRequests().length, readsBeforeFullListen);
  assertNoClickPathRanking();
  assert.equal(matchingRequests("/api/play-events").length, 0);
  const outbound = await execute(`
    return performance.getEntriesByType("resource").map((entry) => entry.name)
      .filter((url) => new URL(url).origin !== location.origin);
  `);
  assert.deepEqual(outbound, []);
  assert.deepEqual(await musicSnapshot(musicDir), snapshotBefore, "Media Files changed");

  console.log(
    "Prepared Up Next browser verification passed: synchronous selected audio; real prepared Track/Candidate/saved-Mix Track/Track-detail/Replay/Album/Mix Queues; stable duplicate/context filtering; immediate missing/stale fallback; no click-path ranking; one exhaustion refill attempt; unchanged Full Listen/Recent; read-only Media Files.",
  );
} catch (error) {
  console.error(error.stack || error);
  if (appLog) console.error(`App output:\n${appLog}`);
  if (driverLog) console.error(`Geckodriver output:\n${driverLog}`);
  process.exitCode = 1;
} finally {
  upNextMode = "passthrough";
  upNextTransform = null;
  while (heldUpNext.length > 0) {
    try { heldUpNext.shift().send(); } catch { /* Best-effort cleanup. */ }
  }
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
