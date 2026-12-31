import assert from "node:assert/strict";
import fs from "node:fs";
import vm from "node:vm";

const source = fs.readFileSync(new URL("../static/app.js", import.meta.url), "utf8");
const start = source.indexOf("  var searchRequest = null;");
const end = source.indexOf('  document.addEventListener("htmx:afterSwap", function (event) {', start);
assert.ok(start >= 0 && end > start, "Search coordinator block must be present");
const handlers = {};
const document = {
  addEventListener(name, handler) {
    (handlers[name] ||= []).push(handler);
  },
};
const context = {
  document,
  WeakSet,
  WeakMap,
  Boolean,
  console,
  supersedeHistoryRequest() {},
  supersedeFeedbackRequests() {},
};
vm.createContext(context);
vm.runInContext(
  source.slice(start, end) +
    "\nthis.completeSearchSwap = completeSearchSwap;" +
    "\nthis.currentSearch = () => searchRequest;" +
    "\nthis.currentGeneration = () => searchGeneration;",
  context,
);

function fire(name, detail) {
  const event = { detail, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; } };
  for (const handler of handlers[name] || []) handler(event);
  return event;
}

function attributes(element) {
  element.attrs ||= {};
  element.setAttribute = (name, value) => { element.attrs[name] = String(value); };
  element.removeAttribute = (name) => { delete element.attrs[name]; };
  element.hasAttribute = (name) => Object.hasOwn(element.attrs, name);
  element.getAttribute = (name) => element.attrs[name] ?? null;
  return element;
}

function formFixture() {
  const form = attributes({
    submit: { disabled: false },
    status: { textContent: "" },
    error: { hidden: true, textContent: "", focused: false, focus() { this.focused = true; } },
  });
  form.matches = (selector) => selector === "[data-search-form]";
  form.closest = (selector) => selector === "[data-search-form]" ? form : null;
  form.querySelector = (selector) => ({
    "[data-search-submit]": form.submit,
    "[data-search-status]": form.status,
    "[data-search-error]": form.error,
  })[selector] || null;
  return form;
}

function regionFixture() {
  const region = attributes({
    status: { textContent: "", hidden: true },
    error: { hidden: true, textContent: "", focused: false, focus() { this.focused = true; } },
    announcement: { focused: false, focus() { this.focused = true; }, hasAttribute: () => true },
  });
  region.matches = (selector) => selector === "[data-search-results]";
  region.closest = (selector) => selector === "[data-search-results]" ? region : null;
  region.focusTargets = {};
  region.querySelector = (selector) => {
    if (selector === "[data-search-focus]") return region.focusTargets.global || null;
    const focused = selector.match(/^\[data-search-focus='([^']+)'\]$/);
    if (focused) return region.focusTargets[focused[1]] || null;
    return ({
      "[data-search-region-status]": region.status,
      "[data-search-region-error]": region.error,
      "[role='status'][tabindex='-1']": region.announcement,
    })[selector] || null;
  };
  return region;
}

function linkFixture(region) {
  const link = attributes({});
  link.closest = (selector) => {
    if (selector === "[data-search-page-link]") return link;
    if (selector === "[data-search-results]") return region;
    return null;
  };
  return link;
}

function contentFixture(region) {
  return {
    id: "content",
    matches: () => false,
    querySelector: (selector) => selector === "[data-search-results]" ? region : null,
  };
}

function xhr() {
  return {
    readyState: 1,
    status: 0,
    aborted: false,
    abort() { this.aborted = true; this.readyState = 4; },
  };
}

// A newer request retires the older XHR. Its late swap is rejected and cannot
// cancel or focus the newer request.
{
  const form = formFixture();
  const first = xhr();
  const second = xhr();
  fire("htmx:beforeRequest", { elt: form, xhr: first });
  assert.equal(form.attrs["aria-busy"], "true");
  assert.equal(form.submit.disabled, true);
  fire("htmx:beforeRequest", { elt: form, xhr: second });
  assert.equal(first.aborted, true);
  assert.equal(context.currentSearch().xhr, second);
  assert.equal(context.currentGeneration(), 2);
  assert.equal(fire("htmx:beforeSwap", { xhr: first }).defaultPrevented, true);
  assert.equal(fire("htmx:beforeSwap", { xhr: second }).defaultPrevented, false);
  const region = regionFixture();
  const stale = context.completeSearchSwap(
    { detail: { xhr: first, successful: true } },
    true,
    contentFixture(region),
  );
  assert.equal(stale.stale, true);
  assert.equal(context.currentSearch().xhr, second, "stale swap must not cancel latest request");
  const latest = context.completeSearchSwap(
    { detail: { xhr: second, successful: true } },
    true,
    contentFixture(region),
  );
  assert.equal(latest.stale, false);
  assert.equal(latest.target, region.announcement);
  assert.equal(context.currentSearch(), null);
  assert.equal(form.hasAttribute("aria-busy"), false);
  assert.equal(form.submit.disabled, false);
}

// A different full-page navigation supersedes pending Search, while small
// fragments leave its state and focus untouched.
{
  const form = formFixture();
  const pending = xhr();
  fire("htmx:beforeRequest", { elt: form, xhr: pending });
  const small = context.completeSearchSwap(
    { detail: { xhr: pending, successful: true } },
    false,
    { id: "track-feedback-1" },
  );
  assert.equal(small.stale, false);
  assert.equal(small.target, null);
  assert.equal(context.currentSearch().xhr, pending);
  const navigation = xhr();
  const result = context.completeSearchSwap(
    { detail: { xhr: navigation, successful: true } },
    true,
    contentFixture(regionFixture()),
  );
  assert.equal(result.stale, false);
  assert.equal(result.target, null);
  assert.equal(pending.aborted, true);
  assert.equal(context.currentSearch(), null);
  assert.equal(fire("htmx:beforeSwap", { xhr: pending }).defaultPrevented, true);
}

// Pagination uses region pending state and both abort notifications are
// idempotent. Unsuccessful afterRequest also clears visible pending state.
{
  const region = regionFixture();
  const link = linkFixture(region);
  const pending = xhr();
  fire("htmx:beforeRequest", { elt: link, xhr: pending });
  assert.equal(region.attrs["aria-busy"], "true");
  assert.equal(region.status.hidden, false);
  assert.equal(link.attrs["aria-disabled"], "true");
  fire("htmx:abort", { elt: link, xhr: pending });
  fire("htmx:sendAbort", { elt: link, xhr: pending });
  fire("htmx:afterRequest", { elt: link, xhr: pending, successful: false });
  assert.equal(context.currentSearch(), null);
  assert.equal(region.hasAttribute("aria-busy"), false);
  assert.equal(region.status.hidden, true);
  assert.equal(link.hasAttribute("aria-disabled"), false);
  assert.equal(region.error.hidden, true, "abort must not manufacture an error");
}

// Older non-search navigation is also suppressed, while a newer navigation
// supersedes pending Search instead of being canceled by it.
{
  const oldNavigation = xhr();
  fire("htmx:beforeRequest", {
    elt: {},
    xhr: oldNavigation,
    target: { id: "content" },
  });
  const form = formFixture();
  const latestSearch = xhr();
  fire("htmx:beforeRequest", {
    elt: form,
    xhr: latestSearch,
    target: { id: "content" },
  });
  assert.equal(fire("htmx:beforeSwap", { xhr: oldNavigation }).defaultPrevented, true);
  const stale = context.completeSearchSwap(
    { detail: { xhr: oldNavigation, successful: true } },
    true,
    contentFixture(regionFixture()),
  );
  assert.equal(stale.stale, true);
  assert.equal(context.currentSearch().xhr, latestSearch);

  const newestNavigation = xhr();
  fire("htmx:beforeRequest", {
    elt: {},
    xhr: newestNavigation,
    target: { id: "content" },
  });
  assert.equal(latestSearch.aborted, true);
  assert.equal(context.currentSearch(), null);
  assert.equal(fire("htmx:beforeSwap", { xhr: latestSearch }).defaultPrevented, true);
}

// Transport failure retains identity just long enough for sendError, then
// emits one focused alert and retires any late swap.
{
  const form = formFixture();
  const pending = xhr();
  fire("htmx:beforeRequest", { elt: form, xhr: pending });
  fire("htmx:afterRequest", { elt: form, xhr: pending, successful: false });
  assert.equal(form.hasAttribute("aria-busy"), false);
  assert.equal(context.currentSearch().xhr, pending);
  fire("htmx:sendError", { elt: form, xhr: pending });
  assert.equal(context.currentSearch(), null);
  assert.equal(form.error.hidden, false);
  assert.equal(form.error.focused, true);
  const message = form.error.textContent;
  fire("htmx:afterRequest", { elt: form, xhr: pending, successful: false });
  fire("htmx:sendError", { elt: form, xhr: pending });
  assert.equal(form.error.textContent, message, "duplicate error path must be idempotent");
  assert.equal(fire("htmx:beforeSwap", { xhr: pending }).defaultPrevented, true);
}

// Category pagination focuses the activated category announcement, not the
// overall total; browse pagination focuses the summary above the rows.
for (const category of ["artists", "albums", "tracks", "browse"]) {
  const region = regionFixture();
  const overall = { focused: false, focus() { this.focused = true; }, hasAttribute: () => true };
  const intentional = { focused: false, focus() { this.focused = true; }, hasAttribute: () => true };
  region.focusTargets.global = overall;
  region.focusTargets[category] = intentional;
  const link = linkFixture(region);
  link.setAttribute("data-search-category", category);
  const pending = xhr();
  fire("htmx:beforeRequest", { elt: link, xhr: pending });
  const result = context.completeSearchSwap(
    { detail: { xhr: pending, successful: true } },
    true,
    contentFixture(region),
  );
  assert.equal(result.target, intentional, category);
  assert.equal(overall.focused, false, `${category} must not focus the overall/below-row status`);
}

console.log("Search coordinator behavior passed: latest focus, stale suppression, navigation, abort, error cleanup, and intentional category/browse targets");
