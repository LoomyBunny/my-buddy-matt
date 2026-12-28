import assert from "node:assert/strict";

export function mediaFileCounts(html, state) {
  assert.ok(["indexed", "discovered"].includes(state));
  const pattern = new RegExp(`(\\d[\\d,]*) Media Files ${state}\\b`, "g");
  return Array.from(html.matchAll(pattern), (match) => Number(match[1].replaceAll(",", "")));
}

export function validatePrepared(prepared, anchorId, status) {
  assert.equal(prepared.status, "ready", JSON.stringify(prepared).slice(0, 500));
  assert.equal(Number(prepared.anchor_track_id), anchorId);
  assert.ok(Array.isArray(prepared.candidates) && prepared.candidates.length > 0,
    "scenario requires a nonempty prepared list");
  const ids = prepared.candidates.map((candidate) => Number(candidate.id));
  assert.ok(ids.every((id) => Number.isInteger(id) && id > 0));
  assert.equal(new Set(ids).size, ids.length, "raw prepared candidates contain duplicates");
  assert.equal(ids.includes(anchorId), false, "raw prepared candidates contain their anchor");
  for (const candidate of prepared.candidates) {
    assert.equal(candidate.audio_url, `/tracks/${Number(candidate.id)}/audio`);
  }
  assert.ok(prepared.provenance && prepared.current_provenance, "missing prepared provenance");
  assert.ok(prepared.provenance.prepared_at, "missing prepared_at");
  for (const field of ["scanner_generation", "ranker_version", "ranking_date", "input_revision"]) {
    assert.equal(prepared.provenance[field], prepared.current_provenance[field], `stale ${field}`);
    assert.equal(prepared.provenance[field], status[field], `non-current ${field}`);
  }
  return ids;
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
