import assert from "node:assert/strict";
import fs from "node:fs";
import vm from "node:vm";

const source = fs.readFileSync(new URL("../static/app.js", import.meta.url), "utf8");
const start = source.indexOf("  var feedbackGenerations = Object.create(null);");
const end = source.indexOf("  function formForHtmxEvent", start);
assert.ok(start >= 0 && end > start);
const handlers = {};
const document = {
  addEventListener(name, handler) { (handlers[name] ||= []).push(handler); },
};
const context = { document, WeakMap, Object, Array, Boolean, console };
vm.createContext(context);
vm.runInContext(source.slice(start, end), context);

function control(disabled = false) {
  return {
    disabled,
    attrs: {},
    setAttribute(name, value) { this.attrs[name] = String(value); },
    hasAttribute(name) { return Object.hasOwn(this.attrs, name); },
    removeAttribute(name) { delete this.attrs[name]; },
  };
}

function container(identity = "view-T", id = "track-feedback-T") {
  const result = {
    id,
    identity,
    attrs: { "data-feedback-identity": identity },
    controls: [control(), control(true)],
    status: { textContent: "", focused: false, focus() { this.focused = true; } },
    error: { hidden: true, textContent: "" },
    setAttribute(name, value) { this.attrs[name] = String(value); },
    getAttribute(name) { return this.attrs[name] ?? null; },
    removeAttribute(name) { delete this.attrs[name]; },
    closest(selector) { return selector === "[data-feedback]" ? this : null; },
    matches(selector) { return selector === "[data-feedback]"; },
    querySelector(selector) {
      return selector === "[data-feedback-status]" ? this.status
        : selector === "[data-feedback-error]" ? this.error : null;
    },
    querySelectorAll() { return this.controls; },
  };
  return result;
}

function formFor(owner) {
  return { closest: (selector) => selector === "[data-feedback]" ? owner : null };
}

function xhr(identity = "view-T", containerId = "track-feedback-T") {
  return {
    headers: {
      "HX-Feedback-Identity": identity,
      "HX-Feedback-Container": containerId,
    },
    getResponseHeader(name) { return this.headers[name] ?? null; },
  };
}

function fire(name, detail) {
  const event = {
    detail,
    target: detail.elt,
    defaultPrevented: false,
    preventDefault() { this.defaultPrevented = true; },
  };
  for (const handler of handlers[name] || []) handler(event);
  return event;
}

// A newer action wins even when the older response arrives last. Only the
// latest identity-matched fragment may install, re-enable controls, or focus.
{
  const owner = container();
  const form = formFor(owner);
  const older = xhr();
  const newer = xhr();
  fire("htmx:beforeRequest", { elt: form, xhr: older });
  fire("htmx:beforeRequest", { elt: form, xhr: newer });
  assert.equal(owner.controls[0].disabled, true);
  assert.equal(owner.controls[1].disabled, true);
  assert.equal(owner.controls[1].hasAttribute("data-feedback-disabled-by-request"), false);

  const fresh = container();
  fresh.status.textContent = "Newest result";
  assert.equal(fire("htmx:beforeSwap", { elt: form, xhr: newer }).defaultPrevented, false);
  fire("htmx:afterSwap", { elt: fresh, xhr: newer });
  fire("htmx:afterRequest", { elt: form, xhr: newer, successful: true });
  assert.equal(fresh.status.focused, true);
  assert.equal(fresh.controls[0].disabled, false);

  const stale = container();
  stale.status.textContent = "Stale result";
  assert.equal(fire("htmx:beforeSwap", { elt: form, xhr: older }).defaultPrevented, true);
  fire("htmx:afterSwap", { elt: stale, xhr: older });
  fire("htmx:afterRequest", { elt: form, xhr: older, successful: false });
  assert.equal(stale.status.focused, false);
  assert.equal(stale.error.hidden, true);
  assert.equal(fresh.status.textContent, "Newest result");
}

// A current XHR with the wrong fragment identity is rejected and produces a
// visible error rather than installing another Track/view's controls.
{
  const owner = container();
  const form = formFor(owner);
  const wrong = xhr("view-S", "track-feedback-S");
  fire("htmx:beforeRequest", { elt: form, xhr: wrong });
  assert.equal(fire("htmx:beforeSwap", { elt: form, xhr: wrong }).defaultPrevented, true);
  fire("htmx:afterRequest", { elt: form, xhr: wrong, successful: true });
  assert.equal(owner.error.hidden, false);
  assert.match(owner.error.textContent, /could not be confirmed/);
  assert.equal(owner.controls[0].disabled, false);
}

// Full-content navigation fences every outstanding feedback view, including a
// later page that reuses the same numeric Track ID.
{
  const owner = container();
  const form = formFor(owner);
  const pending = xhr();
  fire("htmx:beforeRequest", { elt: form, xhr: pending });
  context.supersedeFeedbackRequests();
  assert.equal(fire("htmx:beforeSwap", { elt: form, xhr: pending }).defaultPrevented, true);
}

console.log("Feedback coordinator behavior passed: generations, identity, controls, stale focus/errors, and navigation fencing");
