#!/usr/bin/env node
// Focused real-application/UI regression coverage. Requires Node 22.5+ (for
// node:sqlite), Firefox, geckodriver, ffmpeg, and an already-built real binary.
// No npm packages, deployment, persistence rehearsal, live Instance, or live DB.
//
// Default fixtures live under /tmp/opencode. TMPDIR is honored when set; set
// TMPDIR=/tmp/opencode to make that location explicit. Music/Data are always
// unique children of one disposable directory. All app/proxy/driver ports are
// random loopback ports and port 8888 is explicitly rejected.
//
// The only scan wait is for the initial scan of this script's own four-file
// disposable Music directory. There is no APP_URL/live-Instance mode and no
// Up Next preparation wait. Artwork requests receive a local 404 so this UI
// suite does not depend on concurrently changing artwork behavior.
//
// Delayed history/Search responses are real upstream responses. For those two
// adverse-order cases only, the test suppresses the selected XHR's native abort
// so an already-queued stale load is guaranteed to arrive; the application's
// generation/path/identity fences must still reject it. Feedback ordering is
// exercised across real HTMX views (same-container hx-sync="queue last"
// intentionally serializes requests, so concurrent same-container responses
// are not claimed as covered). Full Listens use real Ogg playback, initially at
// 4x and then 1x; direct SQLite writes are limited to disposable search/feedback
// fixtures and MusicBrainz purge rows in the temporary Data directory.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { access, copyFile, mkdir, mkdtemp, rm, stat } from "node:fs/promises";
import http from "node:http";
import net from "node:net";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";

const ROOT = fileURLToPath(new URL("../", import.meta.url));
const BIN = process.env.BIN || path.join(ROOT, "target/debug/my-buddy-matt");
const FIREFOX = process.env.FIREFOX;
const GECKODRIVER = process.env.GECKODRIVER || "geckodriver";
const FFMPEG = process.env.FFMPEG || "ffmpeg";
const FIXTURE = path.join(ROOT, "tests/fixtures/track.ogg");
const TEMP_BASE = process.env.TMPDIR ? path.resolve(process.env.TMPDIR) : "/tmp/opencode";
const TOTAL_TIMEOUT_MS = Number(process.env.TOTAL_TIMEOUT_MS || "600000");
const ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf";
const STARTED_AT = Date.now();

let tempDir;
let databasePath;
let db;
let appProcess;
let driverProcess;
let proxyServer;
let driverPort;
let sessionId;
let appUrl;
let browserUrl;
let appLog = "";
let driverLog = "";
let proxyInterceptor = null;
let albumId;
let artistId;
let hostId;
let albumIds = [];
let candidateContext = null;
const requests = [];
const gates = new Map();
const evidence = [];
const skipped = [];

function remainingMs() {
  return Math.max(0, TOTAL_TIMEOUT_MS - (Date.now() - STARTED_AT));
}

function fetchSignal(timeoutMs = 15000) {
  return AbortSignal.timeout(Math.max(250, Math.min(timeoutMs, Math.max(250, remainingMs()))));
}

function pass(name, details = {}) {
  const item = { name, elapsedMs: Date.now() - STARTED_AT, ...details };
  evidence.push(item);
  console.log(`PASS ${name} ${JSON.stringify(item)}`);
}

function skipOptional(name, reason) {
  const item = { name, reason, remainingMs: remainingMs() };
  skipped.push(item);
  console.log(`SKIP ${name} ${JSON.stringify(item)}`);
}

async function freePort() {
  for (;;) {
    const server = net.createServer();
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    const { port } = server.address();
    server.close();
    await once(server, "close");
    if (port !== 8888) return port;
  }
}

function run(command, args, env = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, {
      env: { ...process.env, ...env },
      stdio: ["ignore", "ignore", "pipe"],
    });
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
  child.launchError = null;
  child.on("error", (error) => {
    child.launchError = error;
    console.error(`Failed to launch ${command}: ${error.message}`);
  });
  return child;
}

async function stop(child) {
  if (!child || !child.pid || child.exitCode !== null || child.signalCode !== null) return;
  child.kill("SIGTERM");
  await Promise.race([once(child, "exit"), delay(2000)]);
  if (child.exitCode === null && child.signalCode === null) {
    child.kill("SIGKILL");
    await Promise.race([once(child, "exit"), delay(2000)]);
  }
}

async function waitForHttp(url, predicate, description, timeoutMs = 15000, child = null) {
  const deadline = Date.now() + Math.min(timeoutMs, remainingMs());
  let lastError;
  while (Date.now() < deadline && remainingMs() > 0) {
    if (child?.launchError) throw child.launchError;
    if (child && child.exitCode !== null) {
      throw new Error(`${description}: process exited with code ${child.exitCode}`);
    }
    try {
      const response = await fetch(url, { signal: fetchSignal(2000), redirect: "manual" });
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
  const deadline = Date.now() + Math.min(timeoutMs, remainingMs());
  let lastError;
  while (Date.now() < deadline && remainingMs() > 0) {
    try {
      const value = await predicate();
      if (value) return value;
    } catch (error) {
      lastError = error;
    }
    await delay(40);
  }
  throw new Error(`Timed out waiting for ${description}${lastError ? `: ${lastError}` : ""}`);
}

async function driver(method, route, body) {
  const response = await fetch(`http://127.0.0.1:${driverPort}${route}`, {
    method,
    redirect: "manual",
    signal: fetchSignal(15000),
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

async function execute(script, args = []) {
  return driver("POST", `/session/${sessionId}/execute/sync`, { script, args });
}

async function element(selector) {
  const result = await driver("POST", `/session/${sessionId}/element`, {
    using: "css selector",
    value: selector,
  });
  return result[ELEMENT_KEY];
}

async function click(selector) {
  // HTMX attaches listeners during post-swap processing. Give a fresh swap a
  // beat, then dispatch a DOM click on the current element so this harness does
  // not race WebDriver's stale element hit-testing.
  await delay(25);
  await execute(`
    const target = document.querySelector(arguments[0]);
    if (!target) throw new Error("Missing click target: " + arguments[0]);
    if (!target.closest("#player")) {
      target.scrollIntoView({ block: "center", behavior: "instant" });
    }
    target.click();
    return true;
  `, [selector]);
}

async function sendKeys(selector, text) {
  const id = await element(selector);
  await driver("POST", `/session/${sessionId}/element/${id}/value`, {
    text,
    value: [...text],
  });
}

async function setInput(selector, value) {
  const id = await element(selector);
  await driver("POST", `/session/${sessionId}/element/${id}/clear`, {});
  await driver("POST", `/session/${sessionId}/element/${id}/value`, {
    text: value,
    value: [...value],
  });
}

async function snapshot() {
  if (!sessionId) return null;
  try {
    return await execute(`
      const player = document.getElementById("player");
      const audio = document.getElementById("player-audio");
      return {
        url: location.href,
        title: document.title,
        readyState: document.readyState,
        heading: document.querySelector("#content h1")?.textContent || "",
        content: document.getElementById("content")?.textContent.slice(0, 1000) || "",
        active: document.activeElement ? {
          id: document.activeElement.id,
          tag: document.activeElement.tagName,
          searchFocus: document.activeElement.getAttribute("data-search-focus"),
          feedback: document.activeElement.hasAttribute("data-feedback-status")
        } : null,
        player: player ? {
          state: player.getAttribute("data-playback-state"),
          sessionId: player.getAttribute("data-session-id"),
          queue: player.getAttribute("data-queue-track-ids"),
          queueIndex: player.getAttribute("data-queue-index"),
          candidateSave: player.getAttribute("data-candidate-mix-save-state"),
          fullListen: player.getAttribute("data-full-listen-state")
        } : null,
        audio: audio ? { paused: audio.paused, currentTime: audio.currentTime, src: audio.src } : null
      };
    `);
  } catch {
    return null;
  }
}

async function waitForScript(script, description, timeoutMs = 10000, args = []) {
  const deadline = Date.now() + Math.min(timeoutMs, remainingMs());
  let lastError;
  while (Date.now() < deadline && remainingMs() > 0) {
    try {
      if (await execute(script, args)) return;
    } catch (error) {
      lastError = error;
    }
    await delay(40);
  }
  throw new Error(
    `Timed out waiting for ${description}: ${lastError || "condition was false"}\n${JSON.stringify(await snapshot(), null, 2)}`,
  );
}

async function navigate(pathname) {
  const destination = new URL(pathname, browserUrl);
  assert.equal(destination.origin, new URL(browserUrl).origin, "navigation must stay on the disposable proxy");
  assert.notEqual(Number(destination.port), 8888, "live review port is forbidden");
  await driver("POST", `/session/${sessionId}/url`, { url: destination.href });
  await waitForScript(`
    return document.readyState === "complete" &&
      Boolean(document.getElementById("player")) &&
      Boolean(document.querySelector("#content[hx-history-elt]")) &&
      typeof window.htmx !== "undefined";
  `, `page ${pathname}`, 20000);
  await delay(30);
}

async function back() {
  await driver("POST", `/session/${sessionId}/back`, {});
}

async function forward() {
  await driver("POST", `/session/${sessionId}/forward`, {});
}

async function playerState() {
  return execute(`
    const player = document.getElementById("player");
    const audio = document.getElementById("player-audio");
    if (!player || !audio) return null;
    const warning = document.getElementById("player-mix-save-warning");
    const retry = document.getElementById("player-mix-save-retry");
    const mixStatus = document.getElementById("player-mix-save-status");
    return {
      state: player.getAttribute("data-playback-state"),
      title: document.getElementById("player-track").textContent,
      sessionId: player.getAttribute("data-session-id"),
      playbackId: player.getAttribute("data-track-playback-id"),
      selectionKind: player.getAttribute("data-selection-kind"),
      selectionId: Number(player.getAttribute("data-selection-id")),
      queueState: player.getAttribute("data-queue-state"),
      upNextState: player.getAttribute("data-up-next-state"),
      queueIds: player.getAttribute("data-queue-track-ids").split(",").filter(Boolean).map(Number),
      queueIndex: Number(player.getAttribute("data-queue-index")),
      queueExhausted: player.getAttribute("data-queue-exhausted") === "true",
      listenedMs: Number(player.getAttribute("data-listened-ms")),
      fullListenState: player.getAttribute("data-full-listen-state"),
      candidateSaveState: player.getAttribute("data-candidate-mix-save-state"),
      unrecorded: Number(player.getAttribute("data-unrecorded-full-listen-count")),
      warningVisible: warning && !warning.hidden,
      warning: document.getElementById("player-mix-save-warning-text").textContent,
      retryVisible: retry && !retry.hidden,
      retryDisabled: retry ? retry.disabled : null,
      mixStatusVisible: mixStatus && !mixStatus.hidden,
      mixStatus: mixStatus ? mixStatus.textContent : "",
      currentTime: audio.currentTime,
      duration: Number.isFinite(audio.duration) ? audio.duration : null,
      paused: audio.paused,
      ended: audio.ended,
      src: audio.src,
      prebufferSwaps: Number(player.getAttribute("data-prebuffer-swaps") || "0")
    };
  `);
}

async function waitForPlaying(description = "real Track playback") {
  await waitForScript(`
    const player = document.getElementById("player");
    return player.getAttribute("data-queue-state") === "ready" &&
      player.getAttribute("data-playback-state") === "playing" &&
      Boolean(player.getAttribute("data-session-id")) &&
      !document.getElementById("player-audio").paused;
  `, description, 15000);
  return playerState();
}

async function pausePlayback() {
  const state = await playerState();
  if (state && !state.paused) await click("#player-toggle");
  await waitForScript(`return document.getElementById("player-audio").paused;`, "paused playback");
  return playerState();
}

async function markPlayer() {
  const state = await playerState();
  await execute(`
    window.__repairPersistent = {
      player: document.getElementById("player"),
      audio: document.getElementById("player-audio"),
      prebuffer: document.getElementById("player-audio-prebuffer"),
      sessionId: document.getElementById("player").getAttribute("data-session-id"),
      queue: document.getElementById("player").getAttribute("data-queue-track-ids"),
      queueIndex: document.getElementById("player").getAttribute("data-queue-index")
    };
    return true;
  `);
  return state;
}

async function assertPlayerIdentity(description) {
  const result = await execute(`
    const expected = window.__repairPersistent;
    const player = document.getElementById("player");
    if (!expected || !player) return { ok: false, reason: "missing marker/player" };
    const actual = {
      player: player === expected.player,
      audio: document.getElementById("player-audio") === expected.audio,
      prebuffer: document.getElementById("player-audio-prebuffer") === expected.prebuffer,
      sessionId: player.getAttribute("data-session-id") === expected.sessionId,
      queue: player.getAttribute("data-queue-track-ids") === expected.queue,
      queueIndex: player.getAttribute("data-queue-index") === expected.queueIndex
    };
    return { ok: Object.values(actual).every(Boolean), checks: actual, state: {
      sessionId: player.getAttribute("data-session-id"),
      queue: player.getAttribute("data-queue-track-ids"),
      queueIndex: player.getAttribute("data-queue-index")
    } };
  `);
  assert.equal(result.ok, true, `${description}: ${JSON.stringify(result)}`);
  return result;
}

async function earnFullListen(expectedState) {
  let state = await playerState();
  assert.equal(state.fullListenState, "none", `new Queue Track must start uncaptured: ${JSON.stringify(state)}`);
  if (state.paused) {
    await click("#player-toggle");
    await waitForPlaying("resume before Full Listen");
  }
  await execute(`document.getElementById("player-audio").playbackRate = 4; return true;`);
  await waitForScript(`
    return document.getElementById("player").getAttribute("data-full-listen-state") === arguments[0] &&
      Number(document.getElementById("player").getAttribute("data-listened-ms")) > 0;
  `, `real media Full Listen ${expectedState}`, 15000, [expectedState]);
  // Leave real audio playing at normal rate so failure/retry assertions can
  // prove the save workflow itself does not pause or replace it.
  await execute(`document.getElementById("player-audio").playbackRate = 1; return true;`);
  state = await playerState();
  assert.equal(state.fullListenState, expectedState, JSON.stringify(state));
  return state;
}

function createGate(name) {
  if (!gates.has(name)) {
    let resolve;
    const promise = new Promise((res) => { resolve = res; });
    gates.set(name, { promise, resolve, open: false });
  }
  return gates.get(name).promise;
}

function openGate(name) {
  const gate = gates.get(name);
  assert.ok(gate, `unknown gate ${name}`);
  gate.open = true;
  gate.resolve();
}

function openAllGates() {
  for (const [name, gate] of gates) {
    gate.open = true;
    gate.resolve();
  }
}

function jsonDirective(status, value) {
  const body = Buffer.from(JSON.stringify(value));
  return {
    status,
    body,
    headers: { "Content-Type": "application/json" },
  };
}

function sendBuffered(req, res, record, status, headers, body) {
  if (res.writableEnded || res.destroyed) {
    record.clientClosed = true;
    return;
  }
  const outgoing = { ...headers, connection: "close" };
  delete outgoing["transfer-encoding"];
  delete outgoing["keep-alive"];
  outgoing["content-length"] = String(body.length);
  record.clientStatus = status;
  record.clientBody = body.toString();
  record.sentAt = Date.now();
  res.writeHead(status, outgoing);
  res.end(body);
}

async function handleProxyRequest(req, res, body, appPort) {
  const record = {
    index: requests.length,
    method: req.method,
    path: req.url,
    headers: { ...req.headers },
    body: body.toString(),
    upstreamStatus: null,
    responseBody: null,
    clientStatus: null,
    clientBody: null,
    held: null,
    sentAt: null,
  };
  requests.push(record);
  const url = new URL(req.url, "http://127.0.0.1");
  try {
    let directive = {};
    if (url.pathname.endsWith("/artwork")) {
      directive = { status: 404, body: Buffer.from("artwork isolated by repair UI suite"), headers: { "Content-Type": "text/plain" } };
    } else if (proxyInterceptor) {
      directive = await proxyInterceptor(record, req, body) || {};
    }
    if (directive.status) {
      sendBuffered(req, res, record, directive.status, directive.headers || {}, directive.body || Buffer.alloc(0));
      return;
    }

    const headers = { ...req.headers, host: `127.0.0.1:${appPort}`, connection: "close" };
    // The browser uses the random proxy origin. Rewrite only its Origin to the
    // also-disposable app origin so the real same-origin guard can be exercised.
    if (headers.origin) headers.origin = appUrl;
    delete headers["content-length"];
    if (body.length > 0) headers["content-length"] = String(body.length);
    record.upstreamOrigin = headers.origin || null;

    const upstream = http.request({
      host: "127.0.0.1",
      port: appPort,
      path: req.url,
      method: req.method,
      headers,
    }, (response) => {
      const chunks = [];
      response.on("data", (chunk) => chunks.push(chunk));
      response.on("end", async () => {
        const responseBody = Buffer.concat(chunks);
        record.upstreamStatus = response.statusCode;
        record.responseBody = responseBody.toString();
        try {
          if (directive.holdResponse) {
            record.held = directive.holdResponse;
            await createGate(directive.holdResponse);
          }
          sendBuffered(req, res, record, response.statusCode, response.headers, responseBody);
        } catch (error) {
          record.proxyError = String(error);
          if (!res.writableEnded && !res.destroyed) {
            res.writeHead(502, { "Content-Type": "text/plain", Connection: "close" });
            res.end(String(error));
          }
        }
      });
    });
    upstream.setTimeout(20000, () => upstream.destroy(new Error(`upstream timeout ${req.method} ${req.url}`)));
    upstream.on("error", (error) => {
      record.proxyError = String(error);
      if (!res.writableEnded && !res.destroyed) {
        sendBuffered(req, res, record, 502, { "Content-Type": "text/plain" }, Buffer.from(String(error)));
      }
    });
    upstream.end(body);
  } catch (error) {
    record.proxyError = String(error);
    if (!res.writableEnded && !res.destroyed) {
      sendBuffered(req, res, record, 502, { "Content-Type": "text/plain" }, Buffer.from(String(error)));
    }
  }
}

async function startProxy(appPort) {
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on("data", (chunk) => chunks.push(chunk));
    req.on("end", () => {
      handleProxyRequest(req, res, Buffer.concat(chunks), appPort).catch((error) => {
        if (!res.writableEnded && !res.destroyed) {
          res.writeHead(502, { "Content-Type": "text/plain", Connection: "close" });
          res.end(String(error));
        }
      });
    });
  });
  for (;;) {
    server.listen(0, "127.0.0.1");
    await once(server, "listening");
    if (server.address().port !== 8888) return server;
    server.close();
    await once(server, "close");
  }
}

async function closeProxy() {
  if (!proxyServer) return;
  const server = proxyServer;
  proxyServer = null;
  const closed = once(server, "close");
  server.close();
  if (typeof server.closeAllConnections === "function") server.closeAllConnections();
  await Promise.race([closed, delay(2000)]);
}

function requestPath(record) {
  return new URL(record.path, "http://127.0.0.1");
}

function fullListenRequests() {
  return requests.filter((record) => record.method === "PUT" && record.path.includes("/full-listen"));
}

function candidateSaveRequests() {
  return requests.filter((record) => record.method === "POST" && requestPath(record).pathname === "/api/mix-candidates/save");
}

function purgeRequests() {
  return requests.filter((record) => record.method === "POST" && /\/musicbrainz\/purge$/.test(requestPath(record).pathname));
}

async function appText(pathname, expectedStatus = 200) {
  const response = await fetch(new URL(pathname, appUrl), {
    signal: fetchSignal(15000),
    redirect: "manual",
  });
  const body = await response.text();
  assert.equal(response.status, expectedStatus, `${pathname}: ${body.slice(0, 500)}`);
  return body;
}

async function appJson(pathname, expectedStatus = 200) {
  const body = await appText(pathname, expectedStatus);
  return body ? JSON.parse(body) : null;
}

function scalar(sql, ...params) {
  const row = db.prepare(sql).get(...params);
  return Number(Object.values(row)[0]);
}

function tableCount(table) {
  assert.match(table, /^[a-z_]+$/);
  return scalar(`SELECT COUNT(*) AS n FROM ${table}`);
}

function openDatabase() {
  db = new DatabaseSync(databasePath);
  db.exec("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;");
  hostId = Number(db.prepare("SELECT id FROM users WHERE role = 'host'").get().id);
}

async function seedSearchFixtures(musicDir) {
  // Search/browse require a preferred Media File. Add 26 inexpensive disposable
  // copies after the four-file startup scan, then mark only these extra Tracks
  // Not interested so Candidate generation still has exactly the original four.
  // The long watcher debounce prevents these direct fixtures causing a mid-test
  // rescan; no production or live Music/Data path is touched.
  for (let index = 1; index <= 26; index += 1) {
    const suffix = String(index).padStart(2, "0");
    const relativePath = `search-${suffix}.ogg`;
    const destination = path.join(musicDir, relativePath);
    await copyFile(path.join(musicDir, "repair-1.ogg"), destination);
    const mediaStat = await stat(destination, { bigint: true });
    const artist = db.prepare("INSERT INTO artists (name) VALUES (?)").run(`Repair Artist ${suffix}`);
    const extraArtistId = Number(artist.lastInsertRowid);
    const album = db.prepare("INSERT INTO albums (title, album_artist_id) VALUES (?, ?)").run(`Repair Album ${suffix}`, extraArtistId);
    const extraAlbumId = Number(album.lastInsertRowid);
    const track = db.prepare(`
      INSERT INTO tracks (normalized_identity_key, title, album_id, disc_number, track_number, year, genre, duration_ms)
      VALUES (?, ?, ?, 1, 1, 2026, 'Rock', 8000)
    `).run(`repair-ui-search-${suffix}`, `Repair Extra ${suffix}`, extraAlbumId);
    const trackId = Number(track.lastInsertRowid);
    db.prepare("INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, 0)").run(trackId, extraArtistId);
    const media = db.prepare(`
      INSERT INTO media_files (track_id, path, file_size, modified_ns, fidelity_rank)
      VALUES (?, ?, ?, ?, 0)
    `).run(trackId, relativePath, mediaStat.size, mediaStat.mtimeNs);
    db.prepare("UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?").run(Number(media.lastInsertRowid), trackId);
    db.prepare(`
      INSERT INTO recommendation_feedback
        (user_id, track_id, artist_id, source_track_id, anchor_track_id, signal, context, schema_version, ranker_version)
      VALUES (?, ?, NULL, ?, ?, 'not_interested', 'fixture:search-exclusion', 1, 'repair-ui-browser')
    `).run(hostId, trackId, trackId, trackId);
  }
  assert.equal(scalar("SELECT COUNT(*) AS n FROM artists"), 27);
  assert.equal(scalar("SELECT COUNT(*) AS n FROM albums"), 27);
  assert.equal(scalar("SELECT COUNT(*) AS n FROM tracks"), 30);
  assert.equal(scalar("SELECT COUNT(*) AS n FROM media_files"), 30);
}

function seedTrackLike(trackId) {
  const existing = db.prepare("SELECT id FROM recommendation_feedback WHERE user_id = ? AND track_id = ?").get(hostId, trackId);
  if (existing) {
    db.prepare(`
      UPDATE recommendation_feedback SET signal = 'like', artist_id = NULL,
        source_track_id = ?, anchor_track_id = ?, context = 'track:seed', updated_at = created_at
      WHERE id = ?
    `).run(trackId, trackId, existing.id);
  } else {
    db.prepare(`
      INSERT INTO recommendation_feedback
        (user_id, track_id, artist_id, source_track_id, anchor_track_id, signal, context, schema_version, ranker_version)
      VALUES (?, ?, NULL, ?, ?, 'like', 'track:seed', 1, 'repair-ui-browser')
    `).run(hostId, trackId, trackId, trackId);
  }
}

function feedbackForTrack(trackId) {
  return db.prepare("SELECT * FROM recommendation_feedback WHERE user_id = ? AND track_id = ?").get(hostId, trackId);
}

function feedbackForArtist(artist) {
  return db.prepare("SELECT * FROM recommendation_feedback WHERE user_id = ? AND artist_id = ?").get(hostId, artist);
}

async function makeTrack(destination, title, trackNumber) {
  await run(FFMPEG, [
    "-v", "error", "-y", "-stream_loop", "15", "-i", FIXTURE,
    "-t", "8", "-map_metadata", "-1", "-c:a", "libvorbis",
    "-metadata", `title=${title}`,
    "-metadata", "artist=Repair Artist",
    "-metadata", "album=Repair Album",
    "-metadata", "album_artist=Repair Artist",
    "-metadata", `track=${trackNumber}`,
    "-metadata", "genre=Rock",
    destination,
  ]);
}

async function installHistoryProbe() {
  await execute(`
    window.__repairHistoryEvents = [];
    window.__repairDeliverStaleHistory = false;
    document.addEventListener("htmx:historyCacheMiss", function (event) {
      window.__repairHistoryEvents.push({ type: "miss", path: event.detail && event.detail.path, at: Date.now() });
      const xhr = event.detail && event.detail.xhr;
      if (!xhr || xhr.__repairAbortWrapped) return;
      xhr.__repairAbortWrapped = true;
      const nativeAbort = xhr.abort.bind(xhr);
      xhr.abort = function (...args) {
        if (window.__repairDeliverStaleHistory) {
          window.__repairHistoryEvents.push({ type: "abort-suppressed-for-late-load", path: event.detail.path, at: Date.now() });
          return undefined;
        }
        return nativeAbort(...args);
      };
    });
    document.addEventListener("htmx:historyRestore", function (event) {
      window.__repairHistoryEvents.push({
        type: "restore", path: location.pathname + location.search + location.hash,
        cacheMiss: Boolean(event.detail && event.detail.cacheMiss), at: Date.now()
      });
    });
    return true;
  `);
}

async function historyEvents() {
  return execute("return window.__repairHistoryEvents || [];");
}

async function waitForHistoryRestore(count, description) {
  await waitForScript(`return (window.__repairHistoryEvents || []).filter((event) => event.type === "restore").length >= arguments[0];`, description, 10000, [count]);
}

async function historySuite() {
  await navigate(`/albums/${albumId}`);
  const renderedAlbumIds = await execute(`
    return Array.from(document.querySelectorAll(".album [data-play-track]"))
      .map((button) => Number(button.getAttribute("data-track-id")));
  `);
  assert.deepEqual(renderedAlbumIds, albumIds);
  // Keep this identity-only playback far below the Full Listen threshold;
  // the Candidate scenario later uses explicit 4x real-media threshold crossings.
  await execute(`
    const audio = document.getElementById("player-audio");
    audio.defaultPlaybackRate = 0.25;
    audio.playbackRate = 0.25;
    return true;
  `);
  await click(`.album [data-play-track][data-track-id="${albumIds[0]}"]`);
  await waitForPlaying("history fixture playback");
  await pausePlayback();
  const original = await markPlayer();
  assert.deepEqual(original.queueIds, albumIds);
  assert.equal(original.upNextState, "disabled");
  await installHistoryProbe();

  await click(`#content a[href="/tracks/${albumIds[0]}"]`);
  await waitForScript(`return location.pathname === "/tracks/${albumIds[0]}" && Boolean(document.querySelector(".track-detail"));`, "HTMX Track entry");
  await click('.sidebar-nav a[href="/search"]');
  await waitForScript(`return location.pathname === "/search" && Boolean(document.querySelector("[data-search-form]"));`, "HTMX Search entry");
  await click('.sidebar-nav a[href="/mixes"]');
  await waitForScript(`return location.pathname === "/mixes" && Boolean(document.querySelector(".mix-grid"));`, "HTMX Mixes entry");
  await click('a.mix-open[href*="candidate=discovery"]');
  await waitForScript(`
    return location.pathname === "/mixes" && location.hash === "#mix-candidate-discovery" &&
      document.activeElement === document.getElementById("mix-candidate-discovery") &&
      document.title === "Daily Mixes · my-buddy-matt";
  `, "Candidate hash focus and title");
  await assertPlayerIdentity("initial HTMX entries");

  // Real history traversal: each Back/Forward must restore content/title/focus
  // while preserving the exact player, audio, Session, and Queue. Depending on
  // HTMX's browser-cache state this may be a cache hit or a full-document miss;
  // both paths are valid as long as identity and ordering remain intact.
  let historyHits = 0;
  let historyMisses = 0;
  for (const step of [
    { direction: "back", path: "/mixes", hash: "", title: "Daily Mixes · my-buddy-matt" },
    { direction: "back", path: "/search", hash: "", title: "Search your Library · my-buddy-matt" },
    { direction: "forward", path: "/mixes", hash: "", title: "Daily Mixes · my-buddy-matt" },
    { direction: "forward", path: "/mixes", hash: "#mix-candidate-discovery", title: "Daily Mixes · my-buddy-matt" },
  ]) {
    const before = await historyEvents();
    const restores = before.filter((event) => event.type === "restore").length;
    const missesBefore = before.filter((event) => event.type === "miss").length;
    if (step.direction === "back") await back(); else await forward();
    await waitForHistoryRestore(restores + 1, `history restore ${step.direction} ${step.path}${step.hash}`);
    await waitForScript(`
      return location.pathname === arguments[0] && location.hash === arguments[1] &&
        document.title === arguments[2];
    `, `history location/title ${step.path}${step.hash}`, 10000, [step.path, step.hash, step.title]);
    const after = await historyEvents();
    if (after.filter((event) => event.type === "miss").length > missesBefore) historyMisses += 1;
    else historyHits += 1;
    await assertPlayerIdentity(`history ${step.direction} ${step.path}${step.hash}`);
    if (step.hash) {
      assert.equal(await execute(`return document.activeElement === document.getElementById("mix-candidate-discovery");`), true);
    }
  }

  // Clearing only HTMX's cache before each traversal forces real full-document
  // raw history misses (navigating away can itself save the current page).
  for (const step of [
    { direction: "back", path: "/mixes", hash: "" },
    { direction: "forward", path: "/mixes", hash: "#mix-candidate-discovery" },
  ]) {
    await execute(`localStorage.removeItem("htmx-history-cache"); return true;`);
    const before = await historyEvents();
    const restores = before.filter((event) => event.type === "restore").length;
    const misses = before.filter((event) => event.type === "miss").length;
    if (step.direction === "back") await back(); else await forward();
    await waitForHistoryRestore(restores + 1, `cache-miss restore ${step.direction} ${step.path}${step.hash}`);
    await waitForScript(`return location.pathname === arguments[0] && location.hash === arguments[1];`, "cache-miss location", 10000, [step.path, step.hash]);
    const after = await historyEvents();
    assert.equal(after.filter((event) => event.type === "miss").length, misses + 1, "cache miss was not observed");
    await assertPlayerIdentity(`cache miss ${step.direction} ${step.path}${step.hash}`);
    if (step.hash) {
      await waitForScript(`return document.activeElement === document.getElementById("mix-candidate-discovery") && document.title === "Daily Mixes · my-buddy-matt";`, "cache-miss hash focus/title");
    }
  }

  // Force two raw misses, hold the older /mixes response and the newer /search
  // response, then release new->old. Native abort is suppressed only here so the
  // older real load is guaranteed to arrive after the newer restore.
  await execute(`localStorage.removeItem("htmx-history-cache"); window.__repairDeliverStaleHistory = true; return true;`);
  createGate("historyOld");
  createGate("historyNew");
  proxyInterceptor = async (record, req) => {
    const url = requestPath(record);
    if (req.method === "GET" && req.headers["hx-history-restore-request"] === "true" && url.pathname === "/mixes" && url.search === "") {
      record.held = "historyOld";
      await createGate("historyOld");
    } else if (req.method === "GET" && req.headers["hx-history-restore-request"] === "true" && url.pathname === "/search" && url.search === "") {
      record.held = "historyNew";
      await createGate("historyNew");
    }
    return {};
  };
  const beforeOrdering = await historyEvents();
  const restoreCount = beforeOrdering.filter((event) => event.type === "restore").length;
  await back();
  await waitForNode(() => requests.find((record) => record.held === "historyOld"), "older history request held");
  await back();
  await waitForNode(() => requests.find((record) => record.held === "historyNew"), "newer history request held");
  openGate("historyNew");
  await waitForHistoryRestore(restoreCount + 1, "newer history response restored first");
  await waitForScript(`return location.pathname === "/search" && document.title === "Search your Library · my-buddy-matt" && Boolean(document.querySelector("[data-search-form]"));`, "newer Search content");
  await assertPlayerIdentity("newer out-of-order history response");
  openGate("historyOld");
  await waitForNode(() => requests.find((record) => record.held === "historyOld" && record.sentAt), "older history response released last");
  await delay(200);
  assert.equal(await execute(`return location.pathname === "/search" && document.title === "Search your Library · my-buddy-matt" && Boolean(document.querySelector("[data-search-form]"));`), true, "stale history response replaced newer content/title");
  assert.equal((await historyEvents()).filter((event) => event.type === "restore").length, restoreCount + 1, "stale history response emitted another restore");
  await assertPlayerIdentity("older out-of-order history response rejected");
  proxyInterceptor = null;
  await execute(`window.__repairDeliverStaleHistory = false; return true;`);

  pass("1-history", {
    traversalCacheHits: historyHits,
    traversalCacheMisses: historyMisses,
    forcedCacheMisses: 2,
    outOfOrder: "new /search restored before old /mixes; old load rejected",
    sessionId: original.sessionId,
    queueIds: original.queueIds,
    exactPlayerAndBothAudioElements: true,
    hashFocusAndTitle: true,
  });
}

async function assertSearchFocus(category) {
  await waitForScript(`
    const active = document.activeElement;
    return active && active.getAttribute("data-search-focus") === arguments[0] &&
      !document.querySelector("[data-search-form]").hasAttribute("aria-busy");
  `, `intentional Search focus ${category}`, 10000, [category]);
  const focus = await execute(`
    const active = document.activeElement;
    return {
      category: active.getAttribute("data-search-focus"),
      id: active.id,
      inPager: Boolean(active.closest(".search-pagination")),
      text: active.textContent.replace(/\\s+/g, " ").trim()
    };
  `);
  assert.equal(focus.category, category);
  assert.equal(focus.inPager, false);
  return focus;
}

async function searchSuite() {
  const focuses = {};
  await navigate("/search");
  await setInput("[data-search-input]", "Repair");
  await click("[data-search-submit]");
  await waitForScript(`return new URLSearchParams(location.search).get("q") === "Repair" && Boolean(document.getElementById("search-status"));`, "global Search results");
  focuses.global = await assertSearchFocus("global");
  assert.ok(await execute(`return document.querySelectorAll(".search-result").length > 0;`));

  await click('section[data-search-category="artists"] a[data-search-page-link][rel="next"]');
  focuses.artists = await assertSearchFocus("artists");
  await click('section[data-search-category="albums"] a[data-search-page-link][rel="next"]');
  focuses.albums = await assertSearchFocus("albums");
  await click('section[data-search-category="tracks"] a[data-search-page-link][rel="next"]');
  focuses.tracks = await assertSearchFocus("tracks");

  await navigate("/artists");
  assert.ok(await execute(`return Boolean(document.querySelector('[data-search-category="browse"][rel="next"]'));`));
  await click('[data-search-category="browse"][rel="next"]');
  focuses.artistsBrowse = await assertSearchFocus("browse");
  assert.equal(await execute(`
    const focus = document.activeElement;
    const grid = document.getElementById("artist-grid");
    return Boolean(grid && (focus.compareDocumentPosition(grid) & Node.DOCUMENT_POSITION_FOLLOWING));
  `), true, "Artists browse focus must be the summary above rows");

  await navigate("/albums");
  assert.ok(await execute(`return Boolean(document.querySelector('[data-search-category="browse"][rel="next"]'));`));
  await click('[data-search-category="browse"][rel="next"]');
  focuses.albumsBrowse = await assertSearchFocus("browse");
  assert.equal(await execute(`
    const focus = document.activeElement;
    const rows = document.querySelector(".album-list");
    return Boolean(rows && (focus.compareDocumentPosition(rows) & Node.DOCUMENT_POSITION_FOLLOWING));
  `), true, "Albums browse focus must be the summary above rows");

  // A real Search response held while a newer sidebar navigation completes:
  // the late Search response must not replace Artists content, title, or focus.
  await navigate("/search");
  await execute(`
    window.__repairDeliverStaleSearch = true;
    document.addEventListener("htmx:beforeRequest", function (event) {
      const form = event.detail && event.detail.elt && event.detail.elt.closest
        ? event.detail.elt.closest("[data-search-form]") : null;
      const xhr = event.detail && event.detail.xhr;
      if (!form || !xhr || xhr.__repairSearchAbortWrapped) return;
      xhr.__repairSearchAbortWrapped = true;
      const nativeAbort = xhr.abort.bind(xhr);
      xhr.abort = function (...args) {
        if (window.__repairDeliverStaleSearch) return undefined;
        return nativeAbort(...args);
      };
    });
    return true;
  `);
  createGate("searchOld");
  proxyInterceptor = async (record, req) => {
    const url = requestPath(record);
    if (req.method !== "GET" || url.pathname !== "/search") return {};
    if (url.searchParams.get("q") === "Repair Old") return { holdResponse: "searchOld" };
    return {};
  };
  await setInput("[data-search-input]", "Repair Old");
  await execute(`
    const form = document.querySelector("[data-search-form]");
    const button = form.querySelector("[data-search-submit]");
    if (button) button.disabled = false;
    form.requestSubmit();
    return true;
  `);
  await waitForNode(() => requests.find((record) => record.held === "searchOld"), "older Search response held");
  await click('.sidebar-nav a[href="/artists"]');
  await waitForScript(`return location.pathname === "/artists" && Boolean(document.getElementById("artist-grid"));`, "newer Artists navigation installed");
  const newestText = await execute(`return document.getElementById("content").textContent;`);
  openGate("searchOld");
  await waitForNode(() => requests.find((record) => record.held === "searchOld" && record.sentAt), "older Search response released last");
  await delay(250);
  assert.equal(await execute(`return location.pathname;`), "/artists");
  assert.equal(await execute(`return document.getElementById("content").textContent;`), newestText, "stale Search response replaced newer content");
  assert.equal(await execute(`return document.title;`), "Artists · my-buddy-matt", "stale Search response replaced newer title");
  proxyInterceptor = null;
  await execute(`window.__repairDeliverStaleSearch = false; return true;`);

  pass("5-search", {
    focuses,
    staleResponseOrder: "newer Artists navigation installed before old Search response; late swap/title/focus rejected",
    realPagination: { artists: 27, albums: 27, tracks: 30 },
  });
}

async function candidateSuite() {
  await navigate("/mixes?candidate=discovery#mix-candidate-discovery");
  await waitForScript(`return Boolean(document.querySelector('[data-selected-mix-kind="discovery"] [data-play-mix]'));`, "selected Discovery Candidate");
  const candidateIds = await execute(`
    return Array.from(document.querySelectorAll('[data-selected-mix-kind="discovery"] [data-play-track]'))
      .map((button) => Number(button.getAttribute("data-track-id")));
  `);
  assert.equal(candidateIds.length, 4, `expected four disposable Candidate Tracks: ${candidateIds}`);
  assert.equal(await execute(`return document.querySelectorAll(".mix-card[data-play-mix]").length;`), 0, "summary cards must not own incomplete Play Mix controls");
  const playMix = await execute(`
    const button = document.querySelector('[data-selected-mix-kind="discovery"] [data-play-mix]');
    return { generationKey: button.getAttribute("data-mix-generation-key"), mixId: button.getAttribute("data-mix-id") };
  `);
  assert.ok(playMix.generationKey);
  assert.equal(playMix.mixId, null);

  createGate("candidateInitial");
  createGate("candidateRetry");
  proxyInterceptor = async (record, req) => {
    const url = requestPath(record);
    const upNext = url.pathname.match(/^\/api\/tracks\/(\d+)\/up-next$/);
    if (req.method === "GET" && upNext) {
      return jsonDirective(200, {
        status: "stale", anchor_track_id: Number(upNext[1]), candidates: [],
        provenance: null, current_provenance: null,
      });
    }
    const genre = url.pathname.match(/^\/api\/tracks\/(\d+)\/genre-continuation$/);
    if (req.method === "POST" && genre) {
      const payload = JSON.parse(record.body);
      return jsonDirective(200, {
        track: null, anchor_track_id: Number(genre[1]), matched_genres: [],
        after_track_id: payload.after_track_id, wrapped: false, exhausted: true,
      });
    }
    if (req.method === "POST" && url.pathname === "/api/mix-candidates/save") {
      const attempt = candidateSaveRequests().length;
      if (attempt === 1) {
        record.held = "candidateInitial";
        await createGate("candidateInitial");
        return jsonDirective(400, { error: "injected permanent Candidate-save failure" });
      }
      if (attempt === 2) return { holdResponse: "candidateRetry" };
    }
    return {};
  };

  const beforeSessions = tableCount("playback_sessions");
  const beforeListens = tableCount("track_full_listens");
  assert.equal(beforeSessions, 0);
  assert.equal(beforeListens, 0);
  await execute(`
    const audio = document.getElementById("player-audio");
    audio.defaultPlaybackRate = 0.25;
    audio.playbackRate = 0.25;
    return true;
  `);
  await click('[data-selected-mix-kind="discovery"] [data-play-mix]');
  let state = await waitForPlaying("unsaved dedicated Candidate Play Mix");
  await waitForNode(() => candidateSaveRequests().length === 1 && requests.find((record) => record.held === "candidateInitial"), "initial Candidate save delayed");
  state = await playerState();
  assert.deepEqual(state.queueIds, candidateIds, "dedicated Play Mix must capture full selected order");
  assert.equal(state.queueIndex, 0);
  assert.equal(state.selectionKind, "track", "selection remains provisional while save is unresolved");
  assert.equal(state.candidateSaveState, "pending");
  assert.equal(state.mixStatusVisible, true);
  assert.equal(state.mixStatus, "Saving Mix; listening history is paused…");
  const originalSession = state.sessionId;
  const originalPlayback = state.playbackId;

  await earnFullListen("pending");
  assert.equal(fullListenRequests().length, 0, "starting Track submitted while Candidate save was unresolved");
  await click("#player-skip");
  await waitForScript(`return document.getElementById("player").getAttribute("data-queue-index") === "1";`, "second Candidate Queue Track");
  await waitForPlaying("second Candidate Queue Track");
  await earnFullListen("pending");
  assert.equal(fullListenRequests().length, 0, "later Queue Track submitted while Candidate save was unresolved");
  assert.equal(tableCount("playback_sessions"), 0);
  assert.equal(tableCount("track_full_listens"), 0);

  openGate("candidateInitial");
  await waitForScript(`return document.getElementById("player").getAttribute("data-candidate-mix-save-state") === "failed";`, "permanent Candidate-save failure");
  state = await playerState();
  assert.equal(state.paused, false, "Candidate-save failure must not pause real audio");
  assert.equal(state.warningVisible, true);
  assert.equal(state.warning, "Mix not saved; listening history paused");
  assert.equal(state.retryVisible, true);
  assert.equal(state.retryDisabled, false);
  assert.equal(state.unrecorded, 2);
  assert.equal(state.mixStatus, "Full Listens while the Mix is unsaved are unrecorded.");
  assert.equal(fullListenRequests().length, 0);
  assert.equal(tableCount("playback_sessions"), 0);
  assert.equal(tableCount("track_full_listens"), 0);

  // A listen after failure but before Retry is also permanently unrecorded.
  await click("#player-skip");
  await waitForScript(`return document.getElementById("player").getAttribute("data-queue-index") === "2";`, "third Candidate Queue Track");
  await waitForPlaying("third Candidate Queue Track after save failure");
  await earnFullListen("unrecorded");
  state = await playerState();
  assert.equal(state.unrecorded, 3);
  assert.equal(fullListenRequests().length, 0, "failed Candidate gate submitted a Track/Mix listen");
  assert.equal(tableCount("playback_sessions"), 0);
  assert.equal(tableCount("track_full_listens"), 0);

  // Retry reaches the real app, but its response is held. A fourth Queue listen
  // crosses while Retry is unresolved and still has no Track/Mix submission.
  await click("#player-mix-save-retry");
  await waitForNode(() => candidateSaveRequests().length === 2 && requests.find((record) => record.held === "candidateRetry"), "Retry response delayed after real upstream save");
  state = await playerState();
  assert.equal(state.candidateSaveState, "pending");
  assert.equal(state.warningVisible, true);
  assert.equal(state.warning, "Mix not saved; listening history paused");
  assert.equal(state.retryDisabled, true);
  assert.equal(state.mixStatus, "Saving Mix; listening history remains paused…");
  await click("#player-skip");
  await waitForScript(`return document.getElementById("player").getAttribute("data-queue-index") === "3";`, "fourth Candidate Queue Track");
  await waitForPlaying("fourth Candidate Queue Track during Retry");
  await earnFullListen("pending");
  assert.equal(fullListenRequests().length, 0, "Retry-pending Queue listen was submitted early");
  assert.equal(tableCount("playback_sessions"), 0);
  assert.equal(tableCount("track_full_listens"), 0);

  openGate("candidateRetry");
  await waitForScript(`
    return document.getElementById("player").getAttribute("data-candidate-mix-save-state") === "saved" &&
      document.getElementById("player").getAttribute("data-full-listen-state") === "recorded";
  `, "Retry success and deferred Mix-attributed Full Listen", 15000);
  await waitForNode(() => fullListenRequests().length === 1 && fullListenRequests()[0].sentAt, "deferred Full Listen response");
  await pausePlayback();
  state = await playerState();
  const saves = candidateSaveRequests();
  assert.equal(saves.length, 2);
  assert.equal(saves[0].body, saves[1].body, "Retry must serialize the identical Candidate-save body");
  assert.equal(saves[0].clientStatus, 400);
  assert.equal(saves[1].upstreamStatus, 201);
  const saveResult = JSON.parse(saves[1].responseBody);
  const mixId = Number(saveResult.mix_id);
  assert.ok(mixId > 0);
  assert.equal(state.selectionKind, "mix");
  assert.equal(state.selectionId, mixId);
  assert.equal(state.sessionId, originalSession);
  assert.deepEqual(state.queueIds, candidateIds);
  assert.equal(state.queueIndex, 3);
  assert.equal(state.unrecorded, 3, "Retry must not backfill earlier unrecorded listens");
  assert.equal(state.warningVisible, false);
  assert.equal(state.mixStatus, "Mix saved; listening history resumed. Earlier Full Listens remain unrecorded.");

  const listenRequest = fullListenRequests()[0];
  assert.equal(listenRequest.upstreamStatus, 201);
  const payload = JSON.parse(listenRequest.body);
  assert.equal(payload.track_id, candidateIds[3]);
  assert.deepEqual(payload.session.selection, { kind: "mix", id: mixId });
  assert.equal(payload.session.starting_track_id, candidateIds[0]);
  assert.equal(payload.session.starting_track_playback_id, originalPlayback);
  assert.equal(tableCount("playback_sessions"), 1);
  assert.equal(tableCount("track_full_listens"), 1);
  assert.equal(scalar("SELECT COUNT(*) AS n FROM track_full_listens WHERE track_id = ?", candidateIds[3]), 1);
  assert.equal(scalar("SELECT COUNT(*) AS n FROM track_full_listens WHERE track_id IN (?, ?, ?)", candidateIds[0], candidateIds[1], candidateIds[2]), 0);
  const storedSession = db.prepare("SELECT selection_kind, selected_mix_id FROM playback_sessions WHERE id = ?").get(originalSession);
  assert.equal(storedSession.selection_kind, "mix");
  assert.equal(Number(storedSession.selected_mix_id), mixId);
  proxyInterceptor = null;

  candidateContext = {
    candidateIds,
    mixId,
    originalSession,
    originalPlayback,
    candidatePath: "/mixes?candidate=discovery#mix-candidate-discovery",
  };
  pass("2-candidate-play-mix", {
    candidateIds,
    fullSelectedOrderPreserved: true,
    initialSaveStatus: 400,
    retrySaveStatus: 201,
    unrecordedEarlierListens: 3,
    submittedWhileUnresolved: 0,
    retryDeferredListen: { trackId: candidateIds[3], selection: payload.session.selection },
    storedSessions: 1,
    storedFullListens: 1,
    mixId,
  });
  return candidateContext;
}

async function openMixDisclosures(trackId, rootSelector) {
  await execute(`
    const root = document.querySelector(arguments[1]);
    const button = root.querySelector('[data-play-track][data-track-id="' + arguments[0] + '"]');
    if (!button) throw new Error("missing Mix Track " + arguments[0]);
    const row = button.closest("li");
    Array.from(row.children).filter((child) => child.tagName === "DETAILS")
      .forEach((details) => { details.open = true; });
    root.querySelectorAll(".mix-inputs").forEach((details) => { details.open = true; });
    return true;
  `, [trackId, rootSelector]);
}

async function mixDisclosureState(trackId, rootSelector) {
  return execute(`
    const root = document.querySelector(arguments[1]);
    const button = root.querySelector('[data-play-track][data-track-id="' + arguments[0] + '"]');
    const row = button.closest("li");
    return {
      rowDetails: Array.from(row.children).filter((child) => child.tagName === "DETAILS")
        .map((details) => ({ className: details.className, open: details.open })),
      advancedOpen: Array.from(root.querySelectorAll(".mix-inputs")).every((details) => details.open)
    };
  `, [trackId, rootSelector]);
}

async function feedbackSuite(context) {
  const trackId = context.candidateIds[0];
  const candidateSelector = '#track-feedback-' + trackId;
  const candidateIdentityBefore = await execute(`return document.querySelector(arguments[0]).getAttribute("data-feedback-identity");`, [candidateSelector]);
  await markPlayer();
  await openMixDisclosures(trackId, '[data-selected-mix-kind="discovery"]');
  await click(`${candidateSelector} button[name="signal"][value="like"]`);
  await waitForScript(`
    const container = document.querySelector(arguments[0]);
    return container && container.getAttribute("data-feedback-state") === "success" &&
      document.activeElement === container.querySelector("[data-feedback-status]");
  `, "Candidate feedback fragment and focus", 10000, [candidateSelector]);
  assert.equal(await execute("return location.hash;"), "#mix-candidate-discovery");
  assert.equal(await execute(`return document.querySelector(arguments[0]).getAttribute("data-feedback-identity");`, [candidateSelector]), candidateIdentityBefore);
  const candidateFields = await execute(`
    const container = document.querySelector(arguments[0]);
    const input = (name) => container.querySelector('[name="' + name + '"]')?.value || null;
    return { returnTo: input("return_to"), context: input("context"), viewContext: input("view_context") };
  `, [candidateSelector]);
  assert.match(candidateFields.returnTo, /candidate=discovery/);
  assert.match(candidateFields.returnTo, /#mix-candidate-discovery$/);
  assert.equal(candidateFields.context, "mix-candidate:discovery");
  assert.equal(candidateFields.viewContext, "mix-candidate:discovery");
  const candidateDisclosures = await mixDisclosureState(trackId, '[data-selected-mix-kind="discovery"]');
  assert.ok(candidateDisclosures.rowDetails.every((details) => details.open), JSON.stringify(candidateDisclosures));
  assert.equal(candidateDisclosures.advancedOpen, true);
  await assertPlayerIdentity("Candidate feedback small swap");

  await navigate(`/mixes/${context.mixId}`);
  await waitForScript(`return Boolean(document.querySelector(".mix-detail [data-play-mix]"));`, "saved Mix detail");
  const savedIdentityBefore = await execute(`return document.querySelector(arguments[0]).getAttribute("data-feedback-identity");`, [candidateSelector]);
  assert.notEqual(savedIdentityBefore, candidateIdentityBefore, "same Track in Candidate/saved views needs distinct identities");
  await markPlayer();
  await openMixDisclosures(trackId, ".mix-detail");
  await click(`${candidateSelector} button[name="signal"][value="dislike"]`);
  await waitForScript(`
    const container = document.querySelector(arguments[0]);
    return container && container.getAttribute("data-feedback-state") === "success" &&
      document.activeElement === container.querySelector("[data-feedback-status]");
  `, "saved Mix feedback fragment and focus", 10000, [candidateSelector]);
  assert.equal(await execute("return location.pathname;"), `/mixes/${context.mixId}`);
  assert.equal(await execute(`return document.querySelector(".mix-detail [data-play-mix]").getAttribute("data-mix-id");`), String(context.mixId));
  assert.equal(await execute(`return document.querySelector(arguments[0]).getAttribute("data-feedback-identity");`, [candidateSelector]), savedIdentityBefore);
  const savedFields = await execute(`
    const container = document.querySelector(arguments[0]);
    const input = (name) => container.querySelector('[name="' + name + '"]')?.value || null;
    return { returnTo: input("return_to"), context: input("context"), viewContext: input("view_context") };
  `, [candidateSelector]);
  assert.equal(savedFields.returnTo, `/mixes/${context.mixId}`);
  assert.equal(savedFields.context, `saved-mix:${context.mixId}`);
  assert.equal(savedFields.viewContext, `saved-mix:${context.mixId}`);
  const savedDisclosures = await mixDisclosureState(trackId, ".mix-detail");
  assert.ok(savedDisclosures.rowDetails.every((details) => details.open), JSON.stringify(savedDisclosures));
  assert.equal(savedDisclosures.advancedOpen, true);
  await assertPlayerIdentity("saved Mix feedback small swap");

  pass("4-candidate-saved-feedback", {
    trackId,
    candidateIdentity: candidateIdentityBefore,
    savedIdentity: savedIdentityBefore,
    distinctIdentities: true,
    candidateHashPreserved: true,
    savedMixIdPreserved: context.mixId,
    openDisclosuresPreserved: true,
    exactPlayerAudioSessionQueueAcrossEachSmallSwap: true,
  });

  await artistFeedbackSuite(context);
}

async function artistFeedbackSuite(context) {
  const sourceId = albumIds[0];
  const viewedId = albumIds[1];
  assert.notEqual(sourceId, viewedId, "S and T must be distinct");
  seedTrackLike(sourceId);
  db.prepare("DELETE FROM recommendation_feedback WHERE user_id = ? AND artist_id = ?").run(hostId, artistId);
  const viewedSelector = `#track-feedback-${viewedId}`;
  await navigate(`/tracks/${viewedId}`);
  await execute(`
    const container = document.querySelector(arguments[0]);
    container.closest(".track-detail").querySelectorAll("details").forEach((details) => { details.open = true; });
    const form = Array.from(container.querySelectorAll("form")).find((candidate) =>
      candidate.querySelector('button[name="signal"][value="exclude_artist"]'));
    if (!form) throw new Error("rendered Artist exclusion form missing");
    form.setAttribute("data-repair-artist-action", "");
    form.querySelectorAll('input[name="artist_id"], input[name="source_track_id"], input[name="track_id"]').forEach((input) => input.remove());
    const track = document.createElement("input");
    track.type = "hidden"; track.name = "track_id"; track.value = String(arguments[1]);
    form.appendChild(track);
    form.querySelector('[name="anchor_track_id"]').value = String(arguments[1]);
    form.querySelector('[name="context"]').value = "action:source";
    form.querySelector('[name="view_track_id"]').value = String(arguments[2]);
    form.querySelector('[name="view_context"]').value = container.getAttribute("data-feedback-context");
    return true;
  `, [viewedSelector, sourceId, viewedId]);

  createGate("artistExclude");
  createGate("artistUndo");
  proxyInterceptor = async (record, req) => {
    if (req.method !== "POST" || requestPath(record).pathname !== "/feedback") return {};
    const form = new URLSearchParams(record.body);
    if (form.get("view_track_id") === String(viewedId) && form.get("signal") === "exclude_artist") {
      return { holdResponse: "artistExclude" };
    }
    if (form.get("view_track_id") === String(viewedId) && form.get("signal") === "retract") {
      return { holdResponse: "artistUndo" };
    }
    return {};
  };
  await click(`${viewedSelector} [data-repair-artist-action] button[value="exclude_artist"]`);
  await waitForNode(() => requests.find((record) => record.held === "artistExclude"), "Artist exclusion response held");
  const exclusionRequest = requests.find((record) => record.held === "artistExclude");
  const exclusionForm = new URLSearchParams(exclusionRequest.body);
  assert.equal(exclusionForm.get("track_id"), String(sourceId));
  assert.equal(exclusionForm.has("artist_id"), false, "action must be track_id-only");
  assert.equal(exclusionForm.has("source_track_id"), false, "action must be track_id-only");
  assert.equal(exclusionForm.get("view_track_id"), String(viewedId));
  openGate("artistExclude");
  await waitForScript(`
    const container = document.querySelector(arguments[0]);
    return container && container.getAttribute("data-feedback-state") === "success" &&
      document.activeElement === container.querySelector("[data-feedback-status]");
  `, "actual rendered Artist Undo", 10000, [viewedSelector]);

  const undo = await execute(`
    const container = document.querySelector(arguments[0]);
    const button = container.querySelector('button[aria-label="Undo feedback change"]');
    const form = button.closest("form");
    const value = (name) => form.querySelector('[name="' + name + '"]')?.value || null;
    return {
      containerId: container.id,
      sourceContainerPresent: Boolean(document.getElementById("track-feedback-" + arguments[1])),
      trackId: value("track_id"), artistId: value("artist_id"), sourceTrackId: value("source_track_id"),
      context: value("context"), viewTrackId: value("view_track_id"), viewContext: value("view_context"),
      signal: form.querySelector('button[name="signal"]').value,
      ordinaryControls: Array.from(container.querySelectorAll("form")).filter((candidate) => candidate !== form).map((candidate) => ({
        trackId: candidate.querySelector('[name="track_id"]')?.value || null,
        viewTrackId: candidate.querySelector('[name="view_track_id"]')?.value || null
      }))
    };
  `, [viewedSelector, sourceId]);
  assert.equal(undo.containerId, `track-feedback-${viewedId}`);
  assert.equal(undo.sourceContainerPresent, false);
  assert.equal(undo.trackId, null, "Artist Undo must not become Track retraction");
  assert.equal(Number(undo.artistId), artistId);
  assert.equal(Number(undo.sourceTrackId), sourceId);
  assert.equal(undo.context, "action:source");
  assert.equal(Number(undo.viewTrackId), viewedId);
  assert.equal(undo.viewContext, `track:${viewedId}`);
  assert.equal(undo.signal, "retract");
  for (const control of undo.ordinaryControls) {
    assert.equal(Number(control.viewTrackId), viewedId, "current-view control switched to S");
    if (control.trackId !== null) assert.equal(Number(control.trackId), viewedId, "ordinary action target switched to S");
  }
  assert.equal(feedbackForTrack(sourceId).signal, "like", "Artist exclusion overwrote Source Track feedback");
  assert.equal(feedbackForArtist(artistId).signal, "exclude_artist");

  await click(`${viewedSelector} button[aria-label="Undo feedback change"]`);
  await waitForNode(() => requests.find((record) => record.held === "artistUndo"), "Artist Undo response held");
  openGate("artistUndo");
  await waitForScript(`
    const container = document.querySelector(arguments[0]);
    return container && document.activeElement === container.querySelector("[data-feedback-status]");
  `, "Artist Undo result focus", 10000, [viewedSelector]);
  assert.equal(feedbackForArtist(artistId), undefined, "Artist Undo did not allow Artist");
  assert.equal(feedbackForTrack(sourceId).signal, "like", "Artist Undo cleared Source Track Like");
  assert.equal(await execute(`return Boolean(document.getElementById("track-feedback-${sourceId}"));`), false);
  const currentViewAfterUndo = await execute(`
    return Array.from(document.querySelector(arguments[0]).querySelectorAll("form")).map((form) => ({
      trackId: form.querySelector('[name="track_id"]')?.value || null,
      viewTrackId: form.querySelector('[name="view_track_id"]')?.value || null
    }));
  `, [viewedSelector]);
  for (const control of currentViewAfterUndo) {
    assert.equal(Number(control.viewTrackId), viewedId);
    if (control.trackId !== null) assert.equal(Number(control.trackId), viewedId);
  }
  proxyInterceptor = null;

  // Real out-of-order feedback across HTMX views. The old Source response is
  // committed/held, then newer View feedback is released first and old last.
  await navigate(`/tracks/${sourceId}`);
  await markPlayer();
  await execute(`
    const container = document.querySelector("#track-feedback-${sourceId}");
    container.closest(".track-detail").querySelectorAll("details").forEach((details) => { details.open = true; });
    return true;
  `);
  createGate("feedbackOld");
  createGate("feedbackNew");
  proxyInterceptor = async (record, req) => {
    if (req.method !== "POST" || requestPath(record).pathname !== "/feedback") return {};
    const form = new URLSearchParams(record.body);
    if (form.get("view_track_id") === String(sourceId) && form.get("signal") === "exclude_artist") {
      return { holdResponse: "feedbackOld" };
    }
    if (form.get("view_track_id") === String(viewedId) && form.get("signal") === "like") {
      return { holdResponse: "feedbackNew" };
    }
    return {};
  };
  await click(`#track-feedback-${sourceId} button[value="exclude_artist"]`);
  await waitForNode(() => requests.find((record) => record.held === "feedbackOld"), "old Source feedback held");
  await click(`.breadcrumbs a[href="/albums/${albumId}"]`);
  await waitForScript(`return location.pathname === "/albums/${albumId}" && Boolean(document.querySelector(".album"));`, "HTMX navigation away from pending Source feedback");
  await click(`#content a[href="/tracks/${viewedId}"]`);
  await waitForScript(`return location.pathname === "/tracks/${viewedId}" && Boolean(document.querySelector(".track-detail"));`, "HTMX newer View page");
  await assertPlayerIdentity("navigation with old feedback pending");
  await execute(`
    const container = document.querySelector("#track-feedback-${viewedId}");
    container.closest(".track-detail").querySelectorAll("details").forEach((details) => { details.open = true; });
    return true;
  `);
  await click(`#track-feedback-${viewedId} button[value="like"]`);
  await waitForNode(() => requests.find((record) => record.held === "feedbackNew"), "new View feedback held");
  openGate("feedbackNew");
  await waitForScript(`
    const container = document.querySelector("#track-feedback-${viewedId}");
    return container && container.getAttribute("data-feedback-state") === "success" &&
      document.activeElement === container.querySelector("[data-feedback-status]");
  `, "new View feedback installed and focused first");
  const newest = await execute(`
    const container = document.querySelector("#track-feedback-${viewedId}");
    return { identity: container.getAttribute("data-feedback-identity"), status: container.querySelector("[data-feedback-status]").textContent };
  `);
  openGate("feedbackOld");
  await waitForNode(() => requests.find((record) => record.held === "feedbackOld" && record.sentAt), "old Source feedback released last");
  await delay(200);
  assert.equal(await execute("return location.pathname;"), `/tracks/${viewedId}`);
  assert.equal(await execute(`return Boolean(document.getElementById("track-feedback-${sourceId}"));`), false, "stale Source fragment installed in View page");
  const afterOld = await execute(`
    const container = document.querySelector("#track-feedback-${viewedId}");
    return {
      identity: container.getAttribute("data-feedback-identity"),
      status: container.querySelector("[data-feedback-status]").textContent,
      focusPreserved: document.activeElement === container.querySelector("[data-feedback-status]")
    };
  `);
  assert.equal(afterOld.identity, newest.identity);
  assert.equal(afterOld.status, newest.status);
  assert.equal(afterOld.focusPreserved, true, "stale feedback response stole focus");
  await assertPlayerIdentity("out-of-order feedback responses");
  proxyInterceptor = null;

  pass("3-artist-feedback", {
    sourceId,
    viewedId,
    trackIdOnlyExclusion: true,
    undoTargetsArtistNotSourceTrack: true,
    sourceLikePreserved: true,
    currentViewControlsTarget: viewedId,
    outOfOrder: "new View response/focus before old Source response; old swap/focus rejected",
    exactPlayerAndAudioAcrossHtmx: true,
  });
}

async function rect(selector) {
  return execute(`
    const element = document.querySelector(arguments[0]);
    if (!element) return null;
    const rect = element.getBoundingClientRect();
    return { width: rect.width, height: rect.height, top: rect.top, bottom: rect.bottom, left: rect.left, right: rect.right };
  `, [selector]);
}

async function layoutSuite(context) {
  await driver("POST", `/session/${sessionId}/window/rect`, { width: 1280, height: 800 });
  await navigate(`/albums/${albumId}`);
  await execute(`
    const audio = document.getElementById("player-audio");
    audio.defaultPlaybackRate = 0.25;
    audio.playbackRate = 0.25;
    return true;
  `);
  await click(`.album [data-play-track][data-track-id="${albumIds[0]}"]`);
  await waitForPlaying("layout Queue playback");
  await pausePlayback();
  await markPlayer();
  await click('.sidebar-nav a[href="/recent"]');
  await waitForScript(`return location.pathname === "/recent" && Boolean(document.querySelector(".recent-track"));`, "Recent with real Full Listen");
  await assertPlayerIdentity("HTMX Recent navigation");
  await driver("POST", `/session/${sessionId}/window/rect`, { width: 360, height: 640 });
  await waitForScript(`return document.getElementById("player").getAttribute("data-expanded") === "false";`, "compact mobile player");
  await delay(100);

  const compact = await execute(`
    const player = document.getElementById("player");
    const rect = player.getBoundingClientRect();
    const content = document.getElementById("content");
    return {
      expanded: player.getAttribute("data-expanded"),
      detailsHidden: document.getElementById("player-details").hidden,
      top: rect.top, bottom: rect.bottom, height: rect.height,
      viewportWidth: innerWidth, viewportHeight: innerHeight,
      scrollWidth: document.documentElement.scrollWidth,
      contentPadding: parseFloat(getComputedStyle(content).paddingBottom),
      playerVariable: parseFloat(document.documentElement.style.getPropertyValue("--player-height"))
    };
  `);
  assert.equal(compact.expanded, "false");
  assert.equal(compact.detailsHidden, true);
  assert.ok(compact.top >= -1 && compact.bottom <= compact.viewportHeight + 1, JSON.stringify(compact));
  assert.ok(compact.scrollWidth <= compact.viewportWidth + 1, JSON.stringify(compact));
  assert.ok(compact.contentPadding + 1 >= compact.height, JSON.stringify(compact));
  assert.ok(compact.playerVariable + 1 >= compact.height, JSON.stringify(compact));

  const recentTargets = await execute(`
    return Array.from(document.querySelectorAll(".recent-view-switch a, .recent-track-title")).map((element) => {
      const rect = element.getBoundingClientRect();
      return { text: element.textContent.trim(), width: rect.width, height: rect.height };
    });
  `);
  assert.ok(recentTargets.length >= 3);
  for (const target of recentTargets) {
    assert.ok(target.width >= 44 && target.height >= 44, `Recent target below 44px: ${JSON.stringify(target)}`);
  }

  await click("#player-expand");
  await waitForScript(`return document.getElementById("player").getAttribute("data-expanded") === "true" && !document.getElementById("player-details").hidden;`, "expanded compact player");
  await click("#player-queue-toggle");
  await waitForScript(`return document.getElementById("player-queue").open && document.querySelectorAll("#player-queue-list li").length === ${albumIds.length - 1};`, "native Up Next disclosure");
  await delay(150);
  const clearance = await execute(`
    const player = document.getElementById("player");
    const playerRect = player.getBoundingClientRect();
    const content = document.getElementById("content");
    window.scrollTo({ top: document.documentElement.scrollHeight, behavior: "instant" });
    const rows = document.querySelectorAll(".recent-track");
    const lastRect = rows[rows.length - 1].getBoundingClientRect();
    const panel = document.querySelector(".player-queue-panel");
    panel.scrollTop = panel.scrollHeight;
    const items = panel.querySelectorAll("li");
    const lastItem = items[items.length - 1].getBoundingClientRect();
    const panelRect = panel.getBoundingClientRect();
    return {
      playerTop: playerRect.top, playerBottom: playerRect.bottom, playerHeight: playerRect.height,
      viewportHeight: innerHeight,
      contentPadding: parseFloat(getComputedStyle(content).paddingBottom),
      lastRowBottom: lastRect.bottom,
      queueItems: items.length,
      queueLastTop: lastItem.top, queueLastBottom: lastItem.bottom,
      queuePanelTop: panelRect.top, queuePanelBottom: panelRect.bottom,
      playerScrollWidth: player.scrollWidth, playerClientWidth: player.clientWidth
    };
  `);
  assert.ok(clearance.playerTop >= -1 && clearance.playerBottom <= clearance.viewportHeight + 1, JSON.stringify(clearance));
  assert.ok(clearance.contentPadding + 1 >= clearance.playerHeight, JSON.stringify(clearance));
  assert.ok(clearance.lastRowBottom <= clearance.playerTop + 1, `Recent row lacks player clearance: ${JSON.stringify(clearance)}`);
  assert.ok(clearance.queueLastBottom <= clearance.queuePanelBottom + 1 && clearance.queueLastTop >= clearance.queuePanelTop - 1, JSON.stringify(clearance));
  assert.ok(clearance.playerScrollWidth <= clearance.playerClientWidth + 1, JSON.stringify(clearance));

  await click("#nav-toggle");
  await waitForScript(`return document.body.classList.contains("nav-open");`, "mobile sidebar open");
  const brand = await rect(".sidebar .brand");
  assert.ok(brand.width >= 44 && brand.height >= 44, `sidebar brand below 44px: ${JSON.stringify(brand)}`);
  const sidebarClearance = await execute(`
    const sidebar = document.getElementById("sidebar");
    sidebar.scrollTop = sidebar.scrollHeight;
    const last = sidebar.querySelector(".host-tools-nav a:last-child").getBoundingClientRect();
    const player = document.getElementById("player").getBoundingClientRect();
    return { lastBottom: last.bottom, playerTop: player.top, scrollTop: sidebar.scrollTop };
  `);
  assert.ok(sidebarClearance.lastBottom <= sidebarClearance.playerTop + 1, JSON.stringify(sidebarClearance));
  await click("#nav-toggle");
  await waitForScript(`return !document.body.classList.contains("nav-open");`, "mobile sidebar close");
  await click("#player-expand");
  await waitForScript(`return document.getElementById("player").getAttribute("data-expanded") === "false";`, "collapse player before Recent view switch");
  await click('.recent-view-switch a[href="/recent?view=sessions"]');
  await waitForScript(`return new URLSearchParams(location.search).get("view") === "sessions" && Boolean(document.querySelector(".recent-list"));`, "Recent Sessions view switch");

  pass("6-compact-layout", {
    viewport: "360x640",
    compactPlayerClearance: true,
    upNextItems: albumIds.length - 1,
    upNextAndRecentClearance: true,
    targetsAtLeast44px: [...recentTargets, { text: "sidebar brand", width: brand.width, height: brand.height }],
    recentSessionsSwitch: true,
    savedMixId: context.mixId,
  });
}

const PURGE_TABLES = [
  "musicbrainz_raw_responses",
  "musicbrainz_album_raw_responses",
  "musicbrainz_album_verifications",
  "musicbrainz_track_verifications",
  "musicbrainz_release_candidates",
];

function purgeCounts() {
  return Object.fromEntries(PURGE_TABLES.map((table) => [table, tableCount(table)]));
}

function assertPurgeCounts(expected) {
  assert.deepEqual(purgeCounts(), expected);
}

function seedPurgeRows() {
  const mbid = "11111111-1111-4111-8111-111111111111";
  const source = "https://musicbrainz.invalid/ws/2/release/" + mbid;
  const fetched = "2026-12-31T00:00:00Z";
  db.prepare(`
    INSERT INTO musicbrainz_raw_responses
      (provider, entity_type, mbid, request_variant, version, response_kind, http_status,
       raw_body, source_url, final_url, fetched_at, license_class, license_url, redirected, modification, provenance_json)
    VALUES ('musicbrainz', 'release', ?, 'release-core-v2', 1, 'success', 200,
       ?, ?, ?, ?, 'CC0 1.0', 'https://creativecommons.org/publicdomain/zero/1.0/', 0, 'none', '{}')
  `).run(mbid, Buffer.from("{}"), source, source, fetched);
  db.prepare(`
    INSERT INTO musicbrainz_album_raw_responses
      (album_id, provider, entity_type, mbid, request_variant, version)
    VALUES (?, 'musicbrainz', 'release', ?, 'release-core-v2', 1)
  `).run(albumId, mbid);
  db.prepare(`
    INSERT INTO musicbrainz_album_verifications
      (album_id, user_id, release_mbid, state, evidence_json, source_url, fetched_at,
       license_class, license_url, modification, redirected)
    VALUES (?, ?, ?, 'confirmed', '[]', ?, ?, 'CC0 1.0',
       'https://creativecommons.org/publicdomain/zero/1.0/', 'none', 0)
  `).run(albumId, hostId, mbid, source, fetched);
  db.prepare(`
    INSERT INTO musicbrainz_track_verifications
      (album_id, track_id, release_track_mbid, recording_mbid, state, evidence_json)
    VALUES (?, ?, ?, ?, 'confirmed', '[]')
  `).run(albumId, albumIds[0], "22222222-2222-4222-8222-222222222222", "33333333-3333-4333-8333-333333333333");
  db.prepare(`
    INSERT INTO musicbrainz_release_candidates
      (album_id, release_mbid, position, state, title, artist_names, evidence_json, source_url, fetched_at)
    VALUES (?, ?, 1, 'confirmed', 'Repair Album', 'Repair Artist', '[]', ?, ?)
  `).run(albumId, mbid, source, fetched);
  const counts = purgeCounts();
  for (const table of PURGE_TABLES) assert.equal(counts[table], 1, `purge fixture ${table}`);
  return counts;
}

async function purgeHttp(pathname, body, contentType, options = {}) {
  const crossSite = Boolean(options.crossSite);
  const target = new URL(pathname, appUrl);
  const headers = {
    Host: target.host,
    Origin: crossSite ? "https://attacker.example" : appUrl,
    "Sec-Fetch-Site": crossSite ? "cross-site" : "same-origin",
    "Content-Type": contentType,
    "Content-Length": String(Buffer.byteLength(body)),
    Connection: "close",
  };
  if (options.htmx) headers["HX-Request"] = "true";
  // Raw loopback HTTP keeps forbidden-in-browser Fetch headers and malformed
  // urlencoding byte-exact, and does not follow the confirmed 303 redirect.
  return new Promise((resolve, reject) => {
    const request = http.request({
      host: "127.0.0.1",
      port: Number(target.port),
      path: target.pathname + target.search,
      method: "POST",
      headers,
    }, (response) => {
      const chunks = [];
      response.on("data", (chunk) => chunks.push(chunk));
      response.on("end", () => resolve({
        status: response.statusCode,
        headers: response.headers,
        body: Buffer.concat(chunks).toString(),
      }));
    });
    request.setTimeout(Math.max(250, Math.min(15000, remainingMs())), () => {
      request.destroy(new Error("disposable purge HTTP timeout"));
    });
    request.on("error", reject);
    request.end(body);
  });
}

async function purgeSuite() {
  const before = seedPurgeRows();
  const preservedBefore = {
    tracks: tableCount("tracks"),
    mediaFiles: tableCount("media_files"),
    sessions: tableCount("playback_sessions"),
    fullListens: tableCount("track_full_listens"),
    observations: tableCount("media_file_identifier_observations"),
  };
  const purgePath = `/albums/${albumId}/musicbrainz/purge`;
  const statuses = {};

  // Authority precedes both malformed urlencoding and unsupported encoding.
  statuses.crossSiteMalformed = (await purgeHttp(purgePath, "confirmation=%ZZ", "application/x-www-form-urlencoded", { crossSite: true })).status;
  statuses.crossSiteUnsupported = (await purgeHttp(purgePath, "confirmation=purge", "text/plain", { crossSite: true })).status;
  assert.equal(statuses.crossSiteMalformed, 403);
  assert.equal(statuses.crossSiteUnsupported, 403);
  assertPurgeCounts(before);

  statuses.sameOriginMalformed = (await purgeHttp(purgePath, "confirmation=%ZZ", "application/x-www-form-urlencoded")).status;
  assert.equal(statuses.sameOriginMalformed, 400);
  statuses.sameOriginUnsupported = (await purgeHttp(purgePath, "confirmation=purge", "text/plain")).status;
  assert.equal(statuses.sameOriginUnsupported, 415);
  statuses.unconfirmed = (await purgeHttp(purgePath, "", "application/x-www-form-urlencoded")).status;
  assert.equal(statuses.unconfirmed, 400);
  statuses.unconfirmedHtmx = (await purgeHttp(purgePath, "", "application/x-www-form-urlencoded", { htmx: true })).status;
  assert.equal(statuses.unconfirmedHtmx, 400);
  statuses.incorrectHtmx = (await purgeHttp(purgePath, "confirmation=nope", "application/x-www-form-urlencoded", { htmx: true })).status;
  assert.equal(statuses.incorrectHtmx, 400);
  assertPurgeCounts(before);

  const confirmed = await purgeHttp(purgePath, "confirmation=purge", "application/x-www-form-urlencoded");
  statuses.confirmedNonHtmx = confirmed.status;
  assert.equal(confirmed.status, 303, confirmed.body);
  assert.equal(confirmed.headers.location, `/albums/${albumId}/musicbrainz`);
  const afterNonHtmx = purgeCounts();
  for (const table of PURGE_TABLES) assert.equal(afterNonHtmx[table], 0, `confirmed non-HTMX purge left ${table}`);
  assert.deepEqual({
    tracks: tableCount("tracks"),
    mediaFiles: tableCount("media_files"),
    sessions: tableCount("playback_sessions"),
    fullListens: tableCount("track_full_listens"),
    observations: tableCount("media_file_identifier_observations"),
  }, preservedBefore, "purge deleted local/product evidence");

  // Reseed only the disposable rows for the real native-checkbox/HTMX path.
  const beforeBrowser = seedPurgeRows();
  await driver("POST", `/session/${sessionId}/window/rect`, { width: 1280, height: 800 });
  await navigate(`/albums/${albumId}/musicbrainz`);
  await waitForScript(`return Boolean(document.querySelector(".musicbrainz-pilot")) && Boolean(document.querySelector("#cache-actions form"));`, "MusicBrainz Purge page");
  await markPlayer();
  await click("#cache-actions > summary");
  const native = await execute(`
    const form = document.querySelector("#cache-actions form");
    const checkbox = form.querySelector('input[name="confirmation"][value="purge"]');
    return {
      required: checkbox.required,
      checked: checkbox.checked,
      valueMissing: checkbox.validity.valueMissing,
      formValid: form.checkValidity(),
      validationMessage: checkbox.validationMessage,
      hxPost: form.getAttribute("hx-post"),
      hxTarget: form.getAttribute("hx-target")
    };
  `);
  assert.equal(native.required, true);
  assert.equal(native.checked, false);
  assert.equal(native.valueMissing, true);
  assert.equal(native.formValid, false);
  assert.ok(native.validationMessage.length > 0);
  assert.equal(native.hxPost, purgePath);
  assert.equal(native.hxTarget, "#content");
  const requestsBeforeInvalid = purgeRequests().length;
  await click('#cache-actions form button[type="submit"]');
  await delay(250);
  assert.equal(purgeRequests().length, requestsBeforeInvalid, "native required checkbox allowed an unchecked submit");
  assertPurgeCounts(beforeBrowser);

  await click('#cache-actions form input[name="confirmation"][value="purge"]');
  assert.equal(await execute(`return document.querySelector('#cache-actions form input[name="confirmation"]').checked;`), true);
  await click('#cache-actions form button[type="submit"]');
  await waitForScript(`
    return document.querySelector("#content .notice")?.textContent.includes("cached responses and verification were purged") &&
      Boolean(document.querySelector(".musicbrainz-pilot"));
  `, "confirmed HTMX Purge fragment", 15000);
  await waitForNode(() => PURGE_TABLES.every((table) => tableCount(table) === 0), "confirmed HTMX DB deletion");
  await assertPlayerIdentity("confirmed HTMX Purge");
  const browserPurge = purgeRequests().at(-1);
  assert.ok(browserPurge, "confirmed browser Purge request not observed");
  assert.equal(new URLSearchParams(browserPurge.body).get("confirmation"), "purge");
  assert.equal(browserPurge.headers["hx-request"], "true");
  assert.equal(browserPurge.upstreamOrigin, appUrl);
  assert.equal(browserPurge.upstreamStatus, 200);
  assert.equal(browserPurge.clientStatus, 200);
  assert.match(browserPurge.responseBody, /<main id="content" hx-history-elt>/);
  assert.match(browserPurge.responseBody, /cached responses and verification were purged/);
  assert.doesNotMatch(browserPurge.responseBody, /<!doctype html>/i);
  assert.doesNotMatch(browserPurge.responseBody, /id="player"/);
  assert.doesNotMatch(browserPurge.responseBody, /id="sidebar"/);
  assert.deepEqual({
    tracks: tableCount("tracks"),
    mediaFiles: tableCount("media_files"),
    sessions: tableCount("playback_sessions"),
    fullListens: tableCount("track_full_listens"),
    observations: tableCount("media_file_identifier_observations"),
  }, preservedBefore, "HTMX purge deleted local/product evidence");

  pass("7-disposable-purge", {
    statuses,
    nativeRequiredCheckboxBlockedUncheckedSubmit: true,
    unconfirmedRowsUnchanged: before,
    confirmedNonHtmx: { status: 303, location: confirmed.headers.location, rows: afterNonHtmx },
    confirmedHtmx: { status: 200, contentFragment: true, playerPreserved: true, rows: purgeCounts() },
    localRowsPreserved: preservedBefore,
  });
}

try {
  assert.ok(Number.isInteger(TOTAL_TIMEOUT_MS) && TOTAL_TIMEOUT_MS > 0 && TOTAL_TIMEOUT_MS <= 600000, "TOTAL_TIMEOUT_MS must be an integer in (0, 600000]");
  assert.notEqual(path.resolve(TEMP_BASE), path.parse(path.resolve(TEMP_BASE)).root, "unsafe TEMP_BASE");
  await Promise.all([access(BIN), access(FIXTURE)]);
  await mkdir(TEMP_BASE, { recursive: true });
  tempDir = await mkdtemp(path.join(TEMP_BASE, "repair-ui-browser-"));
  const musicDir = path.join(tempDir, "music");
  const dataDir = path.join(tempDir, "data");
  const childTmp = path.join(tempDir, "tmp");
  await mkdir(musicDir);
  await mkdir(dataDir);
  await mkdir(childTmp);
  databasePath = path.join(dataDir, "app.db");
  assert.ok(databasePath.startsWith(tempDir + path.sep));
  const titles = ["Repair Source", "Repair View", "Repair Third", "Repair Fourth"];
  for (let index = 0; index < titles.length; index += 1) {
    await makeTrack(path.join(musicDir, `repair-${index + 1}.ogg`), titles[index], index + 1);
  }

  const appPort = await freePort();
  assert.notEqual(appPort, 8888);
  appUrl = `http://127.0.0.1:${appPort}`;
  appProcess = launch(BIN, [], {
    DATA_DIR: dataDir,
    MUSIC_DIR: musicDir,
    PORT: String(appPort),
    EXPECTED_AUTHORITIES: `127.0.0.1:${appPort}`,
    SCAN_EVENT_DEBOUNCE_MS: "3600000",
    SCAN_RECONCILE_INTERVAL_SECS: "3600",
    RUST_LOG: "error",
    TMPDIR: childTmp,
  });
  appProcess.stderr.on("data", (chunk) => { appLog += chunk; });
  await waitForHttp(`${appUrl}/healthz`, (response) => response.status === 200, "disposable app readiness", 20000, appProcess);
  // This wait is exclusively for the four-file temporary Music directory. No
  // live Instance is accepted and no prepared Up Next scan/status is awaited.
  await waitForHttp(
    `${appUrl}/library/fragment`,
    (response, body) => response.status === 200 && body.includes('data-scan-state="completed"'),
    "disposable four-file initial scan",
    20000,
    appProcess,
  );
  openDatabase();
  albumId = Number(db.prepare("SELECT id FROM albums WHERE title = 'Repair Album'").get().id);
  artistId = Number(db.prepare("SELECT id FROM artists WHERE name = 'Repair Artist'").get().id);
  albumIds = db.prepare("SELECT id FROM tracks WHERE album_id = ? ORDER BY track_number, id").all(albumId).map((row) => Number(row.id));
  assert.equal(albumIds.length, 4);
  await seedSearchFixtures(musicDir);

  proxyServer = await startProxy(appPort);
  const proxyPort = proxyServer.address().port;
  assert.notEqual(proxyPort, 8888);
  browserUrl = `http://127.0.0.1:${proxyPort}`;
  driverPort = await freePort();
  assert.notEqual(driverPort, 8888);
  driverProcess = launch(GECKODRIVER, ["--host", "127.0.0.1", "--port", String(driverPort)], { TMPDIR: childTmp });
  driverProcess.stderr.on("data", (chunk) => { driverLog += chunk; });
  await waitForHttp(
    `http://127.0.0.1:${driverPort}/status`,
    (response) => response.status === 200,
    "geckodriver readiness",
    20000,
    driverProcess,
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
            "browser.safebrowsing.enabled": false,
            "browser.safebrowsing.malware.enabled": false,
            "browser.safebrowsing.phishing.enabled": false,
            "datareporting.healthreport.uploadEnabled": false,
            "datareporting.policy.dataSubmissionEnabled": false,
            "toolkit.telemetry.enabled": false,
            "network.trr.mode": 5,
          },
        },
      },
    },
  });
  sessionId = session.sessionId;
  await driver("POST", `/session/${sessionId}/timeouts`, { pageLoad: 20000, script: 10000, implicit: 0 });
  await driver("POST", `/session/${sessionId}/window/rect`, { width: 1280, height: 800 });

  // Required priority coverage runs first. Optional layout/purge sections are
  // explicitly reported as skipped rather than crowding out priorities 1-5.
  await historySuite();
  await searchSuite();
  const context = await candidateSuite();
  await feedbackSuite(context);
  if (remainingMs() > 150000) await layoutSuite(context);
  else skipOptional("6-compact-layout", "fewer than 150 seconds remain after priority coverage");
  if (remainingMs() > 120000) await purgeSuite();
  else skipOptional("7-disposable-purge", "fewer than 120 seconds remain after higher-priority coverage");

  const fullListens = await appJson("/api/full-listens?limit=100");
  assert.ok(Array.isArray(fullListens.full_listens));
  console.log(JSON.stringify({
    status: "PASS",
    elapsedMs: Date.now() - STARTED_AT,
    realBinary: BIN,
    firefoxHeadless: true,
    geckodriver: true,
    disposableData: true,
    liveInstanceUsed: false,
    deploymentOrPersistenceUsed: false,
    evidence,
    skipped,
    notClaimed: [
      "Concurrent same-container feedback responses (hx-sync queue last serializes them); real cross-view out-of-order responses are covered.",
      "Artwork behavior (artwork requests are deliberately isolated with local 404 responses).",
      "Any optional section listed in skipped.",
    ],
  }, null, 2));
} catch (error) {
  console.error(error.stack || error);
  console.error(`Failure snapshot: ${JSON.stringify(await snapshot(), null, 2)}`);
  if (appLog) console.error(`App output:\n${appLog.slice(-12000)}`);
  if (driverLog) console.error(`Geckodriver output:\n${driverLog.slice(-12000)}`);
  process.exitCode = 1;
} finally {
  proxyInterceptor = null;
  openAllGates();
  if (sessionId && driverPort) {
    try { await driver("DELETE", `/session/${sessionId}`); } catch { /* Best-effort cleanup. */ }
  }
  await stop(driverProcess);
  await closeProxy();
  await stop(appProcess);
  if (db) {
    try { db.close(); } catch { /* Best-effort cleanup. */ }
  }
  if (tempDir) await rm(tempDir, { recursive: true, force: true });
}
