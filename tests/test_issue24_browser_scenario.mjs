import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { access, mkdtemp, readFile, rm, symlink } from "node:fs/promises";
import http from "node:http";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { expectedQueue, mediaFileCounts, validatePrepared } from "../scripts/issue24_browser_utils.mjs";

const ROOT = fileURLToPath(new URL("../", import.meta.url));
const SCRIPT = path.join(ROOT, "scripts/issue-24-browser-scenario.mjs");

async function runScenario(env) {
  const child = spawn(process.execPath, [SCRIPT], {
    env: { ...process.env, ...env },
    stdio: ["ignore", "pipe", "pipe"],
  });
  let stdout = "";
  let stderr = "";
  child.stdout.on("data", (chunk) => { stdout += chunk; });
  child.stderr.on("data", (chunk) => { stderr += chunk; });
  const timer = setTimeout(() => child.kill("SIGKILL"), 20000);
  const [code] = await once(child, "exit");
  clearTimeout(timer);
  return { code, stdout, stderr };
}

async function disposable(t) {
  const directory = await mkdtemp("/tmp/opencode/issue24-node-test-");
  t.after(() => rm(directory, { recursive: true, force: true }));
  return directory;
}

test("large Media File counts accept actual and grouped numbers", () => {
  for (const html of [
    "118478 Media Files indexed; 118478 Media Files discovered",
    "118,478 Media Files indexed; 118,478 Media Files discovered",
  ]) {
    assert.ok(mediaFileCounts(html, "indexed").includes(118478));
    assert.ok(mediaFileCounts(html, "discovered").includes(118478));
  }
  assert.equal(mediaFileCounts("118479 Media Files indexed", "indexed").includes(118478), false);
});

test("prepared validation rejects empty, duplicate, anchor, and stale lists", () => {
  const status = {
    scanner_generation: "generation",
    ranker_version: "local-up-next-v2",
    ranking_date: "2026-12-27",
    input_revision: 4,
  };
  const prepared = {
    status: "ready",
    anchor_track_id: 1,
    candidates: Array.from({ length: 25 }, (_, index) => ({
      id: 100 + index,
      audio_url: `/tracks/${100 + index}/audio`,
    })),
    provenance: { ...status, prepared_at: "2026-12-27T00:00:00.000Z" },
    current_provenance: { ...status, prepared_at: null },
  };
  assert.equal(validatePrepared(prepared, 1, status).length, 25);
  assert.equal(expectedQueue(prepared, [1]).length, 26);

  const empty = structuredClone(prepared);
  empty.candidates = [];
  assert.throws(() => validatePrepared(empty, 1, status), /nonempty/);

  const duplicate = structuredClone(prepared);
  duplicate.candidates[1] = { ...duplicate.candidates[0] };
  assert.throws(() => validatePrepared(duplicate, 1, status), /duplicates/);

  const anchor = structuredClone(prepared);
  anchor.candidates[0] = { id: 1, audio_url: "/tracks/1/audio" };
  assert.throws(() => validatePrepared(anchor, 1, status), /anchor/);

  const stale = structuredClone(prepared);
  stale.current_provenance.scanner_generation = "older";
  assert.throws(() => validatePrepared(stale, 1, status), /stale scanner_generation/);
});

test("scenario refuses live port without creating output", async (t) => {
  const directory = await disposable(t);
  const output = path.join(directory, "output");
  const result = await runScenario({ APP_URL: "http://127.0.0.1:8888", OUTPUT_DIR: output });
  assert.notEqual(result.code, 0);
  assert.match(result.stderr, /port 8888 is forbidden/);
  await assert.rejects(access(output));
});

test("scenario refuses hostname-based loopback ambiguity", async (t) => {
  const directory = await disposable(t);
  const output = path.join(directory, "output");
  const result = await runScenario({ APP_URL: "http://localhost:18080", OUTPUT_DIR: output });
  assert.notEqual(result.code, 0);
  assert.match(result.stderr, /must use http on loopback/);
  await assert.rejects(access(output));
});

test("scenario refuses a symlinked output parent", async (t) => {
  const directory = await disposable(t);
  const link = path.join(directory, "escape");
  await symlink("/tmp", link, "dir");
  const outside = `/tmp/issue24-escape-${path.basename(directory)}`;
  const result = await runScenario({
    APP_URL: "http://127.0.0.1:18080",
    OUTPUT_DIR: path.join(link, path.basename(outside)),
  });
  assert.notEqual(result.code, 0);
  assert.match(result.stderr, /parent must remain inside \/tmp\/opencode/);
  await assert.rejects(access(outside));
});

test("scenario does not follow an app redirect", async (t) => {
  let redirectTargetRequests = 0;
  const target = http.createServer((req, res) => {
    redirectTargetRequests += 1;
    res.writeHead(200);
    res.end("must not be reached");
  });
  target.listen(0, "127.0.0.1");
  await once(target, "listening");
  const source = http.createServer((req, res) => {
    res.writeHead(302, {
      Location: `http://127.0.0.1:${target.address().port}/landed`,
      "Content-Length": "0",
    });
    res.end();
  });
  source.listen(0, "127.0.0.1");
  await once(source, "listening");
  t.after(() => {
    source.close();
    target.close();
  });

  const directory = await disposable(t);
  const output = path.join(directory, "output");
  const result = await runScenario({
    APP_URL: `http://127.0.0.1:${source.address().port}`,
    OUTPUT_DIR: output,
  });
  assert.notEqual(result.code, 0);
  assert.equal(redirectTargetRequests, 0);
  assert.match(result.stderr, /302 !== 200/);
  const evidence = JSON.parse(await readFile(path.join(output, "browser-evidence.json"), "utf8"));
  assert.equal(evidence.status, "FAIL");
});
