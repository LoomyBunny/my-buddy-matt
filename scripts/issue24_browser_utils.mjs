import assert from "node:assert/strict";

export function mediaFileCounts(html, state) {
  assert.ok(["indexed", "discovered"].includes(state));
  const pattern = new RegExp(`(\\d[\\d,]*) Media Files ${state}\\b`, "g");
  return Array.from(html.matchAll(pattern), (match) => Number(match[1].replaceAll(",", "")));
}

export function localUrl(value, base) {
  assert.equal(typeof value, "string");
  assert.ok(value.startsWith("/") && !value.startsWith("//"), `not a single-slash local path: ${value}`);
  assert.equal(value.includes("\\"), false, `backslash in local path: ${value}`);
  assert.equal(/[\u0000-\u001f\u007f]/.test(value), false, `control character in local path: ${value}`);
  const baseUrl = new URL(base);
  const url = new URL(value, baseUrl);
  assert.equal(url.origin, baseUrl.origin, `navigation origin changed: ${value}`);
  assert.equal(url.username, "");
  assert.equal(url.password, "");
  assert.equal(url.search, "", `query is not accepted for this scenario: ${value}`);
  assert.equal(url.hash, "", `fragment is not accepted for this scenario: ${value}`);
  return url.href;
}

export function validatePrepared(prepared, anchorId, status) {
  assert.equal(prepared.status, "ready", JSON.stringify(prepared).slice(0, 500));
  assert.equal(Number(prepared.anchor_track_id), anchorId);
  assert.ok(Array.isArray(prepared.candidates), "prepared candidates must be an array");
  const ids = prepared.candidates.map((candidate) => Number(candidate.id));
  assert.ok(ids.every((id) => Number.isInteger(id) && id > 0));
  assert.equal(new Set(ids).size, ids.length, "raw prepared candidates contain duplicates");
  assert.equal(ids.includes(anchorId), false, "raw prepared candidates contain their anchor");
  for (const candidate of prepared.candidates) {
    assert.equal(candidate.audio_url, `/tracks/${Number(candidate.id)}/audio`);
  }
  assert.ok(prepared.provenance && prepared.current_provenance, "missing prepared provenance");
  assert.ok(prepared.provenance.prepared_at, "missing prepared_at");
  for (const field of ["scanner_generation", "ranker_version", "ranking_date", "input_fingerprint", "input_revision"]) {
    assert.equal(prepared.provenance[field], prepared.current_provenance[field], `stale ${field}`);
    if (Object.hasOwn(status, field)) {
      assert.equal(prepared.provenance[field], status[field], `non-current ${field}`);
    }
  }
  assert.ok(typeof prepared.provenance.input_fingerprint === "string" && prepared.provenance.input_fingerprint.length > 0,
    "missing input_fingerprint");
  return ids;
}

export function validateLargePrepared(prepared, anchorId, status) {
  const ids = validatePrepared(prepared, anchorId, status);
  assert.equal(ids.length, 25, "large prepared list must contain exactly 25 raw candidates");
  return ids;
}

export function assertCandidateAppend(prepared, context) {
  const queue = expectedQueue(prepared, context);
  assert.ok(queue.length > context.length,
    "valid selection did not append a prepared candidate beyond its context");
  return queue;
}

export function expectedQueue(prepared, context) {
  assert.equal(prepared.status, "ready", JSON.stringify(prepared).slice(0, 500));
  const candidateIds = prepared.candidates.map((candidate) => Number(candidate.id));
  assert.equal(new Set(candidateIds).size, candidateIds.length,
    "Queue filtering must not hide duplicate raw candidates");
  const queue = [];
  const seen = new Set();
  for (const id of [...context, ...candidateIds]) {
    if (!seen.has(id)) {
      seen.add(id);
      queue.push(id);
    }
  }
  return queue;
}
