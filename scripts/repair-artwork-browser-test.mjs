#!/usr/bin/env node
// Focused real-artwork verification. Requires a PREBUILT real binary, Firefox,
// geckodriver, ffmpeg, Python 3 (stdlib sqlite3), and Node.js 22+. This script
// never builds the app and never uses live Music/Data or port 8888.
//
// All fixtures and direct DB writes are confined to a fresh /tmp/opencode
// directory. Filesystem scans are deferred after the initial two-Track scan so
// the deliberately malicious, direct-DB rows remain stable during the test.
// A nine-minute watchdog leaves time for cleanup within the ten-minute budget.

import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import {
  access,
  mkdir,
  mkdtemp,
  readFile,
  rm,
  stat,
  symlink,
  truncate,
  writeFile,
} from "node:fs/promises";
import net from "node:net";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { deflateSync } from "node:zlib";

const ROOT = fileURLToPath(new URL("../", import.meta.url));
const BIN = process.env.BIN || path.join(ROOT, "target/debug/my-buddy-matt");
const FIREFOX = process.env.FIREFOX;
const GECKODRIVER = process.env.GECKODRIVER || "geckodriver";
const FFMPEG = process.env.FFMPEG || "ffmpeg";
const PYTHON = process.env.PYTHON || "python3";
const FIXTURE = path.join(ROOT, "tests/fixtures/track.ogg");
const ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf";
const MAX_ARTWORK_BYTES = 16 * 1024 * 1024;
const WATCHDOG_MS = 9 * 60 * 1000;
const SVG_MIME = "image/svg+xml; charset=utf-8";

let tempDir;
let musicDir;
let dataDir;
let databasePath;
let baseUrl;
let appProcess;
let driverProcess;
let driverPort;
let sessionId;
let appLog = "";
let driverLog = "";
let watchdog;
let cleanupPromise;
const runChildren = new Set();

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

function run(command, args, timeoutMs = 30000) {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, { stdio: ["ignore", "pipe", "pipe"] });
    runChildren.add(child);
    let stdout = "";
    let stderr = "";
    const timer = setTimeout(() => {
      child.kill("SIGKILL");
      reject(new Error(`${command} exceeded ${timeoutMs}ms: ${args.join(" ")}`));
    }, timeoutMs);
    child.stdout.on("data", (chunk) => { stdout += chunk; });
    child.stderr.on("data", (chunk) => { stderr += chunk; });
    child.on("error", (error) => {
      clearTimeout(timer);
      runChildren.delete(child);
      reject(error);
    });
    child.on("close", (code) => {
      clearTimeout(timer);
      runChildren.delete(child);
      if (code === 0) resolve({ stdout, stderr });
      else reject(new Error(`${command} exited with ${code}:\n${stderr}`));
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
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  try { child.kill("SIGTERM"); } catch { return; }
  await Promise.race([once(child, "exit"), delay(2000)]);
  if (child.exitCode === null && child.signalCode === null) {
    try { child.kill("SIGKILL"); } catch { return; }
    await Promise.race([once(child, "exit"), delay(2000)]);
  }
}

function cleanup() {
  if (!cleanupPromise) {
    cleanupPromise = (async () => {
      await Promise.all([...runChildren].map((child) => stop(child)));
      if (sessionId && driverPort) {
        try { await driver("DELETE", `/session/${sessionId}`); } catch { /* Best effort. */ }
      }
      await stop(driverProcess);
      await stop(appProcess);
      if (tempDir) {
        assert.ok(tempDir.startsWith("/tmp/opencode/repair-artwork-"), tempDir);
        await rm(tempDir, { recursive: true, force: true });
      }
    })();
  }
  return cleanupPromise;
}

async function waitForHttp(url, predicate, description, timeoutMs = 20000) {
  const deadline = Date.now() + timeoutMs;
  let lastError;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(url, { signal: AbortSignal.timeout(2000) });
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
    // Firefox first-session startup can exceed ten seconds on a cold host.
    // The separate nine-minute watchdog still bounds the complete check.
    signal: AbortSignal.timeout(60000),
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
  await execute(`
    const target = document.querySelector(${JSON.stringify(selector)});
    if (target && !target.closest("#player")) {
      target.scrollIntoView({ block: "center", behavior: "instant" });
    }
    return Boolean(target);
  `);
  const id = await element(selector);
  await driver("POST", `/session/${sessionId}/element/${id}/click`, {});
}

async function navigate(pathname) {
  await driver("POST", `/session/${sessionId}/url`, { url: `${baseUrl}${pathname}` });
  await waitForScript(
    `return document.readyState === "complete" && Boolean(document.getElementById("player"));`,
    `page ${pathname}`,
  );
}

async function artworkSnapshot() {
  return execute(`
    const player = document.getElementById("player");
    const image = document.querySelector("#player-thumbnail img[data-artwork]");
    if (!player) return null;
    return {
      state: player.getAttribute("data-playback-state"),
      title: document.getElementById("player-track").textContent,
      queueIds: player.getAttribute("data-queue-track-ids"),
      queueIndex: player.getAttribute("data-queue-index"),
      thumbnail: document.getElementById("player-thumbnail").innerHTML,
      image: image ? {
        src: image.src,
        currentSrc: image.currentSrc,
        complete: image.complete,
        hidden: image.hidden,
        naturalWidth: image.naturalWidth,
        naturalHeight: image.naturalHeight
      } : null,
      events: window.__artworkProbe ? window.__artworkProbe.events : null,
      errors: window.__artworkErrorEvents || null
    };
  `);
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
  try { snapshot = await artworkSnapshot(); } catch { /* Preserve the timeout. */ }
  throw new Error(
    `Timed out waiting for ${description}: ${lastError || "condition was false"}\n${JSON.stringify(snapshot, null, 2)}`,
  );
}

async function queryDatabase(sql, params = []) {
  const program = `
import json, sqlite3, sys
connection = sqlite3.connect("file:" + sys.argv[1] + "?mode=ro", uri=True)
rows = connection.execute(sys.argv[2], json.loads(sys.argv[3])).fetchall()
print(json.dumps(rows))
`;
  const { stdout } = await run(PYTHON, ["-c", program, databasePath, sql, JSON.stringify(params)]);
  return JSON.parse(stdout);
}

async function seedCases(cases) {
  const program = `
import json, sqlite3, sys
connection = sqlite3.connect(sys.argv[1], timeout=10)
connection.execute("PRAGMA foreign_keys = ON")
result = {}
try:
    connection.execute("BEGIN IMMEDIATE")
    for case in json.loads(sys.argv[2]):
        key = case["key"]
        artist_id = connection.execute(
            "INSERT INTO artists (name) VALUES (?)",
            ("Repair " + key + " Artist",),
        ).lastrowid
        album_id = connection.execute(
            "INSERT INTO albums (title, album_artist_id) VALUES (?, ?)",
            ("Repair " + key + " Album", artist_id),
        ).lastrowid
        track_id = connection.execute(
            "INSERT INTO tracks (preferred_media_file_id, normalized_identity_key, title, album_id, disc_number, track_number, duration_ms) VALUES (NULL, NULL, ?, ?, 1, 1, 8000)",
            (case["title"], album_id),
        ).lastrowid
        connection.execute(
            "INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, 0)",
            (track_id, artist_id),
        )
        media_id = connection.execute(
            "INSERT INTO media_files (track_id, path, file_size, modified_ns, fidelity_rank, genres_version, identifier_version) VALUES (?, ?, 0, 0, 0, 1, 1)",
            (track_id, case["path"]),
        ).lastrowid
        connection.execute(
            "UPDATE tracks SET preferred_media_file_id = ? WHERE id = ?",
            (media_id, track_id),
        )
        result[key] = {"trackId": track_id, "albumId": album_id, "artistId": artist_id}
    connection.commit()
except Exception:
    connection.rollback()
    raise
print(json.dumps(result))
`;
  const { stdout } = await run(PYTHON, ["-c", program, databasePath, JSON.stringify(cases)]);
  return JSON.parse(stdout);
}

async function seedAlbumCorrection(trackId, value, idempotencyKey) {
  const program = `
import sqlite3, sys
connection = sqlite3.connect(sys.argv[1], timeout=10)
connection.execute("PRAGMA foreign_keys = ON")
host_id = connection.execute("SELECT id FROM users WHERE role = 'host'").fetchone()[0]
connection.execute(
    "INSERT INTO metadata_corrections (track_id, user_id, field, value_key, operation, source, raw_value, normalized_value, display_value, idempotency_key) VALUES (?, ?, 'album_title', '', 'set', 'repair-artwork-browser-test', ?, ?, ?, ?)",
    (int(sys.argv[2]), host_id, sys.argv[3], sys.argv[3], sys.argv[3], sys.argv[4]),
)
connection.commit()
`;
  await run(PYTHON, ["-c", program, databasePath, String(trackId), value, idempotencyKey]);
}

let crcTable;
function crc32(bytes) {
  if (!crcTable) {
    crcTable = Array.from({ length: 256 }, (_, value) => {
      let crc = value;
      for (let bit = 0; bit < 8; bit += 1) {
        crc = (crc & 1) ? (0xedb88320 ^ (crc >>> 1)) : (crc >>> 1);
      }
      return crc >>> 0;
    });
  }
  let crc = 0xffffffff;
  for (const byte of bytes) {
    crc = crcTable[(crc ^ byte) & 0xff] ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function pngChunk(type, data) {
  const name = Buffer.from(type, "ascii");
  const length = Buffer.alloc(4);
  length.writeUInt32BE(data.length);
  const checksum = Buffer.alloc(4);
  checksum.writeUInt32BE(crc32(Buffer.concat([name, data])));
  return Buffer.concat([length, name, data, checksum]);
}

function makePng(width, height, pixels) {
  assert.equal(pixels.length, width * height);
  const ihdr = Buffer.alloc(13);
  ihdr.writeUInt32BE(width, 0);
  ihdr.writeUInt32BE(height, 4);
  ihdr[8] = 8; // bit depth
  ihdr[9] = 6; // RGBA
  const raw = Buffer.alloc(height * (1 + width * 4));
  for (let y = 0; y < height; y += 1) {
    raw[y * (1 + width * 4)] = 0; // filter: None
  }
  pixels.forEach((pixel, index) => {
    const x = index % width;
    const y = Math.floor(index / width);
    const offset = y * (1 + width * 4) + 1 + x * 4;
    Buffer.from(pixel).copy(raw, offset);
  });
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    pngChunk("IHDR", ihdr),
    pngChunk("IDAT", deflateSync(raw, { level: 9 })),
    pngChunk("IEND", Buffer.alloc(0)),
  ]);
}

async function writeFixture(destination, bytes) {
  await mkdir(path.dirname(destination), { recursive: true });
  await writeFile(destination, bytes);
}

async function makeAudio(destination, options) {
  const {
    title,
    artist,
    album,
    trackNumber = 1,
    seconds = 1,
    picture = null,
  } = options;
  await mkdir(path.dirname(destination), { recursive: true });
  const mp3 = destination.endsWith(".mp3");
  const args = [
    "-v", "error", "-y",
    "-stream_loop", "15", "-i", FIXTURE,
    ...(picture ? ["-i", picture] : []),
    "-t", String(seconds),
    "-map", "0:a:0",
    ...(picture ? ["-map", "1:v:0"] : []),
    "-map_metadata", "-1",
    "-c:a", mp3 ? "libmp3lame" : "flac",
    ...(picture ? [
      "-c:v", "copy",
      "-disposition:v:0", "attached_pic",
      "-metadata:s:v:0", "title=Album cover",
      "-metadata:s:v:0", "comment=Cover (front)",
    ] : []),
    "-metadata", `title=${title}`,
    "-metadata", `artist=${artist}`,
    "-metadata", `album=${album}`,
    "-metadata", `album_artist=${artist}`,
    "-metadata", `track=${trackNumber}`,
    "-metadata", "genre=Rock",
    ...(mp3 ? ["-id3v2_version", "3"] : []),
    destination,
  ];
  await run(FFMPEG, args);
}

function flacPictureData(bytes) {
  assert.equal(bytes.toString("ascii", 0, 4), "fLaC", "fixture is not FLAC");
  let offset = 4;
  while (offset + 4 <= bytes.length) {
    const type = bytes[offset] & 0x7f;
    const length = bytes.readUIntBE(offset + 1, 3);
    const start = offset + 4;
    const end = start + length;
    assert.ok(end <= bytes.length, "truncated FLAC metadata block");
    if (type === 6) {
      let cursor = start + 4; // picture type
      const mimeLength = bytes.readUInt32BE(cursor);
      cursor += 4 + mimeLength;
      const descriptionLength = bytes.readUInt32BE(cursor);
      cursor += 4 + descriptionLength + 16; // description, dimensions, depth, colors
      const dataLength = bytes.readUInt32BE(cursor);
      cursor += 4;
      assert.ok(cursor + dataLength <= end, "truncated FLAC picture");
      return bytes.subarray(cursor, cursor + dataLength);
    }
    offset = end;
  }
  throw new Error("FLAC fixture has no embedded picture");
}

function syncsafeSize(bytes, offset) {
  return (bytes[offset] << 21) | (bytes[offset + 1] << 14) |
    (bytes[offset + 2] << 7) | bytes[offset + 3];
}

function writeSyncsafeSize(bytes, offset, value) {
  bytes[offset] = (value >>> 21) & 0x7f;
  bytes[offset + 1] = (value >>> 14) & 0x7f;
  bytes[offset + 2] = (value >>> 7) & 0x7f;
  bytes[offset + 3] = value & 0x7f;
}

function apicDataOffset(body) {
  let cursor = 1; // text encoding
  const mimeEnd = body.indexOf(0, cursor);
  assert.ok(mimeEnd >= 0, "unterminated APIC MIME");
  cursor = mimeEnd + 1 + 1; // MIME terminator and picture type
  const encoding = body[0];
  if (encoding === 1 || encoding === 2) {
    const descriptionStart = cursor;
    while (cursor + 1 < body.length) {
      if (body[cursor] === 0 && body[cursor + 1] === 0 &&
          (cursor - descriptionStart) % 2 === 0) {
        return cursor + 2;
      }
      cursor += 2;
    }
  } else {
    const descriptionEnd = body.indexOf(0, cursor);
    if (descriptionEnd >= 0) return descriptionEnd + 1;
  }
  throw new Error("unterminated APIC description");
}

function findApic(bytes) {
  assert.equal(bytes.toString("ascii", 0, 3), "ID3", "fixture has no ID3 tag");
  const major = bytes[3];
  assert.ok(major === 3 || major === 4, `unsupported ID3 version ${major}`);
  const tagEnd = 10 + syncsafeSize(bytes, 6);
  assert.ok(tagEnd <= bytes.length, "truncated ID3 tag");
  let offset = 10;
  while (offset + 10 <= tagEnd) {
    const id = bytes.toString("ascii", offset, offset + 4);
    if (!/^[A-Z0-9]{4}$/.test(id)) break;
    const size = major === 4 ? syncsafeSize(bytes, offset + 4) : bytes.readUInt32BE(offset + 4);
    const bodyStart = offset + 10;
    const frameEnd = bodyStart + size;
    assert.ok(frameEnd <= tagEnd, `truncated ${id} frame`);
    if (id === "APIC") {
      const body = bytes.subarray(bodyStart, frameEnd);
      const dataOffset = apicDataOffset(body);
      return { major, tagEnd, offset, frameEnd, body, dataOffset, data: body.subarray(dataOffset) };
    }
    offset = frameEnd;
  }
  throw new Error("MP3 fixture has no APIC picture");
}

async function readApicData(filename) {
  return findApic(await readFile(filename)).data;
}

async function mutateApic(filename, mode) {
  const original = await readFile(filename);
  const picture = findApic(original);
  let data;
  if (mode === "malformed") {
    data = Buffer.alloc(picture.data.length, 0x20);
    data.write('<svg xmlns="http://www.w3.org/2000/svg">not raster</svg>', 0, "ascii");
  } else if (mode === "oversize") {
    assert.ok(picture.data.length <= MAX_ARTWORK_BYTES);
    data = Buffer.concat([
      picture.data,
      Buffer.alloc(MAX_ARTWORK_BYTES + 1 - picture.data.length),
    ]);
  } else {
    throw new Error(`unknown APIC mutation ${mode}`);
  }
  const body = Buffer.concat([picture.body.subarray(0, picture.dataOffset), data]);
  const header = Buffer.from(original.subarray(picture.offset, picture.offset + 10));
  if (picture.major === 4) writeSyncsafeSize(header, 4, body.length);
  else header.writeUInt32BE(body.length, 4);
  const frames = Buffer.concat([
    original.subarray(10, picture.offset),
    header,
    body,
    original.subarray(picture.frameEnd, picture.tagEnd),
  ]);
  const tagHeader = Buffer.from(original.subarray(0, 10));
  writeSyncsafeSize(tagHeader, 6, frames.length);
  await writeFile(filename, Buffer.concat([tagHeader, frames, original.subarray(picture.tagEnd)]));
  const verified = await readApicData(filename);
  assert.deepEqual(verified, data, "APIC fixture mutation did not preserve exact bytes");
}

function artworkHeaders(response, body, contentType, label) {
  assert.equal(response.headers.get("content-type"), contentType, label);
  assert.equal(Number(response.headers.get("content-length")), body.length, label);
  assert.equal(response.headers.get("cache-control"), "private, no-cache", label);
  assert.equal(response.headers.get("x-content-type-options"), "nosniff", label);
  assert.equal(
    response.headers.get("content-security-policy"),
    "default-src 'none'; sandbox",
    label,
  );
}

async function fetchArtwork(pathname) {
  const response = await fetch(`${baseUrl}${pathname}`, { signal: AbortSignal.timeout(30000) });
  const body = Buffer.from(await response.arrayBuffer());
  return { response, body };
}

async function assertRasterResponse(pathname, expected, contentType) {
  const { response, body } = await fetchArtwork(pathname);
  const label = `${pathname}: ${response.status} ${body.subarray(0, 80).toString()}`;
  assert.equal(response.status, 200, label);
  artworkHeaders(response, body, contentType, label);
  assert.deepEqual(body, expected, label);
}

async function assertRasterEveryEndpoint(ids, expected, contentType, label) {
  for (const [kind, id] of [
    ["tracks", ids.trackId],
    ["albums", ids.albumId],
    ["artists", ids.artistId],
  ]) {
    await assertRasterResponse(`/${kind}/${id}/artwork`, expected, contentType);
  }
  console.log(`artwork HTTP: ${label} passed through Track/Album/Artist`);
}

async function assertFallbackEveryEndpoint(ids, label) {
  for (const [kind, id] of [
    ["tracks", ids.trackId],
    ["albums", ids.albumId],
    ["artists", ids.artistId],
  ]) {
    const pathname = `/${kind}/${id}/artwork`;
    const { response, body } = await fetchArtwork(pathname);
    assert.equal(response.status, 200, `${label} ${pathname}`);
    artworkHeaders(response, body, SVG_MIME, `${label} ${pathname}`);
    assert.match(body.toString(), /^<svg\b/, `${label} ${pathname} did not fall back to inline SVG`);
  }
  console.log(`artwork HTTP: ${label} fallback passed through Track/Album/Artist`);
}

function assertReplacementBeforeStatus(events, trackId, label) {
  const statusIndex = events.findIndex((event) =>
    event.kind === "status" && event.state === "loading" && event.trackId === trackId);
  assert.ok(statusIndex > 0, `${label}: no initial loading status after replacement: ${JSON.stringify(events)}`);
  const before = events.slice(0, statusIndex);
  assert.equal(before.filter((event) => event.kind === "replace").length, 1,
    `${label}: expected exactly one replacement before status: ${JSON.stringify(events)}`);
  assert.equal(before.at(-1)?.kind, "replace",
    `${label}: replacement was not the last thumbnail operation before status`);
}

async function imageState(trackId) {
  return execute(`
    const image = document.querySelector("#player-thumbnail img[data-artwork]");
    if (!image) return null;
    return {
      currentSrc: image.currentSrc,
      complete: image.complete,
      hidden: image.hidden,
      naturalWidth: image.naturalWidth,
      naturalHeight: image.naturalHeight,
      imageCount: document.querySelectorAll("#player-thumbnail img[data-artwork]").length,
      svgCount: document.querySelectorAll("#player-thumbnail svg").length,
      svgText: document.querySelector("#player-thumbnail svg text")?.textContent || ""
    };
  `);
}

async function waitForDecodedArtwork(trackId, width, height) {
  await waitForScript(`
    const image = document.querySelector("#player-thumbnail img[data-artwork]");
    if (!image || !image.complete || image.hidden) return false;
    const url = new URL(image.currentSrc, location.origin);
    return url.pathname === "/tracks/${trackId}/artwork" &&
      image.naturalWidth === ${width} && image.naturalHeight === ${height};
  `, `decoded Track ${trackId} artwork`, 15000);
  const state = await imageState(trackId);
  assert.ok(state, `Track ${trackId} image missing`);
  const url = new URL(state.currentSrc);
  assert.equal(url.origin, baseUrl);
  assert.equal(url.pathname, `/tracks/${trackId}/artwork`);
  assert.equal(state.naturalWidth, width);
  assert.equal(state.naturalHeight, height);
  assert.equal(state.hidden, false);
  assert.equal(state.imageCount, 1);
  assert.equal(state.svgCount, 1, "inline placeholder must remain beneath decoded artwork");
  return state;
}

watchdog = setTimeout(() => {
  console.error("repair-artwork-browser-test exceeded nine minutes; cleaning up");
  if (appLog) console.error(`App output:\n${appLog}`);
  if (driverLog) console.error(`Geckodriver output:\n${driverLog}`);
  cleanup().finally(() => process.exit(1));
}, WATCHDOG_MS);

try {
  await Promise.all([access(BIN), access(FIXTURE)]);
  await mkdir("/tmp/opencode", { recursive: true });
  tempDir = await mkdtemp(path.join("/tmp/opencode", "repair-artwork-"));
  musicDir = path.join(tempDir, "music");
  dataDir = path.join(tempDir, "data");
  databasePath = path.join(dataDir, "app.db");
  const fixtureDir = path.join(tempDir, "fixtures");
  const outsideDir = path.join(tempDir, "outside");
  await Promise.all([
    mkdir(musicDir, { recursive: true }),
    mkdir(dataDir, { recursive: true }),
    mkdir(fixtureDir, { recursive: true }),
    mkdir(outsideDir, { recursive: true }),
  ]);

  const browserPngA = makePng(2, 1, [
    [0xff, 0x00, 0x00, 0xff], [0x00, 0xff, 0x00, 0xff],
  ]);
  const browserPngB = makePng(1, 2, [
    [0x00, 0x00, 0xff, 0xff], [0xff, 0xff, 0x00, 0xff],
  ]);
  const embeddedPng = makePng(3, 1, [
    [0x10, 0x20, 0x30, 0xff], [0x40, 0x50, 0x60, 0xff], [0x70, 0x80, 0x90, 0xff],
  ]);
  const decoyPng = makePng(1, 1, [[0xff, 0x00, 0xff, 0xff]]);
  const magicGif = Buffer.from("R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7", "base64");
  const browserAPicture = path.join(fixtureDir, "browser-a.png");
  const browserBPicture = path.join(fixtureDir, "browser-b.png");
  const embeddedPicture = path.join(fixtureDir, "embedded.png");
  await Promise.all([
    writeFixture(browserAPicture, browserPngA),
    writeFixture(browserBPicture, browserPngB),
    writeFixture(embeddedPicture, embeddedPng),
  ]);

  // Only these two files exist for the initial scan. A has real sidecar art;
  // B has real embedded art in another directory, so the sidecar cannot mask it.
  const browserA = path.join(musicDir, "browser/sidecar/one.flac");
  const browserB = path.join(musicDir, "browser/embedded/two.flac");
  await makeAudio(browserA, {
    title: "Artwork Browser One",
    artist: "Artwork Browser Artist",
    album: "Artwork Browser Album",
    trackNumber: 1,
    seconds: 8,
  });
  await writeFixture(path.join(path.dirname(browserA), "cover.png"), browserPngA);
  await makeAudio(browserB, {
    title: "Artwork Browser Two",
    artist: "Artwork Browser Artist",
    album: "Artwork Browser Album",
    trackNumber: 2,
    seconds: 8,
    picture: browserBPicture,
  });
  assert.deepEqual(flacPictureData(await readFile(browserB)), browserPngB,
    "ffmpeg did not preserve the browser embedded PNG bytes");

  const appPort = await freePort();
  assert.notEqual(appPort, 8888);
  baseUrl = `http://127.0.0.1:${appPort}`;
  appProcess = launch(BIN, [], {
    DATA_DIR: dataDir,
    MUSIC_DIR: musicDir,
    PORT: String(appPort),
    EXPECTED_AUTHORITIES: `127.0.0.1:${appPort}`,
    SCAN_EVENT_DEBOUNCE_MS: "600000",
    SCAN_RECONCILE_INTERVAL_SECS: "3600",
    RUST_LOG: "error",
  });
  appProcess.stderr.on("data", (chunk) => { appLog += chunk; });
  await waitForHttp(`${baseUrl}/healthz`, (response) => response.status === 200, "app readiness");
  await waitForHttp(
    `${baseUrl}/library/fragment`,
    (response, body) => response.status === 200 && body.includes('data-scan-state="completed"'),
    "initial two-Track Library scan",
    30000,
  );
  await waitForHttp(
    `${baseUrl}/api/up-next/status`,
    (response, body) => response.status === 200 && JSON.parse(body).state === "completed",
    "initial prepared Up Next completion",
    30000,
  );

  const browserRows = await queryDatabase(
    `SELECT t.id, t.album_id, a.album_artist_id, mf.path
     FROM tracks t
     JOIN albums a ON a.id = t.album_id
     JOIN media_files mf ON mf.id = t.preferred_media_file_id AND mf.track_id = t.id
     WHERE mf.path IN (?, ?) ORDER BY t.track_number`,
    ["browser/sidecar/one.flac", "browser/embedded/two.flac"],
  );
  assert.equal(browserRows.length, 2, JSON.stringify(browserRows));
  const browserIds = new Map(browserRows.map((row) => [row[3], {
    trackId: Number(row[0]), albumId: Number(row[1]), artistId: Number(row[2]),
  }]));
  const browserAIds = browserIds.get("browser/sidecar/one.flac");
  const browserBIds = browserIds.get("browser/embedded/two.flac");
  assert.ok(browserAIds && browserBIds);
  assert.equal(browserAIds.albumId, browserBIds.albumId);
  assert.equal(browserAIds.artistId, browserBIds.artistId);
  const browserAlbumPath = `/albums/${browserAIds.albumId}`;

  // Generate all attack/fallback fixtures only after the initial scan. The long
  // watcher debounce prevents these direct-DB cases from being reconciled away.
  const sidecarAudio = path.join(musicDir, "http/sidecar/song.flac");
  await makeAudio(sidecarAudio, { title: "Sidecar", artist: "Sidecar Artist", album: "Sidecar Album" });
  await writeFixture(path.join(path.dirname(sidecarAudio), "cover.jpg"), magicGif);

  const embeddedAudio = path.join(musicDir, "http/embedded/song.flac");
  await makeAudio(embeddedAudio, {
    title: "Embedded", artist: "Embedded Artist", album: "Embedded Album", picture: embeddedPicture,
  });
  assert.deepEqual(flacPictureData(await readFile(embeddedAudio)), embeddedPng,
    "ffmpeg did not preserve the HTTP embedded PNG bytes");

  const malformedSidecarAudio = path.join(musicDir, "http/malformed-sidecar/song.flac");
  await makeAudio(malformedSidecarAudio, {
    title: "Malformed Sidecar", artist: "Malformed Artist", album: "Malformed Album",
  });
  await writeFixture(
    path.join(path.dirname(malformedSidecarAudio), "cover.png"),
    Buffer.from('<svg xmlns="http://www.w3.org/2000/svg"><script>not raster</script></svg>'),
  );

  const malformedSource = path.join(fixtureDir, "malformed-source.png");
  await writeFixture(malformedSource, embeddedPng);
  const malformedEmbeddedAudio = path.join(musicDir, "http/malformed-embedded/song.mp3");
  await makeAudio(malformedEmbeddedAudio, {
    title: "Malformed Embedded", artist: "Malformed Artist", album: "Malformed Album", picture: malformedSource,
  });
  assert.deepEqual(await readApicData(malformedEmbeddedAudio), embeddedPng);
  await mutateApic(malformedEmbeddedAudio, "malformed");

  const oversizedSidecarAudio = path.join(musicDir, "http/oversized-sidecar/song.flac");
  await makeAudio(oversizedSidecarAudio, {
    title: "Oversized Sidecar", artist: "Oversized Artist", album: "Oversized Album",
  });
  const oversizedSidecar = path.join(path.dirname(oversizedSidecarAudio), "cover.png");
  await writeFixture(oversizedSidecar, browserPngA);
  await truncate(oversizedSidecar, MAX_ARTWORK_BYTES + 1);
  assert.equal((await stat(oversizedSidecar)).size, MAX_ARTWORK_BYTES + 1);

  const oversizedSource = path.join(fixtureDir, "oversized-source.png");
  await writeFixture(oversizedSource, embeddedPng);
  const oversizedEmbeddedAudio = path.join(musicDir, "http/oversized-embedded/song.mp3");
  await makeAudio(oversizedEmbeddedAudio, {
    title: "Oversized Embedded", artist: "Oversized Artist", album: "Oversized Album", picture: oversizedSource,
  });
  assert.deepEqual(await readApicData(oversizedEmbeddedAudio), embeddedPng);
  await mutateApic(oversizedEmbeddedAudio, "oversize");
  assert.equal((await readApicData(oversizedEmbeddedAudio)).length, MAX_ARTWORK_BYTES + 1);

  const fallbackAudio = path.join(musicDir, "http/fallback/song.flac");
  await makeAudio(fallbackAudio, { title: "Fallback", artist: "Fallback Artist", album: "Fallback Album" });
  const browserErrorAudio = path.join(musicDir, "browser-error/song.flac");
  await makeAudio(browserErrorAudio, {
    title: "Corrected Error Track",
    artist: "Corrected Error Artist",
    album: "Raw Scanner Album",
    seconds: 8,
  });

  const outsideAudio = path.join(outsideDir, "outside.flac");
  await makeAudio(outsideAudio, { title: "Outside", artist: "Outside Artist", album: "Outside Album" });
  const outsideCover = path.join(outsideDir, "outside-cover.png");
  await writeFixture(outsideCover, decoyPng);

  const outsideAudioLink = path.join(musicDir, "attacks/outside-audio/song.flac");
  await mkdir(path.dirname(outsideAudioLink), { recursive: true });
  await symlink(outsideAudio, outsideAudioLink, "file");
  await writeFixture(path.join(path.dirname(outsideAudioLink), "cover.png"), decoyPng);

  const outsideSidecarAudio = path.join(musicDir, "attacks/outside-sidecar/song.flac");
  await makeAudio(outsideSidecarAudio, {
    title: "Outside Sidecar", artist: "Outside Artist", album: "Outside Album",
  });
  await symlink(outsideCover, path.join(path.dirname(outsideSidecarAudio), "cover.png"), "file");

  const parentTarget = path.join(outsideDir, "parent");
  await makeAudio(path.join(parentTarget, "song.flac"), {
    title: "Parent Link", artist: "Outside Artist", album: "Outside Album",
  });
  await writeFixture(path.join(parentTarget, "cover.png"), decoyPng);
  await mkdir(path.join(musicDir, "attacks"), { recursive: true });
  await symlink(parentTarget, path.join(musicDir, "attacks/parent-link"), "dir");

  const ids = await seedCases([
    { key: "sidecar", path: "http/sidecar/song.flac", title: "Sidecar Track" },
    { key: "embedded", path: "http/embedded/song.flac", title: "Embedded Track" },
    { key: "malformedSidecar", path: "http/malformed-sidecar/song.flac", title: "Malformed Sidecar Track" },
    { key: "malformedEmbedded", path: "http/malformed-embedded/song.mp3", title: "Malformed Embedded Track" },
    { key: "oversizedSidecar", path: "http/oversized-sidecar/song.flac", title: "Oversized Sidecar Track" },
    { key: "oversizedEmbedded", path: "http/oversized-embedded/song.mp3", title: "Oversized Embedded Track" },
    { key: "fallback", path: "http/fallback/song.flac", title: "Fallback Track" },
    { key: "browserError", path: "browser-error/song.flac", title: "Corrected Error Track" },
    { key: "outsideAudio", path: "attacks/outside-audio/song.flac", title: "Outside Audio Track" },
    { key: "outsideSidecar", path: "attacks/outside-sidecar/song.flac", title: "Outside Sidecar Track" },
    { key: "parentSymlink", path: "attacks/parent-link/song.flac", title: "Parent Symlink Track" },
    { key: "parentPath", path: "../outside/parent/song.flac", title: "Parent Path Track" },
    { key: "absolutePath", path: outsideAudio, title: "Absolute Path Track" },
  ]);

  const displayOnlyAlbum = "Display Only Album";
  const longCorrectedAlbum = "Z".repeat(4096);
  await seedAlbumCorrection(ids.sidecar.trackId, displayOnlyAlbum, "repair-sidecar-display-v1");
  await seedAlbumCorrection(ids.browserError.trackId, longCorrectedAlbum, "repair-browser-error-v1");
  await writeFixture(path.join(musicDir, displayOnlyAlbum, "cover.png"), decoyPng);

  // A .jpg sidecar containing GIF bytes proves magic-byte MIME, not extension
  // MIME. Exact bytes and all response headers are checked on every endpoint.
  await assertRasterEveryEndpoint(ids.sidecar, magicGif, "image/gif", "real sidecar + magic MIME");
  await assertRasterEveryEndpoint(ids.embedded, embeddedPng, "image/png", "real embedded picture");

  for (const [key, label] of [
    ["malformedSidecar", "malformed/active-content sidecar"],
    ["malformedEmbedded", "malformed embedded picture"],
    ["oversizedSidecar", "16 MiB + 1 sidecar"],
    ["oversizedEmbedded", "16 MiB + 1 embedded picture"],
    ["outsideAudio", "outside audio symlink"],
    ["outsideSidecar", "outside sidecar symlink"],
    ["parentSymlink", "parent-directory symlink"],
    ["parentPath", "parent path component"],
    ["absolutePath", "absolute path component"],
  ]) {
    await assertFallbackEveryEndpoint(ids[key], label);
  }

  for (const [length, expectedStatus] of [[512, 200], [0, 400], [513, 400], [4096, 400]]) {
    const hint = "X".repeat(length);
    const pathname = `/tracks/${ids.fallback.trackId}/artwork?placeholder=${encodeURIComponent(hint)}`;
    const { response, body } = await fetchArtwork(pathname);
    assert.equal(response.status, expectedStatus, `placeholder length ${length}: ${body.toString().slice(0, 200)}`);
    if (expectedStatus === 200) {
      artworkHeaders(response, body, SVG_MIME, `placeholder length ${length}`);
      assert.match(body.toString(), /^<svg\b/);
    } else {
      assert.match(body.toString(), /invalid artwork placeholder/);
    }
  }
  await assertRasterResponse(
    `/tracks/${ids.sidecar.trackId}/artwork?placeholder=${encodeURIComponent("X".repeat(4096))}`,
    magicGif,
    "image/gif",
  );
  await assertRasterResponse(
    `/tracks/${ids.sidecar.trackId}/artwork?placeholder=${encodeURIComponent(displayOnlyAlbum)}`,
    magicGif,
    "image/gif",
  );
  assert.notDeepEqual(magicGif, decoyPng, "display-title decoy must be distinguishable");
  console.log("artwork HTTP: 512/0/513/4096 hints, long-hint raster, and display-title resolution passed");

  driverPort = await freePort();
  assert.notEqual(driverPort, 8888);
  assert.notEqual(driverPort, appPort);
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
  await driver("POST", `/session/${sessionId}/window/rect`, { width: 1280, height: 800 });
  await navigate(browserAlbumPath);
  await waitForScript(
    `return document.querySelectorAll(".album [data-play-track]").length === 2;`,
    "browser Album Tracks",
  );
  const domTrackIds = await execute(`
    return Array.from(document.querySelectorAll(".album [data-play-track]"))
      .map((button) => Number(button.getAttribute("data-track-id")));
  `);
  assert.deepEqual(domTrackIds, [browserAIds.trackId, browserBIds.trackId]);
  await execute(`
    document.getElementById("player-audio").playbackRate = 0.25;
    document.getElementById("player-audio-prebuffer").playbackRate = 0.25;
    const player = document.getElementById("player");
    const thumbnail = document.getElementById("player-thumbnail");
    const probe = window.__artworkProbe = { events: [], sequence: 0 };
    const descriptor = Object.getOwnPropertyDescriptor(Element.prototype, "innerHTML");
    Object.defineProperty(thumbnail, "innerHTML", {
      configurable: true,
      enumerable: descriptor.enumerable,
      get() { return descriptor.get.call(this); },
      set(value) {
        probe.events.push({
          kind: "replace",
          sequence: ++probe.sequence,
          state: player.getAttribute("data-playback-state"),
          htmlLength: String(value).length
        });
        return descriptor.set.call(this, value);
      }
    });
    player.addEventListener("player:statuschange", function (event) {
      probe.events.push({
        kind: "status",
        sequence: ++probe.sequence,
        state: event.detail.state,
        trackId: Number(event.detail.track && event.detail.track.id)
      });
    });
    return true;
  `);

  const browserASelector = `.album [data-play-track][data-track-id="${browserAIds.trackId}"]`;
  await click(browserASelector);
  const initialEvents = await execute(`return window.__artworkProbe.events;`);
  assertReplacementBeforeStatus(initialEvents, browserAIds.trackId, "initial Track load");
  assert.equal(initialEvents.filter((event) => event.kind === "replace").length, 1,
    "initial load replaced the thumbnail more than once");
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-playback-state") === "playing";`,
    "initial Track playback",
    15000,
  );
  await waitForDecodedArtwork(browserAIds.trackId, 2, 1);
  assert.equal(
    await execute(`return document.getElementById("player").getAttribute("data-queue-track-ids");`),
    `${browserAIds.trackId},${browserBIds.trackId}`,
  );
  await click("#player-toggle");
  await waitForScript(
    `return document.getElementById("player-audio").paused && document.getElementById("player").getAttribute("data-playback-state") === "paused";`,
    "initial Track pause",
  );

  // Targeted compact clearance with decoded art and a real upcoming Track.
  // Generic responsive coverage also exists in browser-smoke-test.py; this
  // checks the artwork/Queue integration and measured Up Next panel specifically.
  await driver("POST", `/session/${sessionId}/window/rect`, { width: 360, height: 640 });
  await waitForScript(`return !document.getElementById("player-expand").hidden;`, "compact Details control");
  await click("#player-expand");
  await waitForScript(
    `return document.getElementById("player").getAttribute("data-expanded") === "true";`,
    "expanded compact Details",
  );
  await click("#player-queue-toggle");
  await waitForScript(`
    const player = document.getElementById("player");
    const measured = parseFloat(document.documentElement.style.getPropertyValue("--player-height"));
    return document.getElementById("player-queue").open && measured + 1 >= player.getBoundingClientRect().height;
  `, "measured compact Up Next panel");
  const compact = await execute(`
    const player = document.getElementById("player");
    const playerRect = player.getBoundingClientRect();
    const panel = document.getElementById("player-queue").querySelector(".player-queue-panel");
    const panelRect = panel.getBoundingClientRect();
    const items = Array.from(document.querySelectorAll("#player-queue-list li"));
    const lastRect = items.at(-1).getBoundingClientRect();
    const thumbnailRect = document.getElementById("player-thumbnail").getBoundingClientRect();
    panel.scrollTop = panel.scrollHeight;
    const scrolledLastRect = items.at(-1).getBoundingClientRect();
    return {
      viewport: window.innerWidth,
      viewportHeight: window.innerHeight,
      documentWidth: document.documentElement.scrollWidth,
      playerClientWidth: player.clientWidth,
      playerScrollWidth: player.scrollWidth,
      playerTop: playerRect.top,
      playerBottom: playerRect.bottom,
      playerHeight: playerRect.height,
      measured: parseFloat(document.documentElement.style.getPropertyValue("--player-height")),
      mainPadding: parseFloat(getComputedStyle(document.getElementById("content")).paddingBottom),
      sidebarPadding: parseFloat(getComputedStyle(document.getElementById("sidebar")).paddingBottom),
      panelHeight: panelRect.height,
      panelLeft: panelRect.left,
      panelRight: panelRect.right,
      panelBottom: panelRect.bottom,
      playerLeft: playerRect.left,
      playerRight: playerRect.right,
      itemCount: items.length,
      lastBottom: lastRect.bottom,
      scrolledLastBottom: scrolledLastRect.bottom,
      panelTop: panelRect.top,
      thumbnailWidth: thumbnailRect.width,
      naturalWidth: document.querySelector("#player-thumbnail img").naturalWidth
    };
  `);
  console.log(`artwork compact layout: ${JSON.stringify(compact)}`);
  assert.ok(compact.documentWidth <= compact.viewport + 1, JSON.stringify(compact));
  assert.ok(compact.playerScrollWidth <= compact.playerClientWidth + 1, JSON.stringify(compact));
  assert.ok(compact.playerTop >= -1 && compact.playerBottom <= compact.viewportHeight + 1, JSON.stringify(compact));
  assert.ok(compact.measured + 1 >= compact.playerHeight, JSON.stringify(compact));
  assert.ok(compact.mainPadding + 1 >= compact.playerHeight, JSON.stringify(compact));
  assert.ok(compact.sidebarPadding + 1 >= compact.playerHeight, JSON.stringify(compact));
  assert.ok(compact.panelHeight > 0 && compact.itemCount === 1, JSON.stringify(compact));
  assert.ok(compact.panelLeft >= compact.playerLeft - 1 && compact.panelRight <= compact.playerRight + 1 &&
    compact.panelBottom <= compact.playerBottom + 1, JSON.stringify(compact));
  assert.ok(compact.scrolledLastBottom <= compact.panelBottom + 1 &&
    compact.scrolledLastBottom >= compact.panelTop - 1, JSON.stringify(compact));
  assert.ok(compact.thumbnailWidth > 0 && compact.naturalWidth === 2, JSON.stringify(compact));
  await click("#player-queue-toggle");
  await click("#player-expand");
  await driver("POST", `/session/${sessionId}/window/rect`, { width: 1280, height: 800 });
  await waitForScript(
    `return !document.getElementById("player-queue").open && document.getElementById("player").getAttribute("data-expanded") === "false";`,
    "collapsed compact Details",
  );

  const queueEventMarker = await execute(`return window.__artworkProbe.events.length;`);
  await click("#player-skip");
  const queueEvents = await execute(`return window.__artworkProbe.events.slice(${queueEventMarker});`);
  assertReplacementBeforeStatus(queueEvents, browserBIds.trackId, "subsequent Queue load");
  await waitForScript(`
    return document.getElementById("player").getAttribute("data-queue-index") === "1" &&
      document.getElementById("player").getAttribute("data-playback-state") === "playing";
  `, "subsequent Queue Track playback", 15000);
  await waitForDecodedArtwork(browserBIds.trackId, 1, 2);
  await click("#player-toggle");
  await waitForScript(`return document.getElementById("player-audio").paused;`, "Queue Track pause");
  const allProbeEvents = await execute(`return window.__artworkProbe.events;`);
  assert.equal(allProbeEvents.filter((event) => event.kind === "replace").length, 2,
    "initial and subsequent Queue loads must each replace the thumbnail exactly once");
  console.log("browser: decoded currentSrc/naturalWidth and initial/subsequent thumbnail event ordering passed");

  // A real corrected 4096-character display Album produces a rejected fallback
  // hint. The delegated image error path must preserve the corrected inline SVG.
  await navigate(`/tracks/${ids.browserError.trackId}`);
  const correctedTrigger = await execute(`
    const button = document.querySelector(".track-detail [data-play-track]");
    return {
      album: button.getAttribute("data-track-album"),
      placeholder: button.getAttribute("data-album-placeholder")
    };
  `);
  assert.equal(correctedTrigger.album, longCorrectedAlbum);
  assert.match(correctedTrigger.placeholder, /^<svg\b/);
  assert.match(correctedTrigger.placeholder, />ZZ<\/text>/);
  await execute(`
    window.__artworkErrorEvents = [];
    document.addEventListener("error", function (event) {
      const image = event.target;
      if (image && image.tagName === "IMG" && image.hasAttribute("data-artwork")) {
        window.__artworkErrorEvents.push({
          currentSrc: image.currentSrc,
          naturalWidth: image.naturalWidth,
          naturalHeight: image.naturalHeight
        });
      }
    }, true);
    return true;
  `);
  await click(".track-detail [data-play-track]");
  await waitForScript(`
    const image = document.querySelector("#player-thumbnail img[data-artwork]");
    return image && image.complete && image.hidden && image.naturalWidth === 0 &&
      window.__artworkErrorEvents.length === 1 &&
      Boolean(document.querySelector("#player-thumbnail svg"));
  `, "real artwork HTTP error and inline fallback", 15000);
  const errorImage = await imageState(ids.browserError.trackId);
  const errorUrl = new URL(errorImage.currentSrc);
  assert.equal(errorUrl.origin, baseUrl);
  assert.equal(errorUrl.pathname, `/tracks/${ids.browserError.trackId}/artwork`);
  assert.equal(errorUrl.searchParams.get("placeholder"), longCorrectedAlbum);
  assert.equal(errorImage.naturalWidth, 0);
  assert.equal(errorImage.naturalHeight, 0);
  assert.equal(errorImage.hidden, true);
  assert.equal(errorImage.imageCount, 1);
  assert.equal(errorImage.svgCount, 1);
  assert.equal(errorImage.svgText, "ZZ", "raw scanner title covered the corrected inline fallback");
  const errorEvents = await execute(`return window.__artworkErrorEvents;`);
  assert.equal(errorEvents.length, 1);
  assert.equal(new URL(errorEvents[0].currentSrc).pathname, `/tracks/${ids.browserError.trackId}/artwork`);
  assert.equal(errorEvents[0].naturalWidth, 0);
  const outbound = await execute(`
    return performance.getEntriesByType("resource").map((entry) => entry.name)
      .filter((url) => new URL(url).origin !== location.origin);
  `);
  assert.deepEqual(outbound, [], "artwork caused an outbound request");
  console.log("browser: real image error fallback, corrected inline SVG, and compact player/Up Next clearance passed");

  console.log(
    "Repair artwork verification passed: real sidecar/embedded Track/Album/Artist bytes; magic MIME and headers; malformed/oversized and path/symlink fallback; placeholder bounds; decoded Firefox images; exact thumbnail event ordering; compact Up Next clearance.",
  );
} catch (error) {
  console.error(error.stack || error);
  if (appLog) console.error(`App output:\n${appLog}`);
  if (driverLog) console.error(`Geckodriver output:\n${driverLog}`);
  process.exitCode = 1;
} finally {
  clearTimeout(watchdog);
  await cleanup();
}
