import assert from "node:assert/strict";
import fs from "node:fs";
import test from "node:test";
import vm from "node:vm";

const source = fs.readFileSync(new URL("../static/app.js", import.meta.url), "utf8");
const start = source.indexOf("  function retryableStatus");
const end = source.indexOf("  function sampleAccumulator", start);
assert.ok(start >= 0 && end > start, "Candidate save/Full Listen block must be present");
const candidateSource = source.slice(start, end);

function element() {
  return {
    attrs: {},
    hidden: true,
    disabled: false,
    textContent: "",
    setAttribute(name, value) { this.attrs[name] = String(value); },
    getAttribute(name) { return this.attrs[name] ?? null; },
    removeAttribute(name) { delete this.attrs[name]; },
  };
}

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
  return { promise, resolve, reject };
}

async function flush() {
  await new Promise((resolve) => setImmediate(resolve));
  await new Promise((resolve) => setImmediate(resolve));
}

function plain(value) {
  return JSON.parse(JSON.stringify(value));
}

function harness(options = {}) {
  const requests = [];
  const player = element();
  player.dispatched = [];
  player.dispatchEvent = (event) => { player.dispatched.push(event); };
  const mixStatus = element();
  const mixWarning = element();
  const mixWarningText = element();
  const mixRetry = element();
  mixStatus.attrs.role = "status";
  mixWarning.attrs.role = "alert";
  const document = {
    querySelectorAll: () => [],
  };
  const window = {
    setTimeout(handler) {
      if (options.immediateRetries) {
        handler();
        return 0;
      }
      throw new Error("Unexpected automatic retry timer");
    },
  };
  const context = {
    console,
    document,
    window,
    player,
    queueCount: null,
    queueToggle: null,
    queueEmpty: null,
    queueList: null,
    queueSummary: null,
    mixSaveStatus: mixStatus,
    mixSaveWarning: mixWarning,
    mixSaveWarningText: mixWarningText,
    mixSaveRetry: mixRetry,
    syncPlayerHeight() {},
    setPlayerData(name, value) { player.setAttribute(`data-${name}`, value); },
    syncSessionData() {},
    activeSession: null,
    currentTrack: null,
    currentTrackPlayback: null,
    audio: {
      paused: false,
      ended: false,
      error: null,
      readyState: 4,
      duration: 1,
      currentTime: 0.5,
      pauseCalls: 0,
      pause() { this.pauseCalls += 1; this.paused = true; },
    },
    reportedDurationMs: () => 1000,
    qualifyingDurationMs: () => 1000,
    currentPositionMs: () => 500,
    CustomEvent: class CustomEvent {
      constructor(name, options) { this.name = name; this.detail = options.detail; }
    },
    fetch(path, options) {
      const pending = deferred();
      requests.push({ path, options, ...pending });
      return pending.promise;
    },
  };
  vm.createContext(context);
  vm.runInContext(
    "var mixCandidateSaves = Object.create(null);\n" +
      candidateSource +
      "\nthis.api = {" +
      " save: saveCandidateForConfirmedPlayback," +
      " capture: captureFullListen," +
      " retry: typeof retryCandidateMixSave === \"function\" ? retryCandidateMixSave : null," +
      " syncUI: typeof syncCandidateMixUI === \"function\" ? syncCandidateMixUI : null" +
      "};" +
      "\nthis.select = (session, playback, track) => {" +
      " activeSession = session; currentTrackPlayback = playback; currentTrack = track;" +
      "};" +
      "\nthis.state = () => ({ session: activeSession, playback: currentTrackPlayback });",
    context,
  );

  if (context.api.syncUI) {
    context.syncSessionData = context.api.syncUI;
  }

  function session(selection = { kind: "track", id: 1 }, dedicated = true) {
    return {
      id: "session-1",
      selection: { ...selection },
      candidateMixGenerationKey: dedicated ? "generation-1" : null,
      candidateMixSaved: false,
      candidateMixSaveState: dedicated ? "idle" : "not-applicable",
      candidateMixTrackId: null,
      candidateMixSavePromise: null,
      pendingFullListens: [],
      unrecordedFullListenCount: 0,
      fullListenStarted: false,
      startingTrackId: 1,
      startingTrackPlaybackId: "playback-1",
      startedAt: "2026-12-31T00:00:00.000Z",
      queue: [track(1), track(2), track(3)],
      index: 0,
      queueState: "ready",
      upNextState: "disabled",
      refillState: "idle",
      refillRunId: null,
      genreState: "idle",
      genreAnchorTrackId: null,
      active: true,
      generation: 1,
    };
  }

  function playback(id, trackId, generationKey = "generation-1") {
    return {
      id,
      trackId,
      mixGenerationKey: generationKey,
      mixSaveRequested: false,
      listenedMs: 500,
      lastPositionMs: 500,
      reportedDurationMs: 1000,
      fullListenCaptured: false,
      fullListenState: "none",
    };
  }

  function track(id) {
    return {
      id,
      url: `/tracks/${id}/audio`,
      title: `Track ${id}`,
      durationMs: 1000,
      mixGenerationKey: "generation-1",
    };
  }

  function respond(request, status, body) {
    request.resolve({
      ok: status >= 200 && status < 300,
      status,
      json: () => Promise.resolve(body),
    });
  }

  return {
    context,
    requests,
    player,
    mixStatus,
    mixWarning,
    mixWarningText,
    mixRetry,
    session,
    playback,
    track,
    respond,
    select: context.select,
    state: context.state,
    api: context.api,
    fullListens: () => requests.filter((request) => request.path.includes("/full-listen")),
    saves: () => requests.filter((request) => request.path === "/api/mix-candidates/save"),
  };
}

test("starting Track waits for Candidate save, then submits with final Mix selection", async () => {
  const h = harness();
  const session = h.session();
  const playback = h.playback("playback-1", 1);
  h.select(session, playback, h.track(1));

  h.api.save();
  assert.equal(h.saves().length, 1);
  assert.equal(session.candidateMixSaveState, "pending");
  assert.equal(h.mixStatus.hidden, false, "slow save has a visible accessible pending state");
  assert.match(h.mixStatus.textContent, /Saving Mix/);
  assert.equal(h.mixStatus.attrs.role, "status");
  assert.deepEqual(session.queue.map((track) => track.id), [1, 2, 3]);

  h.api.capture();
  assert.equal(h.fullListens().length, 0, "qualifying starting Track must not submit as provisional Track");
  assert.equal(playback.fullListenState, "pending");
  assert.equal(session.fullListenStarted, false);
  assert.equal(session.pendingFullListens.length, 1);

  h.respond(h.saves()[0], 201, { mix_id: 42, generation_key: "generation-1", created: true });
  await flush();
  assert.deepEqual(plain(session.selection), { kind: "mix", id: 42 });
  assert.equal(h.fullListens().length, 1);
  const payload = JSON.parse(h.fullListens()[0].options.body);
  assert.deepEqual(payload.session.selection, { kind: "mix", id: 42 });
  assert.equal(payload.track_id, 1);
  assert.equal(payload.listened_ms, 500);
  assert.ok(!Number.isNaN(Date.parse(payload.crossed_at)));
  assert.equal(h.context.audio.pauseCalls, 0, "saving never interrupts audio");
  h.respond(h.fullListens()[0], 201, { id: 1 });
  await flush();
});

test("starting and later Queue Tracks retain order and Mix attribution across a slow save", async () => {
  const h = harness();
  const session = h.session();
  const first = h.playback("playback-1", 1);
  h.select(session, first, h.track(1));
  h.api.save();
  h.api.capture();

  const second = h.playback("playback-2", 2);
  session.index = 1;
  h.select(session, second, h.track(2));
  h.api.capture();
  assert.equal(h.fullListens().length, 0);
  assert.equal(session.pendingFullListens.length, 2);

  h.respond(h.saves()[0], 201, { mix_id: 42 });
  await flush();
  assert.equal(h.fullListens().length, 2);
  assert.deepEqual(h.fullListens().map((request) => JSON.parse(request.options.body).track_id), [1, 2]);
  for (const request of h.fullListens()) {
    assert.deepEqual(JSON.parse(request.options.body).session.selection, { kind: "mix", id: 42 });
  }
});

test("failure keeps audio playing, marks earlier listens unrecorded, and Retry gates later Queue Tracks", async () => {
  const h = harness();
  const session = h.session();
  const first = h.playback("playback-1", 1);
  h.select(session, first, h.track(1));
  h.api.save();
  h.api.capture();
  h.respond(h.saves()[0], 400, { error: "stale" });
  await flush();

  assert.equal(h.context.audio.paused, false);
  assert.equal(h.context.audio.pauseCalls, 0);
  assert.equal(h.mixWarning.hidden, false);
  assert.equal(h.mixWarning.attrs.role, "alert");
  assert.equal(h.mixWarningText.textContent, "Mix not saved; listening history paused");
  assert.equal(h.mixRetry.hidden, false);
  assert.equal(h.fullListens().length, 0);
  assert.equal(first.fullListenState, "unrecorded");
  assert.equal(session.unrecordedFullListenCount, 1);

  const second = h.playback("playback-2", 2);
  session.index = 1;
  h.select(session, second, h.track(2));
  h.api.capture();
  assert.equal(h.fullListens().length, 0, "failed save must block later Queue Tracks too");
  assert.equal(second.fullListenState, "unrecorded");
  assert.equal(session.unrecordedFullListenCount, 2);

  assert.equal(typeof h.api.retry, "function");
  h.api.retry();
  assert.equal(h.saves().length, 2);
  assert.equal(session.candidateMixSaveState, "pending");
  assert.equal(h.mixWarning.hidden, false, "warning remains visible while Retry is pending");
  assert.equal(h.mixRetry.disabled, true);
  h.respond(h.saves()[1], 200, { mix_id: 42, created: false });
  await flush();

  assert.deepEqual(plain(session.selection), { kind: "mix", id: 42 });
  assert.equal(h.mixWarning.hidden, true);
  assert.equal(h.fullListens().length, 0, "Retry must not backfill listens already marked unrecorded");
  assert.equal(first.fullListenState, "unrecorded");
  assert.equal(second.fullListenState, "unrecorded");
  assert.match(h.mixStatus.textContent, /Earlier Full Listens remain unrecorded/);

  const third = h.playback("playback-3", 3, null);
  session.index = 2;
  h.select(session, third, h.track(3));
  h.api.capture();
  assert.equal(h.fullListens().length, 1, "only a later listen after Retry is submitted");
  const payload = JSON.parse(h.fullListens()[0].options.body);
  assert.equal(payload.track_id, 3);
  assert.deepEqual(payload.session.selection, { kind: "mix", id: 42 });
  h.respond(h.fullListens()[0], 201, { id: 3 });
  await flush();
});

test("retryable save failures exhaust their bounded budget and show Retry instead of pending forever", async () => {
  const h = harness({ immediateRetries: true });
  const session = h.session();
  const playback = h.playback("playback-1", 1);
  h.select(session, playback, h.track(1));
  h.api.save();
  h.api.capture();
  for (let attempt = 0; attempt < 3; attempt += 1) {
    assert.equal(h.saves().length, attempt + 1);
    h.respond(h.saves()[attempt], 503, { error: "unavailable" });
    await flush();
  }
  assert.equal(h.saves().length, 3, "initial attempt plus two retries");
  assert.equal(session.candidateMixSaveState, "failed");
  assert.equal(h.mixWarning.hidden, false);
  assert.equal(h.mixRetry.hidden, false);
  assert.equal(h.fullListens().length, 0);
  assert.equal(playback.fullListenState, "unrecorded");
});

test("individual Candidate Track keeps intentional Track attribution during its independent save", async () => {
  const h = harness();
  const session = h.session({ kind: "track", id: 1 }, false);
  const playback = h.playback("playback-1", 1);
  h.select(session, playback, h.track(1));
  h.api.save();
  h.api.capture();

  assert.equal(h.fullListens().length, 1, "individual Track history is not paused by Candidate saving");
  assert.deepEqual(JSON.parse(h.fullListens()[0].options.body).session.selection, { kind: "track", id: 1 });
  h.respond(h.saves()[0], 201, { mix_id: 42 });
  await flush();
  assert.deepEqual(plain(session.selection), { kind: "track", id: 1 });
  assert.equal(h.mixWarning.hidden, true);
});

test("immutable saved Mix playback is unchanged and never enters Candidate save gating", () => {
  const h = harness();
  const session = h.session({ kind: "mix", id: 99 }, false);
  const playback = h.playback("playback-1", 1, null);
  h.select(session, playback, h.track(1));
  h.api.save();
  h.api.capture();

  assert.equal(h.saves().length, 0);
  assert.equal(h.fullListens().length, 1);
  assert.deepEqual(JSON.parse(h.fullListens()[0].options.body).session.selection, { kind: "mix", id: 99 });
});
