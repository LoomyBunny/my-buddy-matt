#!/usr/bin/env node
// Issue #39 acceptance coverage: verify dual-<audio> pre-buffering swaps the
// already-loading element into the active role on Queue advance, preserving
// volume/mute, Full Listen tracking, and Session integrity.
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
    const prebuffer = document.getElementById("player-audio-prebuffer");
    if (!player || !audio) return null;
    return {
      state: player.getAttribute("data-playback-state"),
      title: document.getElementById("player-track").textContent,
      sessionId: player.getAttribute("data-session-id"),
      playbackId: player.getAttribute("data-track-playback-id"),
      queueIds: player.getAttribute("data-queue-track-ids").split(",").filter(Boolean).map(Number),
      queueIndex: Number(player.getAttribute("data-queue-index")),
      queueExhausted: player.getAttribute("data-queue-exhausted") === "true",
      prebufferSwaps: Number(player.getAttribute("data-prebuffer-swaps") || "0"),
      listenedMs: Number(player.getAttribute("data-listened-ms") || "0"),
      fullListenState: player.getAttribute("data-full-listen-state"),
      activeAudioId: audio.id,
      activeSrc: audio.getAttribute("src"),
      activePaused: audio.paused,
      activeCurrentTime: audio.currentTime,
      activeDuration: Number.isFinite(audio.duration) ? audio.duration : null,
      activeVolume: audio.volume,
      activeMuted: audio.muted,
      prebufferExists: Boolean(prebuffer),
      prebufferTrackId: prebuffer ? prebuffer.getAttribute("data-prebuffer-track-id") : null,
      prebufferSrc: prebuffer ? prebuffer.getAttribute("src") : null,
      prebufferReadyState: prebuffer ? prebuffer.readyState : null,
    };
  `);
}

function linkHref(html, text) {
  const escaped = text.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const match = html.match(new RegExp(`<a href="([^"]+)"[^>]*>${escaped}</a>`));
  assert.ok(match, `Could not find link for ${text}`);
  return match[1];
}

async function makeTrack(destination, title, trackNumber, album = "Prebuffer Album") {
  await run(FFMPEG, [
    "-v", "error",
    "-y",
    "-stream_loop", "15",
    "-i", FIXTURE,
    "-t", "3",
    "-map_metadata", "-1",
    "-c:a", "libvorbis",
    "-metadata", `title=${title}`,
    "-metadata", "artist=Prebuffer Artist",
    "-metadata", `album=${album}`,
    "-metadata", "album_artist=Prebuffer Artist",
    "-metadata", `track=${trackNumber}`,
    "-metadata", "genre=Rock",
    destination,
  ]);
}

async function seekNearEnd() {
  await execute(`
    const audio = document.getElementById("player-audio");
    audio.currentTime = Math.max(0, audio.duration - 0.15);
    return true;
  `);
}

try {
  await Promise.all([access(BIN), access(FIXTURE)]);
  await mkdir("/tmp/opencode", { recursive: true });
  tempDir = await mkdtemp(path.join("/tmp/opencode", "player-prebuffer-"));
  const musicDir = path.join(tempDir, "music");
  const dataDir = path.join(tempDir, "data");
  await mkdir(musicDir);
  await mkdir(dataDir);
  await makeTrack(path.join(musicDir, "one.ogg"), "Prebuffer Track One", 1);
  await makeTrack(path.join(musicDir, "two.ogg"), "Prebuffer Track Two", 2);
  await makeTrack(path.join(musicDir, "three.ogg"), "Prebuffer Track Three", 3);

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
  const artistPath = linkHref(library, "Prebuffer Artist");
  const artistPage = await (await fetch(`${baseUrl}${artistPath}`)).text();
  const albumPath = linkHref(artistPage, "Prebuffer Album");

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

  // Set a non-default volume to verify it survives element swaps.
  await execute(`
    const slider = document.getElementById("player-volume");
    slider.value = "37";
    slider.dispatchEvent(new Event("input", { bubbles: true }));
    return true;
  `);

  // Start playback on the first track.
  await click(`.album [data-play-track][data-track-id="${firstId}"]`);
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-playback-state") === "playing" && document.getElementById("player-track").textContent === "Prebuffer Track One";`,
    "first Track playing",
  );

  let state = await snapshotPlayer();
  assert.equal(state.prebufferSwaps, 0, "No swaps before first advance");
  assert.equal(state.activeAudioId, "player-audio", "Active element exposes player-audio ID");
  assert.equal(state.activeVolume, 0.37, "Volume set before playback");
  assert.deepEqual(state.queueIds, [firstId, secondId, thirdId]);
  assert.equal(state.queueIndex, 0);

  // The prebuffer element should hold the second track.
  await waitForScript(
    `return document.getElementById("player-audio-prebuffer") && document.getElementById("player-audio-prebuffer").getAttribute("data-prebuffer-track-id") === "${secondId}";`,
    "prebuffer holds second Track",
  );
  state = await snapshotPlayer();
  assert.equal(state.prebufferTrackId, String(secondId), "Prebuffer tagged with second Track ID");
  assert.ok(state.prebufferSrc, "Prebuffer has a src URL");
  assert.equal(state.prebufferExists, true);

  // Let some audio play so Full Listen sampling accumulates evidence.
  await waitForScript(
    `return document.getElementById("player-audio").currentTime > 0.5;`,
    "first Track playback advances",
  );
  state = await snapshotPlayer();
  assert.ok(state.listenedMs > 0, "Full Listen sampling accumulated listening time");
  const sessionBeforeAdvance = state.sessionId;
  const playbackBeforeAdvance = state.playbackId;

  // Seek near the end to trigger advance. Measure the transition.
  const advanceStart = Date.now();
  await seekNearEnd();
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-playback-state") === "playing" && document.getElementById("player-track").textContent === "Prebuffer Track Two";`,
    "advance to second Track via prebuffer swap",
    5000,
  );
  const advanceMs = Date.now() - advanceStart;

  state = await snapshotPlayer();
  assert.equal(state.prebufferSwaps, 1, "Exactly one prebuffer swap on first advance");
  assert.equal(state.activeAudioId, "player-audio", "Active element still exposes player-audio ID after swap");
  assert.equal(state.sessionId, sessionBeforeAdvance, "Session retained across swap");
  assert.notEqual(state.playbackId, playbackBeforeAdvance, "New Track Playback after advance");
  assert.equal(state.queueIndex, 1);
  assert.equal(state.activeVolume, 0.37, "Volume preserved across swap");
  assert.equal(state.activeMuted, false, "Mute state preserved across swap");
  assert.ok(state.activeCurrentTime < 1.5, "Swapped element starts near the beginning");
  assert.ok(advanceMs < 5000, `Advance completed in ${advanceMs}ms (well under timeout)`);

  // The prebuffer should now hold the third track.
  await waitForScript(
    `return document.getElementById("player-audio-prebuffer") && document.getElementById("player-audio-prebuffer").getAttribute("data-prebuffer-track-id") === "${thirdId}";`,
    "prebuffer holds third Track after first swap",
  );
  state = await snapshotPlayer();
  assert.equal(state.prebufferTrackId, String(thirdId), "Prebuffer re-armed with third Track ID");

  // Verify Full Listen tracking continues on the swapped element.
  await waitForScript(
    `return document.getElementById("player-audio").currentTime > 0.5;`,
    "second Track playback advances on swapped element",
  );
  state = await snapshotPlayer();
  assert.ok(state.listenedMs > 0, "Full Listen sampling continues on swapped element");

  // Advance to the third track — another swap.
  const secondAdvanceStart = Date.now();
  await seekNearEnd();
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-playback-state") === "playing" && document.getElementById("player-track").textContent === "Prebuffer Track Three";`,
    "advance to third Track via second prebuffer swap",
    5000,
  );
  const secondAdvanceMs = Date.now() - secondAdvanceStart;

  state = await snapshotPlayer();
  assert.equal(state.prebufferSwaps, 2, "Two prebuffer swaps after two advances");
  assert.equal(state.sessionId, sessionBeforeAdvance, "Session retained across both swaps");
  assert.equal(state.queueIndex, 2);
  assert.equal(state.activeVolume, 0.37, "Volume still preserved after second swap");
  assert.ok(secondAdvanceMs < 5000, `Second advance completed in ${secondAdvanceMs}ms`);

  // Queue is now exhausted (3 tracks, at index 2). The prebuffer should be cleared.
  await waitForScript(
    `return !document.getElementById("player-audio-prebuffer") || !document.getElementById("player-audio-prebuffer").getAttribute("data-prebuffer-track-id");`,
    "prebuffer cleared at queue end",
  );

  // Seek to the end of the final track — queue exhaustion, no more swaps.
  await seekNearEnd();
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-queue-exhausted") === "true" || document.getElementById("player").getAttribute("data-playback-state") === "ended";`,
    "queue exhaustion after final Track",
    10000,
  );
  state = await snapshotPlayer();
  assert.equal(state.prebufferSwaps, 2, "No additional swaps after queue exhaustion");

  console.log(`Prebuffer browser verification passed: ${state.prebufferSwaps} swaps, ` +
    `advance times ${advanceMs}ms/${secondAdvanceMs}ms, volume preserved at 0.37, ` +
    `Session retained, Full Listen sampling continuous across swaps.`);
} catch (error) {
  console.error(error);
  if (appLog) console.error("App log:\n" + appLog.slice(-4000));
  if (driverLog) console.error("Geckodriver log:\n" + driverLog.slice(-2000));
  process.exitCode = 1;
} finally {
  if (sessionId && driverPort) {
    await driver("DELETE", `/session/${sessionId}`).catch(() => {});
  }
  await stop(driverProcess);
  await stop(appProcess);
  if (tempDir) await rm(tempDir, { recursive: true, force: true });
}
