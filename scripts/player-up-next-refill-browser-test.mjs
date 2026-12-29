#!/usr/bin/env node
// Issue #22 player acceptance coverage using Firefox, the real binary, real
// prepared reads, and a local observing refill proxy. The default mode injects
// refill responses; UP_NEXT_REFILL_REAL_ROUTE=1 forwards them to the real route.
// The public Rust service and handler are also tested in tests/up_next_refill.rs.
// No npm packages, external resources, live databases, containers, or provider
// calls are used.

import assert from "node:assert/strict";
import { execFile, spawn } from "node:child_process";
import { once } from "node:events";
import { access, mkdir, mkdtemp, readFile, readdir, rm, stat } from "node:fs/promises";
import http from "node:http";
import net from "node:net";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

const execFileAsync = promisify(execFile);
const ROOT = fileURLToPath(new URL("../", import.meta.url));
const BIN = process.env.BIN || path.join(ROOT, "target/debug/my-buddy-matt");
const FIREFOX = process.env.FIREFOX;
const GECKODRIVER = process.env.GECKODRIVER || "geckodriver";
const FFMPEG = process.env.FFMPEG || "ffmpeg";
const REAL_REFILL_ROUTE = process.env.UP_NEXT_REFILL_REAL_ROUTE === "1";
const FIXTURE = path.join(ROOT, "tests/fixtures/track.ogg");
const ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf";
const REFILL_PATH = /^\/api\/playback-sessions\/([^/]+)\/up-next\/refill$/;

let tempDir;
let databasePath;
let appProcess;
let driverProcess;
let proxyServer;
let driverPort;
let sessionId;
let appLog = "";
let driverLog = "";
let appUrl;
let browserUrl;
let refillMode = "success";
let candidateTemplate;
const heldRefills = [];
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

async function navigate(pathname) {
  await driver("POST", `/session/${sessionId}/url`, { url: `${browserUrl}${pathname}` });
  await waitForScript(
    `return document.readyState === "complete" && Boolean(document.getElementById("player"));`,
    `page ${pathname}`,
  );
}

async function playerState() {
  return execute(`
    const player = document.getElementById("player");
    const audio = document.getElementById("player-audio");
    if (!player || !audio) return null;
    return {
      state: player.getAttribute("data-playback-state"),
      status: document.getElementById("player-status").textContent,
      error: document.getElementById("player-error").textContent,
      errorHidden: document.getElementById("player-error").hidden,
      title: document.getElementById("player-track").textContent,
      sessionId: player.getAttribute("data-session-id"),
      playbackId: player.getAttribute("data-track-playback-id"),
      queueState: player.getAttribute("data-queue-state"),
      upNextState: player.getAttribute("data-up-next-state"),
      refillState: player.getAttribute("data-up-next-refill-state"),
      refillRunId: player.getAttribute("data-up-next-refill-run-id"),
      queueIds: player.getAttribute("data-queue-track-ids")
        .split(",").filter(Boolean).map(Number),
      queueIndex: Number(player.getAttribute("data-queue-index")),
      queueExhausted: player.getAttribute("data-queue-exhausted") === "true",
      currentTime: audio.currentTime,
      paused: audio.paused,
      ended: audio.ended,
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
  await execute(`document.getElementById("player-audio").playbackRate = 0.25; return true;`);
  return playerState();
}

async function pausePlayback() {
  const state = await playerState();
  if (!state.paused) await click("#player-toggle");
  await waitForScript(`return document.getElementById("player-audio").paused;`, "paused playback");
  return playerState();
}

async function waitForPreparedQueue(description) {
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-up-next-state") === "ready" &&
      document.getElementById("player").getAttribute("data-queue-state") === "ready";`,
    description,
  );
  const state = await playerState();
  assert.ok(state.queueIds.length >= 1, JSON.stringify(state));
  assert.equal(new Set(state.queueIds).size, state.queueIds.length, JSON.stringify(state));
  return state;
}

async function skipToFinal() {
  let state = await playerState();
  while (state.queueIndex < state.queueIds.length - 1) {
    if (!state.paused) await pausePlayback();
    const previousIndex = state.queueIndex;
    await click("#player-skip");
    await waitForScript(`
      return document.getElementById("player").getAttribute("data-queue-index") !== ${JSON.stringify(String(previousIndex))};
    `, "skip within prepared Queue");
    await waitForPlaying("Track after explicit skip");
    await pausePlayback();
    state = await playerState();
  }
  return state;
}

function refillRequests() {
  return requests.filter((request) => request.method === "POST" && REFILL_PATH.test(request.path));
}

async function api(pathname, expectedStatus = 200) {
  const response = await fetch(`${appUrl}${pathname}`);
  const body = await response.text();
  assert.equal(response.status, expectedStatus, `${pathname}: ${body}`);
  return body ? JSON.parse(body) : null;
}

async function queryDatabase(sql, params = []) {
  const program = `
import json, sqlite3, sys
connection = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
rows = connection.execute(sys.argv[2], json.loads(sys.argv[3])).fetchall()
print(json.dumps(rows))
`;
  const { stdout } = await execFileAsync("python3", [
    "-c", program, databasePath, sql, JSON.stringify(params),
  ]);
  return JSON.parse(stdout);
}

async function candidateCount() {
  const rows = await queryDatabase("SELECT COUNT(*) FROM up_next_candidates");
  return Number(rows[0][0]);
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

function sendLocal(res, record, status, body, contentType = "application/json") {
  const payload = Buffer.isBuffer(body) ? body : Buffer.from(body);
  record.clientStatus = status;
  record.responseBody = payload.toString();
  res.writeHead(status, {
    "Content-Type": contentType,
    "Content-Length": String(payload.length),
    Connection: "close",
  });
  res.end(payload);
}

async function makeRefillResponse(record) {
  if (REAL_REFILL_ROUTE) {
    const upstream = await fetch(`${appUrl}${record.path}`, {
      method: record.method,
      headers: { "Accept": "application/json", "Content-Type": "application/json" },
      body: record.body,
    });
    const responseBody = await upstream.text();
    record.upstreamStatus = upstream.status;
    if (!upstream.ok) {
      throw new Error(`Real refill route returned ${upstream.status}: ${responseBody}`);
    }
    return JSON.parse(responseBody);
  }

  const match = record.path.match(REFILL_PATH);
  assert.ok(match, record.path);
  const request = JSON.parse(record.body);
  // v3 contract: after_position indexes the anchor's prepared-list total
  // order, and next_position is a list position too. Every fixture Track
  // shares one genre, so that total order is the global base order minus the
  // anchor; genuine matches and backfill therefore coincide with it here.
  const rows = await queryDatabase(`
    SELECT o.position, o.track_id, o.base_score, t.title, t.duration_ms, a.title
    FROM up_next_base_order o
    JOIN tracks t ON t.id = o.track_id
    JOIN albums a ON a.id = t.album_id
    WHERE o.run_id = ? AND o.track_id <> ?
    ORDER BY o.position
  `, [request.run_id, request.anchor_track_id]);
  const start = Number(request.after_position) + 1;
  const batch = rows.slice(start, start + 3);
  const delivered = batch.slice(0, 2);
  const excluded = new Set(request.exclude_track_ids.map(Number));
  const candidates = delivered
    .filter((row) => !excluded.has(Number(row[1])))
    .map((row) => ({
      id: Number(row[1]),
      title: row[3],
      artist_names: "Browser Artist",
      album_id: 0,
      album_title: row[5],
      duration_ms: Number(row[4]),
      url: `/tracks/${Number(row[1])}`,
      audio_url: `/tracks/${Number(row[1])}/audio`,
      album_placeholder_svg: candidateTemplate.album_placeholder_svg,
      score: Number(row[2]),
      score_display: Number(row[2]).toFixed(3),
    }));
  const provenanceRows = await queryDatabase(`
    SELECT r.scanner_generation, r.ranker_version, r.ranking_date,
           r.input_fingerprint, r.input_revision, l.prepared_at, s.input_revision
    FROM up_next_runs r
    JOIN up_next_lists l ON l.run_id = r.id AND l.track_id = ?
    CROSS JOIN up_next_state s
    WHERE r.id = ?
  `, [request.anchor_track_id, request.run_id]);
  assert.equal(provenanceRows.length, 1);
  const row = provenanceRows[0];
  const provenance = {
    scanner_generation: row[0],
    ranker_version: row[1],
    ranking_date: row[2],
    input_fingerprint: row[3],
    input_revision: Number(row[4]),
    prepared_at: row[5],
  };
  return {
    status: "ready",
    session_id: decodeURIComponent(match[1]),
    anchor_track_id: Number(request.anchor_track_id),
    run_id: Number(request.run_id),
    candidates,
    provenance,
    current_provenance: { ...provenance, input_revision: Number(row[6]), prepared_at: null },
    after_position: Number(request.after_position),
    next_position: Number(request.after_position) + delivered.length,
    prepared_count: delivered.length,
    reused_count: 0,
    exhausted: batch.length <= 2,
  };
}

async function startProxy(appPort) {
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on("data", (chunk) => chunks.push(chunk));
    req.on("end", async () => {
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
      try {
        const genreMatch = req.url.match(/^\/api\/tracks\/(\d+)\/genre-continuation$/);
        if (req.method === "POST" && genreMatch) {
          // Isolate refill behavior from the separately tested genre phase.
          const request = JSON.parse(body.toString());
          sendLocal(res, record, 200, JSON.stringify({
            track: null,
            anchor_track_id: Number(genreMatch[1]),
            matched_genres: [],
            after_track_id: request.after_track_id,
            wrapped: false,
            exhausted: true,
          }));
          return;
        }
        if (req.method === "POST" && REFILL_PATH.test(req.url)) {
          if (refillMode === "hold") {
            heldRefills.push({
              record,
              release: async (transform) => {
                const payload = await makeRefillResponse(record);
                const transformed = transform ? transform(payload) : payload;
                sendLocal(res, record, 200, JSON.stringify(transformed));
                return payload;
              },
            });
            return;
          }
          if (refillMode === "failure") {
            sendLocal(res, record, 500, JSON.stringify({ error: { code: "injected" } }));
            return;
          }
          const payload = await makeRefillResponse(record);
          sendLocal(res, record, 200, JSON.stringify(payload));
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
            const responseHeaders = { ...response.headers, connection: "close" };
            delete responseHeaders["transfer-encoding"];
            delete responseHeaders["keep-alive"];
            responseHeaders["content-length"] = String(responseBody.length);
            record.clientStatus = response.statusCode;
            record.responseBody = responseBody.toString();
            res.writeHead(response.statusCode, responseHeaders);
            res.end(responseBody);
          });
        });
        upstream.on("error", (error) => {
          sendLocal(res, record, 502, String(error), "text/plain");
        });
        upstream.end(body);
      } catch (error) {
        sendLocal(res, record, 500, String(error.stack || error), "text/plain");
      }
    });
  });
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  return server;
}

try {
  await Promise.all([access(BIN), access(FIXTURE)]);
  await mkdir("/tmp/opencode", { recursive: true });
  tempDir = await mkdtemp(path.join("/tmp/opencode", "player-up-next-refill-"));
  const musicDir = path.join(tempDir, "music");
  const dataDir = path.join(tempDir, "data");
  await mkdir(musicDir);
  await mkdir(dataDir);
  databasePath = path.join(dataDir, "app.db");
  for (const [filename, title, album, number] of [
    ["a1.ogg", "Album A One", "Album A", 1],
    ["a2.ogg", "Album A Two", "Album A", 2],
    ["b1.ogg", "Album B One", "Album B", 1],
    ["b2.ogg", "Album B Two", "Album B", 2],
    ["c1.ogg", "Album C One", "Album C", 1],
    ["c2.ogg", "Album C Two", "Album C", 2],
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
    MY_BUDDY_MATT_TEST_UP_NEXT_CANDIDATE_LIMIT: "2",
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

  const library = await (await fetch(`${appUrl}/library`)).text();
  const artistPath = linkHref(library, "Browser Artist");
  const artistPage = await (await fetch(`${appUrl}${artistPath}`)).text();
  const albumPath = linkHref(artistPage, "Album A");
  const albumPage = await (await fetch(`${appUrl}${albumPath}`)).text();
  const albumTrackIds = Array.from(albumPage.matchAll(/data-play-track data-track-id="(\d+)"/g))
    .map((match) => Number(match[1]));
  assert.equal(albumTrackIds.length, 2);
  const [a1, a2] = albumTrackIds;
  const initial = await api(`/api/tracks/${a1}/up-next`);
  assert.equal(initial.status, "ready");
  assert.equal(initial.candidates.length, 2);
  candidateTemplate = initial.candidates[0];

  proxyServer = await startProxy(appPort);
  browserUrl = `http://127.0.0.1:${proxyServer.address().port}`;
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

  // No refill work occurs before exhaustion. Repeated natural-end events share
  // one pending request, and the current Track/Queue remain fixed until release.
  await navigate(`/tracks/${a1}`);
  const countBeforePlayback = await candidateCount();
  await click(`.track-detail [data-play-track]`);
  await waitForPlaying("initial prepared Track");
  let state = await waitForPreparedQueue("initial prepared Queue");
  const initialQueue = state.queueIds;
  const initialSession = state.sessionId;
  assert.equal(initialQueue.length, 3);
  await pausePlayback();
  assert.equal(refillRequests().length, 0);
  assert.equal(await candidateCount(), countBeforePlayback);
  state = await skipToFinal();
  assert.deepEqual(state.queueIds, initialQueue);
  assert.equal(refillRequests().length, 0, "skips before exhaustion must not refill");
  assert.equal(await candidateCount(), countBeforePlayback);

  refillMode = "hold";
  await execute(`
    const audio = document.getElementById("player-audio");
    audio.playbackRate = 8;
    audio.currentTime = Math.max(0, audio.duration - 0.15);
    return true;
  `);
  await click("#player-toggle");
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-up-next-refill-state") === "pending";`,
    "pending exhaustion refill",
  );
  const pending = await playerState();
  assert.equal(pending.sessionId, initialSession);
  assert.equal(pending.queueState, "refilling");
  assert.deepEqual(pending.queueIds, initialQueue);
  assert.equal(pending.queueIndex, initialQueue.length - 1);
  assert.match(pending.status, /Preparing more Up Next/);
  await execute(`
    const audio = document.getElementById("player-audio");
    for (let index = 0; index < 4; index += 1) audio.dispatchEvent(new Event("ended"));
    return true;
  `);
  await delay(150);
  assert.equal(refillRequests().length, 1, "repeated ended events shared one refill");
  assert.deepEqual((await playerState()).queueIds, initialQueue);
  assert.equal((await playerState()).src, pending.src);
  const pendingRequest = JSON.parse(refillRequests()[0].body);
  assert.deepEqual(new Set(pendingRequest.exclude_track_ids), new Set(initialQueue));
  assert.equal(pendingRequest.run_id, Number(pending.refillRunId));
  assert.equal(pendingRequest.queue_index, initialQueue.length - 1);
  assert.equal(pendingRequest.final_track_playback_id, pending.playbackId);

  const normalRefill = await heldRefills.shift().release((payload) => {
    const first = payload.candidates[0];
    const second = payload.candidates[1];
    assert.ok(first && second, "the scenario needs two refill candidates");
    return {
      ...payload,
      candidates: [
        { ...first, id: a1, audio_url: `/tracks/${a1}/audio` },
        first,
        { ...first },
        second,
        { ...second },
        { ...first, id: initialQueue[1], audio_url: `/tracks/${initialQueue[1]}/audio` },
      ],
    };
  });
  if (REAL_REFILL_ROUTE) {
    assert.equal(refillRequests()[0].upstreamStatus, 200, "the real refill route must be used");
    assert.equal(normalRefill.prepared_count, 2, "the real route must prepare the next batch");
    assert.equal(
      await candidateCount(),
      countBeforePlayback + normalRefill.prepared_count,
      "the real route must persist exactly the prepared batch",
    );
  }
  refillMode = "success";
  const refillIds = normalRefill.candidates.map((candidate) => Number(candidate.id));
  await waitForScript(`
    const player = document.getElementById("player");
    return player.getAttribute("data-up-next-refill-state") === "ready" &&
      player.getAttribute("data-queue-index") === "3";
  `, "append-only refill completion");
  state = await playerState();
  assert.deepEqual(state.queueIds, [...initialQueue, ...refillIds]);
  assert.deepEqual(state.queueIds.slice(0, initialQueue.length), initialQueue);
  assert.equal(new Set(state.queueIds).size, state.queueIds.length);
  assert.equal(state.sessionId, initialSession);
  assert.equal(state.queueIndex, 3);
  assert.match(state.src, new RegExp(`/tracks/${refillIds[0]}/audio`));
  assert.equal(refillRequests().length, 1);

  // A Session gets one refill total, not an endless sequence of new batches.
  await pausePlayback();
  await skipToFinal();
  await click("#player-skip");
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-queue-exhausted") === "true";`,
    "exhaustion after the Session's single refill",
  );
  assert.equal(refillRequests().length, 1);

  // A new manual selection aborts and invalidates the old pending result.
  await navigate(`/tracks/${a1}`);
  await click(`.track-detail [data-play-track]`);
  await waitForPlaying("Session before manual-selection cancellation");
  await waitForPreparedQueue("Queue before manual-selection cancellation");
  await pausePlayback();
  await skipToFinal();
  refillMode = "hold";
  await click("#player-skip");
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-up-next-refill-state") === "pending";`,
    "refill pending before new manual selection",
  );
  const cancelledSession = (await playerState()).sessionId;
  const requestsBeforeCancellation = refillRequests().length;
  await click(`.track-detail [data-play-track]`);
  await waitForPlaying("new manual Session");
  state = await waitForPreparedQueue("new manual prepared Queue");
  await pausePlayback();
  const newSession = state.sessionId;
  const newQueue = state.queueIds;
  assert.notEqual(newSession, cancelledSession);
  await heldRefills.shift().release();
  await delay(200);
  state = await playerState();
  assert.equal(state.sessionId, newSession);
  assert.deepEqual(state.queueIds, newQueue);
  assert.equal(state.refillState, "idle");
  assert.equal(refillRequests().length, requestsBeforeCancellation);

  // A full reload likewise destroys the old Session and ignores its late result.
  await navigate(`/tracks/${a1}`);
  await click(`.track-detail [data-play-track]`);
  await waitForPlaying("Session before reload cancellation");
  await waitForPreparedQueue("Queue before reload cancellation");
  await pausePlayback();
  await skipToFinal();
  refillMode = "hold";
  await click("#player-skip");
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-up-next-refill-state") === "pending";`,
    "refill pending before full reload",
  );
  const requestsBeforeReload = refillRequests().length;
  await navigate(`/tracks/${a1}`);
  assert.equal((await playerState()).sessionId, "");
  await heldRefills.shift().release();
  await delay(200);
  state = await playerState();
  assert.equal(state.sessionId, "");
  assert.equal(state.queueState, "idle");
  assert.deepEqual(state.queueIds, []);
  assert.equal(refillRequests().length, requestsBeforeReload);

  // Failure is visible, preserves a real Full Listen, and never retries itself.
  refillMode = "success";
  await click(`.track-detail [data-play-track]`);
  await waitForPlaying("Full Listen before refill failure");
  state = await waitForPreparedQueue("Full Listen prepared Queue");
  const historySession = state.sessionId;
  await execute(`
    window.__refillFullListens = [];
    document.getElementById("player").addEventListener("player:fulllisten", function (event) {
      window.__refillFullListens.push(event.detail);
    });
    const audio = document.getElementById("player-audio");
    audio.playbackRate = 8;
    audio.currentTime = Math.max(0, audio.duration - 0.15);
    return true;
  `);
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-queue-index") === "1" &&
      window.__refillFullListens.length === 1;`,
    "real Full Listen before refill failure",
    20000,
  );
  const storedHistory = await api(`/api/playback-sessions/${historySession}`);
  assert.equal(storedHistory.full_listen_count, 1);
  await pausePlayback();
  await skipToFinal();
  const finalSrc = (await playerState()).src;
  const requestsBeforeFailure = refillRequests().length;
  refillMode = "failure";
  await click("#player-skip");
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-up-next-refill-state") === "failed";`,
    "visible refill failure",
  );
  state = await playerState();
  assert.equal(state.queueState, "exhausted");
  assert.equal(state.queueExhausted, true);
  assert.equal(state.src, finalSrc);
  assert.match(state.status, /Up Next refill failed/);
  assert.match(state.error, /Listening history was preserved/);
  assert.equal(state.errorHidden, false);
  assert.equal(refillRequests().length, requestsBeforeFailure + 1);
  await execute(`
    const player = document.getElementById("player");
    const audio = document.getElementById("player-audio");
    for (let index = 0; index < 4; index += 1) {
      audio.dispatchEvent(new Event("ended"));
      document.getElementById("player-skip").dispatchEvent(new MouseEvent("click", { bubbles: true }));
    }
    return true;
  `);
  await delay(400);
  assert.equal(refillRequests().length, requestsBeforeFailure + 1, "failure must not retry");
  assert.equal((await api(`/api/playback-sessions/${historySession}`)).full_listen_count, 1);

  assert.equal(requests.some((request) => request.path === "/api/recommendations/local"), false);
  const outbound = await execute(`
    return performance.getEntriesByType("resource").map((entry) => entry.name)
      .filter((url) => new URL(url).origin !== location.origin);
  `);
  assert.deepEqual(outbound, []);
  assert.deepEqual(await musicSnapshot(musicDir), snapshotBefore, "Media Files changed");

  console.log(
    `Up Next refill browser verification passed (${REAL_REFILL_ROUTE ? "real refill route" : "injected refill responses"}): no pre-exhaustion work; one shared pending request; stable append/filtering; one refill per Session; manual/reload cancellation; visible non-retrying failure with preserved Full Listen; no outbound resources or Media File changes.`,
  );
} catch (error) {
  console.error(error.stack || error);
  if (appLog) console.error(`App output:\n${appLog}`);
  if (driverLog) console.error(`Geckodriver output:\n${driverLog}`);
  process.exitCode = 1;
} finally {
  refillMode = "failure";
  while (heldRefills.length > 0) {
    try { await heldRefills.shift().release(); } catch { /* Best-effort cleanup. */ }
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
