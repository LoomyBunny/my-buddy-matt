import assert from "node:assert/strict";
import fs from "node:fs";
import test from "node:test";
import vm from "node:vm";

const app = fs.readFileSync(new URL("../static/app.js", import.meta.url), "utf8");
const htmx = fs.readFileSync(new URL("../static/htmx.min.js", import.meta.url), "utf8");
const base = fs.readFileSync(new URL("../templates/base.html", import.meta.url), "utf8");

function extractFunction(source, name) {
  const start = source.indexOf(`function ${name}(`);
  assert.ok(start >= 0, `missing function ${name}`);
  const opening = source.indexOf("{", start);
  let depth = 0;
  for (let index = opening; index < source.length; index += 1) {
    if (source[index] === "{") depth += 1;
    if (source[index] === "}") {
      depth -= 1;
      if (depth === 0) return source.slice(start, index + 1);
    }
  }
  throw new Error(`unterminated function ${name}`);
}

function harness() {
  const handlers = {};
  const events = [];
  const storage = new Map([["htmx-history-cache", "legacy-body-snapshot"]]);
  const localStorage = {
    getItem: (key) => storage.get(key) ?? null,
    setItem: (key, value) => storage.set(key, String(value)),
    removeItem: (key) => storage.delete(key),
  };
  const location = {
    href: "http://example.test/start",
    pathname: "/start",
    search: "",
    hash: "",
  };
  const content = {
    id: "content",
    innerHTML: "<h1>Start</h1>",
    history: true,
    contains: (target) => target === content.anchor,
  };
  const body = { id: "body", innerHTML: "original-body" };
  const player = { id: "player", identity: "original-player" };
  const audio = { id: "player-audio", identity: "original-audio" };
  const prebuffer = { id: "player-audio-prebuffer", identity: "original-prebuffer" };
  const session = { id: "session-original" };
  const queue = [{ id: 1 }, { id: 2 }];
  body.player = player;
  const document = {
    body,
    title: "Start title",
    location,
    querySelector(selector) {
      if (selector.includes("hx-history-elt")) return content.history ? content : null;
      return null;
    },
    getElementById(id) {
      if (id === "mix-candidate-discovery") return content.anchor;
      return { content, anchor: content.anchor, heading: content.heading }[id] || null;
    },
    addEventListener(name, handler) { (handlers[name] ||= []).push(handler); },
  };
  const window = {
    location,
    localStorage,
    scrollY: 0,
    setTimeout(handler) { handler(); },
    scrollTo() {},
  };

  class FakeXHR {
    static instances = [];
    constructor() {
      this.readyState = 0;
      this.status = 0;
      this.onload = null;
      this.listeners = {};
      this.aborted = false;
      FakeXHR.instances.push(this);
    }
    addEventListener(name, handler, capture = false) {
      (this.listeners[name] ||= []).push({ handler, capture });
    }
    open(method, path) { this.method = method; this.path = path; this.readyState = 1; }
    setRequestHeader() {}
    send() { this.readyState = 1; }
    abort() {
      this.aborted = true;
      this.readyState = 4;
      for (const listener of this.listeners.abort || []) listener.handler({});
    }
    respond(status, response) {
      this.status = status;
      this.response = response;
      this.readyState = 4;
      const event = {
        defaultPrevented: false,
        stopped: false,
        preventDefault() { this.defaultPrevented = true; },
        stopImmediatePropagation() { this.stopped = true; },
      };
      // The app registers its capture guard during historyCacheMiss, before the
      // vendored code assigns xhr.onload. Model that inspected ordering exactly.
      for (const listener of this.listeners.load || []) {
        if (listener.capture) listener.handler(event);
        if (event.stopped) return;
      }
      if (this.onload) this.onload.call(this, event);
    }
  }

  function fire(name, detail, target = body) {
    const event = { target, detail: { ...detail, elt: target } };
    events.push({ name, detail: event.detail });
    for (const handler of handlers[name] || []) handler(event);
    return event;
  }

  function fragment(html) {
    const title = html.match(/<title>([\s\S]*?)<\/title>/i)?.[1] || "";
    const main = html.match(/<main\b([^>]*)>([\s\S]*?)<\/main>/i);
    const result = {
      title,
      innerHTML: main ? main[2] : html,
      isMain: Boolean(main && main[1].includes("hx-history-elt")),
      querySelector(selector) {
        if (selector.includes("hx-history-elt") && result.isMain) return result;
        return null;
      },
    };
    return result;
  }

  const cache = Object.create(null);
  const context = {
    console,
    URL,
    document,
    window,
    location,
    localStorage,
    XMLHttpRequest: FakeXHR,
    ne: () => document,
    he: (target, name, detail) => fire(name, detail, target),
    fe: (target, name, detail) => fire(name, detail, target),
    P: fragment,
    Ut: null,
    xn: () => ({ tasks: [] }),
    kn(title) { if (title) document.title = title; },
    qe() {},
    Ve(target, incoming) { target.innerHTML = incoming.innerHTML; },
    Te() {},
    Kt() {},
    E: () => window,
    zt() {},
    Vt(path) { return cache[path] || null; },
    Q: { config: { refreshOnHistoryMiss: false } },
    Bt: "/start",
    cache,
  };
  vm.createContext(context);
  const historyStart = app.indexOf("  var historyGeneration = 0;");
  const historyEnd = app.indexOf("  // Search is submit-based.", historyStart);
  assert.ok(historyStart >= 0 && historyEnd > historyStart);
  vm.runInContext(app.slice(historyStart, historyEnd), context);
  vm.runInContext(
    ["Ut", "Gt", "Wt"].map((name) => extractFunction(htmx, name)).join("\n") +
      "\nthis.getHistoryElement = Ut; this.restoreMiss = Gt; this.restore = Wt;" +
      "\nthis.supersedeHistory = supersedeHistoryRequest;",
    context,
  );
  vm.runInContext(extractFunction(app, "syncContentAnchor"), context);

  return {
    context,
    document,
    window,
    content,
    body,
    player,
    audio,
    prebuffer,
    session,
    queue,
    storage,
    events,
    FakeXHR,
    fullPage(title, heading, withHistory = true) {
      return `<!doctype html><html><head><title>${title}</title></head><body>` +
        `<main id="content"${withHistory ? " hx-history-elt" : ""}>${heading}</main>` +
        `<footer id="player">REPLACEMENT PLAYER</footer></body></html>`;
    },
  };
}

test("vendored cache hit selects #content and preserves player/audio/Session/Queue identity", () => {
  const h = harness();
  assert.match(base, /<main id="content" hx-history-elt>/);
  assert.equal(h.storage.has("htmx-history-cache"), false, "legacy body snapshots are discarded");
  assert.equal(h.context.getHistoryElement(), h.content);
  h.context.cache["/cached"] = {
    content: "<h1 data-document-title=\"Cached\">Cached</h1><p>cached</p>",
    title: "Cached document title",
    scroll: 0,
  };
  h.window.location.pathname = "/cached";
  h.window.location.href = "http://example.test/cached";
  h.context.restore("/cached");

  assert.match(h.content.innerHTML, /cached/);
  assert.equal(h.document.title, "Cached document title");
  assert.equal(h.body.player, h.player);
  assert.equal(h.player.identity, "original-player");
  assert.equal(h.audio.identity, "original-audio");
  assert.equal(h.prebuffer.identity, "original-prebuffer");
  assert.equal(h.session.id, "session-original");
  assert.deepEqual(h.queue.map((track) => track.id), [1, 2]);
  assert.equal(h.events.at(-1).name, "htmx:historyRestore");
});

test("vendored full-document cache miss installs only main content and preserves identity/title", () => {
  const h = harness();
  h.window.location.pathname = "/miss";
  h.window.location.href = "http://example.test/miss";
  h.context.restoreMiss("/miss");
  const xhr = h.FakeXHR.instances.at(-1);
  xhr.respond(200, h.fullPage("Miss document title", "<h1>Miss</h1><p>fresh</p>"));

  assert.equal(h.content.innerHTML, "<h1>Miss</h1><p>fresh</p>");
  assert.equal(h.document.title, "Miss document title");
  assert.equal(h.body.player, h.player);
  assert.equal(h.audio.identity, "original-audio");
  assert.equal(h.session.id, "session-original");
  assert.deepEqual(h.queue.map((track) => track.id), [1, 2]);
  assert.equal(h.events.at(-1).name, "htmx:historyRestore");
  assert.equal(h.events.at(-1).detail.cacheMiss, true);
});

test("out-of-order raw history responses cannot overwrite newer content or title", () => {
  const h = harness();
  h.window.location.pathname = "/old";
  h.window.location.href = "http://example.test/old";
  h.context.restoreMiss("/old");
  const oldXhr = h.FakeXHR.instances.at(-1);

  h.window.location.pathname = "/new";
  h.window.location.href = "http://example.test/new";
  h.context.restoreMiss("/new");
  const newXhr = h.FakeXHR.instances.at(-1);
  assert.equal(oldXhr.aborted, true);
  newXhr.respond(200, h.fullPage("New title", "<h1>New</h1>"));
  oldXhr.respond(200, h.fullPage("Old title", "<h1>Old</h1>"));

  assert.equal(h.content.innerHTML, "<h1>New</h1>");
  assert.equal(h.document.title, "New title");
  assert.equal(oldXhr.onload, null);
  assert.equal(h.body.player, h.player);
  assert.equal(h.audio.identity, "original-audio");
});

test("newer normal navigation fences an already queued old history load", () => {
  const h = harness();
  h.window.location.pathname = "/old";
  h.window.location.href = "http://example.test/old";
  h.context.restoreMiss("/old");
  const oldXhr = h.FakeXHR.instances.at(-1);
  h.window.location.pathname = "/normal";
  h.window.location.href = "http://example.test/normal";
  h.context.supersedeHistory();
  oldXhr.respond(200, h.fullPage("Stale title", "<h1>Stale</h1>"));
  assert.equal(h.content.innerHTML, "<h1>Start</h1>");
  assert.equal(h.document.title, "Start title");
});

test("hash anchor focus has priority over generic heading focus after restore", () => {
  const h = harness();
  const anchor = {
    attrs: {},
    focused: false,
    scrolled: false,
    setAttribute(name, value) { this.attrs[name] = String(value); },
    hasAttribute(name) { return Object.hasOwn(this.attrs, name); },
    focus() { this.focused = true; },
    scrollIntoView() { this.scrolled = true; },
  };
  const heading = { focused: false, focus() { this.focused = true; } };
  h.content.anchor = anchor;
  h.content.heading = heading;
  h.window.location.hash = "#mix-candidate-discovery";
  assert.equal(h.context.syncContentAnchor(), true);
  assert.equal(anchor.focused, true);
  assert.equal(anchor.scrolled, true);
  assert.equal(heading.focused, false);
});
