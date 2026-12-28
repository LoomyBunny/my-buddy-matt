#!/usr/bin/env node
// Issue #24 disposable large-Library browser scenario.
//
// Attach to an already prepared Instance on a unique loopback port (never live
// :8888). Real WebDriver clicks drive the real player and audio. Valid prepared
// and injected stale/held fallback samples are reported separately. This script
// does not create fixtures, deploy, or assume the unmerged G refill interface.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import {
  assertCandidateAppend, expectedQueue, localUrl, mediaFileCounts,
  validateLargePrepared, validatePrepared,
} from "./issue24_browser_utils.mjs";
import { once } from "node:events";
import { mkdir, realpath, writeFile } from "node:fs/promises";
import http from "node:http";
import net from "node:net";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const APP_URL = (process.env.APP_URL || "").replace(/\/$/, "");
const OUTPUT_DIR = process.env.OUTPUT_DIR;
const FIREFOX = process.env.FIREFOX;
const GECKODRIVER = process.env.GECKODRIVER || "geckodriver";
const SAMPLES = Number(process.env.SAMPLES || "2");
const TIMEOUT_MS = Number(process.env.TIMEOUT_MS || "15000");
const INCLUDE_ALBUM = process.env.INCLUDE_ALBUM === "1";
const REQUIRE_LARGE = process.env.REQUIRE_LARGE === "1";
const DECODE_ONLY = process.env.DECODE_ONLY === "1";
const EXPECTED_TRACKS = Number(process.env.EXPECTED_TRACKS || "0");
const EXPECTED_MEDIA_FILES = Number(process.env.EXPECTED_MEDIA_FILES || "0");
const ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf";

let driverProcess;
let driverPort;
let sessionId;
let proxyServer;
let browserUrl;
let browserOrigin;
let mode = "passthrough";
const heldResponses = [];
const requests = [];
const evidence = {
  kind: "issue24.browser-scenario.v1",
  mode: DECODE_ONLY ? "candidate-decode" : "click-timing",
  status: "RUNNING",
  createdAt: new Date().toISOString(),
  appUrl: APP_URL,
  requireLarge: REQUIRE_LARGE,
  timeoutMs: TIMEOUT_MS,
  playbackRate: 0.25,
  requestedVolume: 0,
  requestedMuted: true,
  expectedTracks: EXPECTED_TRACKS || null,
  expectedMediaFiles: EXPECTED_MEDIA_FILES || null,
  thresholds: {
    validClickToAudioMs: process.env.MAX_VALID_CLICK_TO_AUDIO_MS || null,
    fallbackClickToAudioMs: process.env.MAX_FALLBACK_CLICK_TO_AUDIO_MS || null,
    note: "Thresholds apply to click→second distinct advancing timeupdate; no default latency threshold is invented.",
  },
  initialStatus: null,
  finalStatus: null,
  initialPrepared: {},
  finalPrepared: {},
  candidateAudioChecks: [],
  paths: {},
  samples: { valid: [], fallback: [] },
  requests: [],
  browserDocuments: [],
  checks: {},
  pending: {
    gRefill: "PENDING_G_MERGED_CONTRACT_AND_SCENARIO_ADAPTER",
    serverOutbound: "PENDING_EXTERNAL_NETWORK_SANDBOX_EVIDENCE",
    browserNonResourceOutbound: "PENDING_EXTERNAL_BROWSER_NETWORK_SANDBOX_EVIDENCE",
    backgroundMusicBrainzWorker: "PENDING_PROCESS_AND_CODE_REVIEW_EVIDENCE",
    zeroRankingCallGraph: "PENDING_INDEPENDENT_SPEC_REVIEW",
    deployment: "PENDING_EXPLICIT_MAINTAINER_AUTHORIZATION",
  },
};

async function disposableOutput(value) {
  if (!value) throw new Error("OUTPUT_DIR is required");
  const resolved = path.resolve(value);
  if (resolved === "/tmp/opencode" || !resolved.startsWith("/tmp/opencode/")) {
    throw new Error(`OUTPUT_DIR must be a unique child of /tmp/opencode: ${resolved}`);
  }
  const realParent = await realpath(path.dirname(resolved));
  if (realParent !== "/tmp/opencode" && !realParent.startsWith("/tmp/opencode/")) {
    throw new Error(`OUTPUT_DIR parent must remain inside /tmp/opencode: ${realParent}`);
  }
  return resolved;
}

function appTarget() {
  if (!APP_URL) throw new Error("APP_URL is required (a disposable loopback Instance, never :8888)");
  const url = new URL(APP_URL);
  if (url.protocol !== "http:" || url.hostname !== "127.0.0.1") {
    throw new Error(`APP_URL must use http on loopback: ${APP_URL}`);
  }
  if (url.username || url.password || url.search || url.hash) {
    throw new Error("APP_URL cannot contain credentials, a query, or a fragment");
  }
  if (url.pathname !== "" && url.pathname !== "/") {
    throw new Error("APP_URL must be a root origin without a path prefix");
  }
  const port = Number(url.port || "80");
  if (port === 8888) throw new Error("live review port 8888 is forbidden");
  return { hostname: url.hostname, port, prefix: "" };
}

async function freePort() {
  const server = net.createServer();
  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const { port } = server.address();
  server.close();
  await once(server, "close");
  return port;
}

function launch(command, args, env = {}) {
  const child = spawn(command, args, {
    env: { ...process.env, ...env },
    stdio: ["ignore", "ignore", "pipe"],
  });
  child.stderr.on("data", (chunk) => process.stderr.write(chunk));
  child.launchError = null;
  child.on("error", (error) => { child.launchError = error; });
  return child;
}

async function stop(child) {
  if (!child || !child.pid || child.exitCode !== null || child.signalCode !== null) return;
  child.kill("SIGTERM");
  await Promise.race([once(child, "exit"), delay(2000)]);
  if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL");
}

async function waitForHttp(url, predicate, description, timeoutMs = 15000, child = null) {
  const deadline = Date.now() + timeoutMs;
  let lastError;
  while (Date.now() < deadline) {
    if (child?.launchError) throw child.launchError;
    if (child && child.exitCode !== null) {
      throw new Error(`${description}: process exited with code ${child.exitCode}`);
    }
    try {
      const response = await fetch(url, { redirect: "manual" });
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
    redirect: "manual",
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

async function executeAsync(script, args = []) {
  return driver("POST", `/session/${sessionId}/execute/async`, { script, args });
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
    if (!target) throw new Error("missing click target");
    if (!target.closest("#player")) target.scrollIntoView({ block: "center", behavior: "instant" });
    return true;
  `);
  const id = await element(selector);
  await driver("POST", `/session/${sessionId}/element/${id}/click`, {});
}

async function waitForScript(script, description, timeoutMs = TIMEOUT_MS) {
  const deadline = Date.now() + timeoutMs;
  let lastError;
  while (Date.now() < deadline) {
    try {
      if (await execute(script)) return;
    } catch (error) {
      lastError = error;
    }
    await delay(20);
  }
  let snapshot;
  try { snapshot = await playerState(); } catch { /* Preserve the original error. */ }
  throw new Error(`Timed out waiting for ${description}: ${lastError || "condition was false"}\n${JSON.stringify(snapshot, null, 2)}`);
}

async function recordBrowserDocument() {
  if (!sessionId) return;
  const observation = await execute(`
    if (location.protocol !== "http:" || window.__issue24OutboundRecorded) return null;
    window.__issue24OutboundRecorded = true;
    const expectedOrigin = ${JSON.stringify(browserOrigin)};
    return {
      url: location.href,
      origin: location.origin,
      expectedOrigin,
      originMismatch: location.origin !== expectedOrigin,
      outbound: location.origin === expectedOrigin
        ? performance.getEntriesByType("resource").map((entry) => entry.name)
          .filter((url) => new URL(url).origin !== location.origin)
        : [location.href]
    };
  `);
  if (observation) evidence.browserDocuments.push(observation);
}

async function navigate(pathname) {
  const destination = localUrl(pathname, browserUrl);
  await recordBrowserDocument();
  await driver("POST", `/session/${sessionId}/url`, { url: destination });
  await waitForScript(
    `return location.origin === ${JSON.stringify(browserOrigin)} &&
      document.readyState === "complete" && Boolean(document.getElementById("player"));`,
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
      sessionId: player.getAttribute("data-session-id"),
      playbackId: player.getAttribute("data-track-playback-id"),
      selectionKind: player.getAttribute("data-selection-kind"),
      selectionId: Number(player.getAttribute("data-selection-id")),
      queueState: player.getAttribute("data-queue-state"),
      upNextState: player.getAttribute("data-up-next-state"),
      queueIds: player.getAttribute("data-queue-track-ids").split(",").filter(Boolean).map(Number),
      queueIndex: Number(player.getAttribute("data-queue-index")),
      queueExhausted: player.getAttribute("data-queue-exhausted") === "true",
      currentTime: audio.currentTime,
      duration: Number.isFinite(audio.duration) ? audio.duration : null,
      readyState: audio.readyState,
      playbackRate: audio.playbackRate,
      defaultPlaybackRate: audio.defaultPlaybackRate,
      volume: audio.volume,
      muted: audio.muted,
      paused: audio.paused,
      src: audio.src,
      currentSrc: audio.currentSrc
    };
  `);
}

async function appText(pathname) {
  const response = await fetch(localUrl(pathname, APP_URL), { redirect: "manual" });
  const body = await response.text();
  assert.equal(response.status, 200, `${pathname}: HTTP ${response.status}: ${body.slice(0, 500)}`);
  return body;
}

async function api(pathname, expectedStatus = 200) {
  const response = await fetch(localUrl(pathname, APP_URL), { redirect: "manual" });
  const body = await response.text();
  assert.equal(response.status, expectedStatus, `${pathname}: ${body.slice(0, 500)}`);
  return body ? JSON.parse(body) : null;
}

function firstHref(html, prefix) {
  for (const match of html.matchAll(/href="([^"]+)"/g)) {
    if (match[1].startsWith(prefix)) return match[1];
  }
  throw new Error(`No href beginning ${prefix}`);
}

async function discoverPaths() {
  const library = await appText("/library");
  const artistPath = firstHref(library, "/artists/");
  const artist = await appText(artistPath);
  const albumPath = firstHref(artist, "/albums/");
  const album = await appText(albumPath);
  const trackPath = firstHref(album, "/tracks/");
  return {
    track: process.env.TRACK_PATH || trackPath,
    album: process.env.ALBUM_PATH || albumPath,
  };
}

function sendBufferedResponse(res, upstream, record, status, body) {
  const headers = { ...upstream.headers, connection: "close" };
  delete headers["transfer-encoding"];
  delete headers["keep-alive"];
  headers["content-length"] = String(body.length);
  record.upstreamStatus = status;
  record.clientStatus = status;
  record.endHr = Number(process.hrtime.bigint());
  res.writeHead(status, headers);
  res.end(body);
}

async function startProxy(target) {
  const server = http.createServer((req, res) => {
    const chunks = [];
    req.on("data", (chunk) => chunks.push(chunk));
    req.on("end", () => {
      const body = Buffer.concat(chunks);
      const record = {
        index: requests.length,
        method: req.method,
        path: req.url,
        startHr: Number(process.hrtime.bigint()),
        endHr: null,
        upstreamStatus: null,
        clientStatus: null,
        held: false,
      };
      requests.push(record);
      const headers = { ...req.headers, host: `${target.hostname}:${target.port}`, connection: "close" };
      delete headers["content-length"];
      if (body.length > 0) headers["content-length"] = String(body.length);
      const upstream = http.request({
        host: target.hostname,
        port: target.port,
        path: target.prefix + req.url,
        method: req.method,
        headers,
      }, (response) => {
        if (response.statusCode >= 300 && response.statusCode < 400) {
          record.upstreamStatus = response.statusCode;
          record.clientStatus = 502;
          record.endHr = Number(process.hrtime.bigint());
          response.resume();
          res.writeHead(502, { "Content-Type": "text/plain", Connection: "close" });
          res.end("redirects are forbidden in the disposable acceptance scenario");
          return;
        }
        const upNextMatch = req.url.match(/^\/api\/tracks\/(\d+)\/up-next$/);
        if (upNextMatch && mode !== "passthrough") {
          const responseChunks = [];
          response.on("data", (chunk) => responseChunks.push(chunk));
          response.on("end", () => {
            const original = Buffer.concat(responseChunks);
            const stale = Buffer.from(JSON.stringify({
              status: "stale",
              anchor_track_id: Number(upNextMatch[1]),
              candidates: [],
              provenance: null,
              current_provenance: null,
            }));
            const send = () => sendBufferedResponse(res, response, record, response.statusCode, stale);
            record.upstreamBodyBytes = original.length;
            record.clientBodyBytes = stale.length;
            if (mode === "hold-stale") {
              record.held = true;
              heldResponses.push({ record, send });
            } else {
              send();
            }
          });
          return;
        }
        record.upstreamStatus = response.statusCode;
        record.clientStatus = response.statusCode;
        const headers = { ...response.headers, connection: "close" };
        delete headers["transfer-encoding"];
        delete headers["keep-alive"];
        res.writeHead(response.statusCode, headers);
        response.on("end", () => { record.endHr = Number(process.hrtime.bigint()); });
        response.pipe(res);
      });
      upstream.setTimeout(Math.max(30000, TIMEOUT_MS + 5000), () => {
        upstream.destroy(new Error(`upstream timeout for ${req.method} ${req.url}`));
      });
      upstream.on("error", (error) => {
        record.endHr = Number(process.hrtime.bigint());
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

function installProbe(selector, anchorId) {
  return execute(`
    const player = document.getElementById("player");
    const audio = document.getElementById("player-audio");
    // Keep short timing samples below the Full Listen threshold even on an
    // 8-second fixture. This does not replace real decoding or audio progress.
    audio.defaultPlaybackRate = 0.25;
    audio.playbackRate = 0.25;
    const volumeSlider = document.getElementById("player-volume");
    if (volumeSlider) {
      volumeSlider.value = "0";
      volumeSlider.dispatchEvent(new Event("input", { bubbles: true }));
    }
    audio.volume = 0;
    audio.muted = true;
    const selector = ${JSON.stringify(selector)};
    const anchorId = ${JSON.stringify(anchorId)};
    const probe = window.__issue24Probe = {
      armed: false, clickAt: null, dispatchEndAt: null, playCallAt: null,
      playingAt: null, progressAt: null, readyAt: null, fallbackAt: null,
      playingMedia: null, playMedia: null, progressMedia: null, lastMediaTime: 0,
      advancingSamples: 0, firstAdvance: null,
      seekEvents: [], seekGeneration: 0, seekInProgress: false,
      releaseAt: null, operations: [], synchronousOperations: [], anchorId
    };
    const mediaState = () => ({
      currentTime: audio.currentTime,
      duration: Number.isFinite(audio.duration) ? audio.duration : null,
      readyState: audio.readyState,
      playbackRate: audio.playbackRate,
      defaultPlaybackRate: audio.defaultPlaybackRate,
      volume: audio.volume,
      muted: audio.muted,
      paused: audio.paused,
      seeking: audio.seeking,
      src: audio.src,
      currentSrc: audio.currentSrc
    });
    const pathFor = (value) => {
      if (!value) return "";
      try { return new URL(String(value), document.baseURI).pathname; }
      catch { return String(value); }
    };
    const record = (operation, url) => {
      if (!probe.armed) return;
      probe.operations.push({
        operation, path: pathFor(url),
        atMs: probe.clickAt === null ? null : performance.now() - probe.clickAt
      });
    };
    document.addEventListener("click", function (event) {
      const trigger = event.target.closest?.(selector);
      if (!trigger) return;
      probe.armed = true;
      probe.clickAt = performance.now();
      probe.lastMediaTime = audio.currentTime;
      probe.operations = [];
    }, true);
    document.addEventListener("click", function (event) {
      if (!probe.armed || !event.target.closest?.(selector)) return;
      probe.dispatchEndAt = performance.now();
      probe.synchronousOperations = probe.operations.slice();
    });
    const srcDescriptor = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, "src");
    Object.defineProperty(audio, "src", {
      configurable: true,
      enumerable: srcDescriptor.enumerable,
      get() { return srcDescriptor.get.call(this); },
      set(value) { record("src", value); return srcDescriptor.set.call(this, value); }
    });
    for (const method of ["load", "play"]) {
      const original = audio[method].bind(audio);
      audio[method] = function (...args) {
        if (method === "play" && probe.armed && probe.playCallAt === null) {
          probe.playCallAt = performance.now();
          probe.playMedia = mediaState();
        }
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
    const recordSeek = (type) => {
      if (!probe.armed) return;
      probe.seekEvents.push({
        type,
        atMs: probe.clickAt === null ? null : performance.now() - probe.clickAt,
        seekGeneration: probe.seekGeneration,
        media: mediaState()
      });
      // Never combine deltas from opposite sides of a seek. Any seek also
      // invalidates this timing sample through the assertions below.
      probe.advancingSamples = 0;
      probe.firstAdvance = null;
      probe.progressAt = null;
      probe.progressMedia = null;
      probe.lastMediaTime = audio.currentTime;
    };
    audio.addEventListener("seeking", () => {
      probe.seekGeneration += 1;
      probe.seekInProgress = true;
      recordSeek("seeking");
    });
    audio.addEventListener("seeked", () => {
      probe.seekInProgress = false;
      recordSeek("seeked");
      probe.lastMediaTime = audio.currentTime;
    });
    audio.addEventListener("playing", () => {
      if (probe.armed && probe.playingAt === null) {
        probe.playingAt = performance.now();
        probe.playingMedia = mediaState();
      }
    });
    audio.addEventListener("timeupdate", () => {
      const currentTime = audio.currentTime;
      const previousTime = probe.lastMediaTime;
      if (probe.armed && !probe.seekInProgress && !audio.seeking && !audio.paused &&
          currentTime > 0 && currentTime > previousTime) {
        probe.advancingSamples += 1;
        const advancement = {
          previousTime, currentTime,
          seekGeneration: probe.seekGeneration,
          src: audio.src,
          currentSrc: audio.currentSrc
        };
        if (probe.advancingSamples === 1) probe.firstAdvance = advancement;
        if (probe.advancingSamples >= 2 && probe.progressAt === null) {
          probe.progressAt = performance.now();
          probe.progressMedia = {
            ...mediaState(), previousTime, advancingSamples: probe.advancingSamples,
            seekGeneration: probe.seekGeneration,
            firstAdvance: probe.firstAdvance
          };
        }
      }
      probe.lastMediaTime = currentTime;
    });
    new MutationObserver(() => {
      if (!probe.armed) return;
      const state = player.getAttribute("data-up-next-state");
      if (state === "ready" && probe.readyAt === null) probe.readyAt = performance.now();
      if (state === "fallback" && probe.fallbackAt === null) probe.fallbackAt = performance.now();
    }).observe(player, { attributes: true, attributeFilter: ["data-up-next-state"] });
    return true;
  `);
}

async function probe() {
  return execute("return window.__issue24Probe;");
}

async function pauseAfterMeasurement() {
  await execute(`
    const audio = document.getElementById("player-audio");
    if (!audio.paused) audio.pause();
    return true;
  `);
  await waitForScript(`return document.getElementById("player-audio").paused;`, "pause after measured click");
}

const candidateDecodeCache = new Map();

async function decodeCandidate(candidate) {
  const candidateId = Number(candidate.id);
  const cacheKey = `${candidateId}:${candidate.audio_url}`;
  if (candidateDecodeCache.has(cacheKey)) {
    return { ...candidateDecodeCache.get(cacheKey), cacheHit: true };
  }
  const url = localUrl(candidate.audio_url, browserUrl);
  const result = await executeAsync(`
    const url = arguments[0];
    const done = arguments[arguments.length - 1];
    (async () => {
      const response = await fetch(url, { redirect: "manual" });
      const contentType = response.headers.get("content-type");
      if (response.status !== 200) {
        done({ error: "candidate audio HTTP " + response.status, httpStatus: response.status, contentType });
        return;
      }
      const bytes = await response.arrayBuffer();
      const context = new OfflineAudioContext(1, 1, 44100);
      const decoded = await context.decodeAudioData(bytes);
      done({
        httpStatus: response.status,
        contentType,
        durationSeconds: decoded.duration,
        sampleRate: decoded.sampleRate,
        channelCount: decoded.numberOfChannels
      });
    })().catch((error) => done({ error: String(error) }));
  `, [url]);
  assert.ok(!result.error, `candidate ${candidateId} decode failed: ${JSON.stringify(result)}`);
  assert.equal(result.httpStatus, 200);
  assert.ok(Number.isFinite(result.durationSeconds) && result.durationSeconds > 0, JSON.stringify(result));
  assert.ok(Number.isFinite(result.sampleRate) && result.sampleRate > 0, JSON.stringify(result));
  assert.ok(Number.isInteger(result.channelCount) && result.channelCount > 0, JSON.stringify(result));
  const decoded = {
    candidateId,
    path: candidate.audio_url,
    httpStatus: result.httpStatus,
    contentType: result.contentType,
    durationSeconds: result.durationSeconds,
    sampleRate: result.sampleRate,
    channelCount: result.channelCount,
  };
  candidateDecodeCache.set(cacheKey, decoded);
  return { ...decoded, cacheHit: false };
}

async function validateCandidateAudio(prepared, anchorId, status, large) {
  if (large) validateLargePrepared(prepared, anchorId, status);
  else validatePrepared(prepared, anchorId, status);
  for (const candidate of prepared.candidates) {
    const decoded = await decodeCandidate(candidate);
    evidence.candidateAudioChecks.push({ anchorId, ...decoded });
  }
}

function assertSynchronousAudio(sample, anchorId) {
  const operations = sample.synchronousOperations;
  const expectedAudio = `/tracks/${anchorId}/audio`;
  const selected = operations.map((operation, index) => ({ ...operation, index }))
    .filter((operation) => operation.path === expectedAudio);
  const src = selected.findIndex((operation) => operation.operation === "src");
  const load = selected.findIndex((operation, index) => operation.operation === "load" && index > src && src >= 0);
  const play = selected.findIndex((operation, index) => operation.operation === "play" && index > load && load >= 0);
  assert.ok(src >= 0 && load >= 0 && play >= 0, `selected src/load/play were not synchronous: ${JSON.stringify(operations)}`);
  const prepared = operations.findIndex((operation) =>
    operation.operation === "fetch" && operation.path === `/api/tracks/${anchorId}/up-next`);
  assert.ok(prepared > selected[play].index, `prepared read did not follow selected play: ${JSON.stringify(operations)}`);
  assert.equal(operations.some((operation) => operation.operation === "fetch" && operation.path === "/api/recommendations/local"), false);
}

function requestsSince(index) {
  return requests.slice(index);
}

function assertScenarioRequests(sampleRequests, anchorId, expectedPreparedReads = 1) {
  const prepared = sampleRequests.filter((request) => request.path === `/api/tracks/${anchorId}/up-next`);
  assert.equal(prepared.length, expectedPreparedReads, JSON.stringify(sampleRequests));
  assert.equal(sampleRequests.filter((request) => request.path === "/api/recommendations/local").length, 0);
  assert.equal(sampleRequests.filter((request) => request.path === "/api/play-events").length, 0);
  assert.equal(sampleRequests.filter((request) => request.path.includes("/full-listen")).length, 0,
    "short timing samples must not earn a Full Listen");
  // No preparation/refill API is allowed before exhaustion. G's eventual route
  // will be allowlisted only after its merged contract is supplied.
  const allowedApi = new Set([`/api/tracks/${anchorId}/up-next`]);
  const unexpectedApi = sampleRequests.filter((request) => request.path.startsWith("/api/") && !allowedApi.has(request.path));
  assert.deepEqual(unexpectedApi.map((request) => request.path), [], "unexpected click-path API work");
}

function timing(sample) {
  const probe = sample.probe;
  assert.ok(probe.clickAt !== null && probe.playingAt !== null && probe.progressAt !== null, JSON.stringify(probe));
  return {
    clickToPlayCallMs: probe.playCallAt - probe.clickAt,
    clickToPlayingMs: probe.playingAt - probe.clickAt,
    clickToAudioMs: probe.progressAt - probe.clickAt,
    clickToReadyMs: probe.readyAt === null ? null : probe.readyAt - probe.clickAt,
    clickToFallbackMs: probe.fallbackAt === null ? null : probe.fallbackAt - probe.clickAt,
    releaseToFallbackMs: probe.releaseAt === null || probe.fallbackAt === null ? null : probe.fallbackAt - probe.releaseAt,
    playingMedia: probe.playingMedia,
    playMedia: probe.playMedia,
    progressMedia: probe.progressMedia,
    seekEvents: probe.seekEvents,
  };
}

async function selectionContext(kind, pathname) {
  await navigate(pathname);
  if (kind === "track") {
    await waitForScript(`return Boolean(document.querySelector(".track-detail [data-play-track]"));`, "Track control");
    const anchorId = Number(await execute(`return document.querySelector(".track-detail [data-play-track]").getAttribute("data-track-id");`));
    return {
      kind, pathname, anchorId, context: [anchorId],
      selector: `.track-detail [data-play-track][data-track-id="${anchorId}"]`,
    };
  }
  await waitForScript(`return Boolean(document.querySelector("[data-play-album]"));`, "Album control");
  const context = await execute(`
    return Array.from(document.querySelectorAll("[data-play-track]"))
      .map((button) => Number(button.getAttribute("data-track-id")));
  `);
  assert.ok(context.length > 0, "Album scenario needs context Tracks");
  const anchorId = context[0];
  return { kind, pathname, anchorId, context, selector: "[data-play-album]" };
}

async function runSample(selection, fallback, sampleIndex) {
  const prepared = await api(`/api/tracks/${selection.anchorId}/up-next`);
  if (REQUIRE_LARGE) validateLargePrepared(prepared, selection.anchorId, evidence.initialStatus);
  else validatePrepared(prepared, selection.anchorId, evidence.initialStatus);
  if (REQUIRE_LARGE && !fallback) assertCandidateAppend(prepared, selection.context);
  await navigate(selection.pathname);
  await installProbe(selection.selector, selection.anchorId);
  const requestStart = requests.length;
  const held = fallback && sampleIndex === 0;
  mode = fallback ? (held ? "hold-stale" : "stale") : "passthrough";
  await click(selection.selector);
  await waitForScript(`return window.__issue24Probe.progressAt !== null;`, `${selection.kind} real audio progress`);
  const playingState = await playerState();
  let state = playingState;
  if (held) {
    assert.equal(state.upNextState, "loading", "held fallback must not block immediate context playback");
    assert.deepEqual(state.queueIds, selection.context);
    assert.equal(heldResponses.length, 1, "exactly one fallback response should be held");
    await execute(`window.__issue24Probe.releaseAt = performance.now(); return true;`);
    heldResponses.shift().send();
  }
  if (fallback) {
    await waitForScript(`return document.getElementById("player").getAttribute("data-up-next-state") === "fallback";`, "fallback state");
  } else {
    await waitForScript(`return document.getElementById("player").getAttribute("data-up-next-state") === "ready";`, "prepared ready state");
  }
  state = await playerState();
  const playingSessionId = playingState.sessionId;
  const playingSrc = playingState.src;
  assert.ok(playingSessionId, "real audio progress did not have a Playback Session");
  assert.ok(playingSrc.endsWith(`/tracks/${selection.anchorId}/audio`));
  await pauseAfterMeasurement();
  mode = "passthrough";
  const rawProbe = await probe();
  const progressMedia = rawProbe.progressMedia;
  assert.ok(progressMedia, "missing media state at the measured audio event");
  assert.ok(progressMedia.currentTime > progressMedia.previousTime,
    `audio did not advance: ${JSON.stringify(progressMedia)}`);
  assert.ok(progressMedia.advancingSamples >= 2 && progressMedia.firstAdvance &&
    progressMedia.firstAdvance.currentTime > progressMedia.firstAdvance.previousTime,
    `fewer than two distinct positive media-time deltas: ${JSON.stringify(progressMedia)}`);
  assert.equal(rawProbe.seekEvents.length, 0, `seek invalidated timing sample: ${JSON.stringify(rawProbe.seekEvents)}`);
  assert.equal(progressMedia.seekGeneration, 0);
  assert.equal(progressMedia.firstAdvance.seekGeneration, 0);
  assert.equal(progressMedia.seeking, false);
  assert.ok(rawProbe.playMedia, "missing media state at native play call");
  assert.equal(rawProbe.playMedia.currentTime, 0, "selected Track did not start at position zero");
  assert.equal(rawProbe.playMedia.seeking, false);
  assert.ok(rawProbe.playMedia.src.endsWith(`/tracks/${selection.anchorId}/audio`));
  assert.ok(progressMedia.src.endsWith(`/tracks/${selection.anchorId}/audio`));
  assert.equal(progressMedia.firstAdvance.src, progressMedia.src, "media identity changed between deltas");
  assert.equal(progressMedia.playbackRate, 0.25);
  assert.equal(progressMedia.defaultPlaybackRate, 0.25);
  assert.ok(progressMedia.volume === 0 || progressMedia.muted === true,
    `timing audio was not silent: ${JSON.stringify(progressMedia)}`);
  assert.ok(Number.isFinite(progressMedia.duration) && progressMedia.duration > 0);
  assert.equal(progressMedia.paused, false);
  const sampleRequests = requestsSince(requestStart);
  const sample = {
    kind: selection.kind,
    mode: fallback ? (held ? "held-stale" : "stale") : "ready",
    sampleIndex,
    anchorId: selection.anchorId,
    context: selection.context,
    expectedQueue: fallback ? selection.context : expectedQueue(prepared, selection.context),
    state,
    probe: rawProbe,
    synchronousOperations: rawProbe.synchronousOperations,
    requests: sampleRequests,
    preparedResponse: prepared,
  };
  sample.timing = timing(sample);
  assertSynchronousAudio(sample, selection.anchorId);
  assertScenarioRequests(sampleRequests, selection.anchorId);
  assert.equal(state.sessionId, playingSessionId, "prepared/fallback completion replaced the Session");
  assert.equal(state.src, playingSrc, "prepared/fallback completion restarted the selected audio");
  assert.equal(state.queueIndex, 0);
  assert.deepEqual(state.queueIds, sample.expectedQueue);
  assert.equal(new Set(state.queueIds).size, state.queueIds.length);
  assert.equal(state.upNextState, fallback ? "fallback" : "ready");
  assert.ok(state.src.endsWith(`/tracks/${selection.anchorId}/audio`));
  if (fallback) assert.ok(sample.timing.clickToFallbackMs >= 0);
  else assert.ok(sample.timing.clickToReadyMs >= 0);
  const threshold = fallback ? process.env.MAX_FALLBACK_CLICK_TO_AUDIO_MS : process.env.MAX_VALID_CLICK_TO_AUDIO_MS;
  if (threshold) {
    assert.ok(sample.timing.clickToAudioMs <= Number(threshold),
      `${selection.kind} ${sample.mode} click→audio ${sample.timing.clickToAudioMs}ms exceeded ${threshold}ms`);
  }
  evidence.samples[fallback ? "fallback" : "valid"].push(sample);
  return sample;
}

function summarize(samples) {
  if (samples.length === 0) return null;
  const values = samples.map((sample) => sample.timing.clickToAudioMs).sort((a, b) => a - b);
  const nearestRank = (fraction) => values[Math.min(values.length - 1, Math.ceil(fraction * values.length) - 1)];
  return {
    samples: values.length,
    minMs: values[0],
    medianMs: nearestRank(0.5),
    p95Ms: nearestRank(0.95),
    maxMs: values.at(-1),
    clickToPlayingMs: samples.map((sample) => sample.timing.clickToPlayingMs),
    clickToAudioMs: values,
  };
}

function updateSummaries() {
  evidence.summaries = {
    valid: Object.fromEntries(["track", "album"].map((kind) => [kind,
      summarize(evidence.samples.valid.filter((sample) => sample.kind === kind))])),
    fallback: Object.fromEntries(["track", "album"].map((kind) => [kind,
      summarize(evidence.samples.fallback.filter((sample) => sample.kind === kind))])),
  };
}

async function saveEvidence(outputDir) {
  updateSummaries();
  evidence.requests = requests;
  evidence.finishedAt = new Date().toISOString();
  await writeFile(path.join(outputDir, "browser-evidence.json"), JSON.stringify(evidence, null, 2) + "\n", { flag: "wx" });
}

let outputDir;
let outputReady = false;
try {
  outputDir = await disposableOutput(OUTPUT_DIR);
  const target = appTarget();
  if (!Number.isInteger(SAMPLES) || SAMPLES < 1) throw new Error("SAMPLES must be a positive integer");
  if (!Number.isFinite(TIMEOUT_MS) || TIMEOUT_MS <= 0) throw new Error("TIMEOUT_MS must be positive and finite");
  for (const name of ["MAX_VALID_CLICK_TO_AUDIO_MS", "MAX_FALLBACK_CLICK_TO_AUDIO_MS"]) {
    if (process.env[name] && (!Number.isFinite(Number(process.env[name])) || Number(process.env[name]) <= 0)) {
      throw new Error(`${name} must be a positive finite number`);
    }
  }
  if (REQUIRE_LARGE) {
    if (EXPECTED_TRACKS !== 58566 || EXPECTED_MEDIA_FILES !== 118478) {
      throw new Error("REQUIRE_LARGE=1 requires EXPECTED_TRACKS=58566 and EXPECTED_MEDIA_FILES=118478");
    }
    if (!INCLUDE_ALBUM) throw new Error("final large gate requires INCLUDE_ALBUM=1");
    if (!DECODE_ONLY && SAMPLES < 3) throw new Error("final large timing gate requires SAMPLES>=3");
    if (!DECODE_ONLY && (!process.env.MAX_VALID_CLICK_TO_AUDIO_MS || !process.env.MAX_FALLBACK_CLICK_TO_AUDIO_MS)) {
      throw new Error("final large timing gate requires maintainer-set valid and fallback latency thresholds");
    }
    if (!process.env.TRACK_PATH || !process.env.ALBUM_PATH) {
      throw new Error("final large gate requires explicit TRACK_PATH and ALBUM_PATH anchors");
    }
  }
  await mkdir(outputDir, { recursive: false });
  outputReady = true;
  const temporaryDir = path.join(outputDir, "tmp");
  await mkdir(temporaryDir);

  evidence.initialStatus = await api("/api/up-next/status");
  assert.equal(evidence.initialStatus.state, "completed");
  assert.equal(evidence.initialStatus.order_ready, true);
  assert.equal(evidence.initialStatus.candidate_limit, 25);
  if (REQUIRE_LARGE) assert.equal(evidence.initialStatus.batch_size, 256);
  if (EXPECTED_TRACKS) {
    for (const field of ["total_tracks", "scored_tracks", "completed_tracks"]) {
      assert.equal(evidence.initialStatus[field], EXPECTED_TRACKS, field);
    }
  }
  if (EXPECTED_MEDIA_FILES) {
    const library = await appText("/library");
    for (const state of ["indexed", "discovered"]) {
      assert.ok(mediaFileCounts(library, state).includes(EXPECTED_MEDIA_FILES),
        `Library ${state} Media File count ${EXPECTED_MEDIA_FILES}`);
    }
  }
  evidence.paths = await discoverPaths();

  proxyServer = await startProxy(target);
  browserUrl = `http://127.0.0.1:${proxyServer.address().port}`;
  browserOrigin = new URL(browserUrl).origin;
  driverPort = await freePort();
  driverProcess = launch(GECKODRIVER, ["--host", "127.0.0.1", "--port", String(driverPort)], { TMPDIR: temporaryDir });
  const driverStatus = await waitForHttp(
    `http://127.0.0.1:${driverPort}/status`,
    (response) => response.status === 200,
    "geckodriver readiness",
    TIMEOUT_MS,
    driverProcess,
  );
  evidence.geckodriverStatus = JSON.parse(driverStatus);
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
            "browser.safebrowsing.downloads.enabled": false,
            "datareporting.healthreport.uploadEnabled": false,
            "datareporting.policy.dataSubmissionEnabled": false,
            "toolkit.telemetry.enabled": false,
            "app.update.enabled": false,
            "app.update.auto": false,
            "extensions.update.enabled": false,
            "network.trr.mode": 5,
          },
        },
      },
    },
  });
  sessionId = session.sessionId;
  evidence.browserCapabilities = session.capabilities;
  await driver("POST", `/session/${sessionId}/timeouts`, {
    pageLoad: Math.max(30000, TIMEOUT_MS + 5000),
    script: Math.max(15000, TIMEOUT_MS + 5000),
    implicit: 0,
  });

  const selections = [await selectionContext("track", evidence.paths.track)];
  if (INCLUDE_ALBUM) selections.push(await selectionContext("album", evidence.paths.album));
  for (const selection of selections) {
    const key = `${selection.kind}:${selection.anchorId}`;
    const prepared = await api(`/api/tracks/${selection.anchorId}/up-next`);
    if (REQUIRE_LARGE) validateLargePrepared(prepared, selection.anchorId, evidence.initialStatus);
    else validatePrepared(prepared, selection.anchorId, evidence.initialStatus);
    evidence.initialPrepared[key] = prepared;
    if (REQUIRE_LARGE) assertCandidateAppend(prepared, selection.context);
  }

  if (DECODE_ONLY) {
    for (const selection of selections) {
      const key = `${selection.kind}:${selection.anchorId}`;
      await validateCandidateAudio(
        evidence.initialPrepared[key], selection.anchorId, evidence.initialStatus, REQUIRE_LARGE,
      );
    }
    assert.ok(evidence.candidateAudioChecks.length > 0,
      "decode-only mode requires at least one candidate audio decode");
  } else {
    for (const selection of selections) {
      for (let index = 0; index < SAMPLES; index += 1) {
        await runSample(selection, false, index);
      }
      for (let index = 0; index < SAMPLES; index += 1) {
        await runSample(selection, true, index);
      }
    }
  }

  evidence.finalStatus = await api("/api/up-next/status");
  assert.deepEqual(evidence.finalStatus, evidence.initialStatus, "scenario requests changed preparation status/cursors/provenance");
  for (const selection of selections) {
    const key = `${selection.kind}:${selection.anchorId}`;
    evidence.finalPrepared[key] = await api(`/api/tracks/${selection.anchorId}/up-next`);
    assert.deepEqual(evidence.finalPrepared[key], evidence.initialPrepared[key], "prepared response changed during scenario requests");
  }
  await recordBrowserDocument();
  const originMismatches = evidence.browserDocuments.filter((document) => document.originMismatch);
  assert.deepEqual(originMismatches, [], "browser left the disposable proxy origin");
  const outbound = evidence.browserDocuments.flatMap((document) => document.outbound);
  assert.deepEqual(outbound, [], "an observed browser document made an outbound resource request");
  const sharedChecks = {
    rawPreparedCandidatesAndProvenance: "PASS",
    preparedStatusAndResponsesUnchanged: "PASS",
    browserDocumentResourceTiming: "PASS_OBSERVED_DOCUMENTS_ONLY",
    browserOriginConfinement: "PASS_OBSERVED_DOCUMENTS_ONLY",
    browserDocumentCount: evidence.browserDocuments.length,
  };
  if (DECODE_ONLY) {
    evidence.checks = { candidateAudioDecode: "PASS", ...sharedChecks };
    evidence.status = "PASS_CANDIDATE_DECODE";
  } else {
    evidence.checks = {
      realAudioProgress: "PASS",
      actualMediaRateVolumeAndAdvance: "PASS",
      synchronousSelectedAudioBeforePreparedRead: "PASS",
      validAndFallbackMeasuredSeparately: "PASS",
      noStatelessRecommendationOrPreExhaustionApi: "PASS",
      candidateAudioDecode: "PENDING_SEPARATE_DECODE_ONLY_RUN",
      ...sharedChecks,
    };
    evidence.status = "PASS_FUNCTIONAL_SCENARIO";
  }
  updateSummaries();
  console.log(JSON.stringify({ status: evidence.status, summaries: evidence.summaries, outputDir }, null, 2));
} catch (error) {
  evidence.status = "FAIL";
  evidence.error = error.stack || String(error);
  console.error(error.stack || error);
  process.exitCode = 1;
} finally {
  mode = "passthrough";
  while (heldResponses.length > 0) {
    try { heldResponses.shift().send(); } catch { /* Best-effort cleanup. */ }
  }
  if (sessionId && driverPort) {
    try { await recordBrowserDocument(); } catch { /* Best effort. */ }
    try { await driver("DELETE", `/session/${sessionId}`); } catch { /* Best effort. */ }
  }
  await stop(driverProcess);
  if (proxyServer) {
    proxyServer.close();
    await once(proxyServer, "close");
  }
  if (outputReady) {
    try { await saveEvidence(outputDir); } catch (error) {
      console.error(`Could not save browser evidence: ${error}`);
      process.exitCode = 1;
    }
  }
}
