(function () {
  "use strict";

  var player = document.getElementById("player");
  var audioElA = document.getElementById("player-audio");
  var audioElB = document.getElementById("player-audio-prebuffer");
  var audio = audioElA;
  var prebufferAudio = audioElB;
  var toggle = document.getElementById("player-toggle");
  var trackLabel = document.getElementById("player-track");
  var artistsLabel = document.getElementById("player-artists");
  var albumLabel = document.getElementById("player-album");
  var timeLabel = document.getElementById("player-time");
  var seek = document.getElementById("player-seek");
  var statusLabel = document.getElementById("player-status");
  var errorLabel = document.getElementById("player-error");
  var mixSaveStatus = document.getElementById("player-mix-save-status");
  var mixSaveWarning = document.getElementById("player-mix-save-warning");
  var mixSaveWarningText = document.getElementById("player-mix-save-warning-text");
  var mixSaveRetry = document.getElementById("player-mix-save-retry");
  var volumeSlider = document.getElementById("player-volume");
  var muteToggle = document.getElementById("player-mute");
  var thumbnail = document.getElementById("player-thumbnail");
  var navToggle = document.getElementById("nav-toggle");
  var sidebar = document.getElementById("sidebar");
  var sidebarOverlay = document.getElementById("sidebar-overlay");
  var queueToggle = document.getElementById("player-queue-toggle");
  var queueCount = document.getElementById("player-queue-count");
  var queueList = document.getElementById("player-queue-list");
  var queueEmpty = document.getElementById("player-queue-empty");
  var queueDrawer = document.getElementById("player-queue");
  var queueRenderSignature = null;
  var playerExpand = document.getElementById("player-expand");
  var playerExpandLabel = document.getElementById("player-expand-label");
  var playerDetails = document.getElementById("player-details");
  var queueSummary = document.getElementById("player-queue-summary");
  var playerExpanded = false;
  var playerResizeObserver = null;

  // Keep the server-rendered SVG underneath local artwork. The image URL uses
  // stable Track identity; a display Album title is only a fallback hint.
  function updateThumbnail(track) {
    if (!thumbnail) {
      return;
    }
    thumbnail.innerHTML = track ? track.albumPlaceholder || "" : "";
    if (!track) {
      return;
    }
    var image = document.createElement("img");
    image.className = "artwork-image";
    var artworkUrl = "/tracks/" + encodeURIComponent(String(track.id)) + "/artwork";
    if (track.album) {
      artworkUrl += "?placeholder=" + encodeURIComponent(track.album);
    }
    image.src = artworkUrl;
    image.alt = "";
    image.setAttribute("data-artwork", "");
    thumbnail.appendChild(image);
  }

  document.addEventListener("error", function (event) {
    var image = event.target;
    if (image && image.tagName === "IMG" && image.hasAttribute("data-artwork")) {
      // This also covers rejected fallback hints: the corrected inline SVG
      // remains visible instead of being covered by a raw-title response.
      image.hidden = true;
    }
  }, true);

  var mobileNavigation = window.matchMedia("(max-width: 700px)");

  function syncPlayerHeight() {
    if (!player) {
      return;
    }
    var height = Math.ceil(player.getBoundingClientRect().height);
    document.documentElement.style.setProperty("--player-height", height + "px");
  }

  function syncPlayerDetails() {
    if (!player || !playerExpand || !playerDetails) {
      syncPlayerHeight();
      return;
    }
    var compact = mobileNavigation.matches;
    var expanded = compact && playerExpanded;
    playerDetails.hidden = compact && !playerExpanded;
    playerExpand.hidden = !compact;
    player.setAttribute("data-expanded", expanded ? "true" : "false");
    playerExpand.setAttribute("aria-expanded", expanded ? "true" : "false");
    playerExpand.setAttribute(
      "aria-label",
      expanded ? "Collapse player details" : "Expand player details"
    );
    if (playerExpandLabel) {
      playerExpandLabel.textContent = expanded ? "Less" : "Details";
    }
    syncPlayerHeight();
  }

  if (player && typeof ResizeObserver === "function") {
    playerResizeObserver = new ResizeObserver(syncPlayerHeight);
    playerResizeObserver.observe(player);
  }
  window.addEventListener("resize", syncPlayerHeight);
  if (queueDrawer) {
    queueDrawer.addEventListener("toggle", syncPlayerHeight);
  }

  function setNavigationOpen(open) {
    if (!navToggle || !sidebar) {
      return;
    }
    var wasOpen = document.body.classList.contains("nav-open");
    var shouldOpen = mobileNavigation.matches && open;
    if (!shouldOpen && wasOpen && mobileNavigation.matches && sidebar.contains(document.activeElement)) {
      navToggle.focus();
    }

    document.body.classList.toggle("nav-open", shouldOpen);
    navToggle.setAttribute("aria-expanded", shouldOpen ? "true" : "false");
    navToggle.setAttribute("aria-label", shouldOpen ? "Close navigation" : "Open navigation");
    if (sidebarOverlay) {
      sidebarOverlay.hidden = !shouldOpen;
    }

    if (mobileNavigation.matches && !shouldOpen) {
      sidebar.setAttribute("aria-hidden", "true");
      sidebar.setAttribute("inert", "");
    } else {
      sidebar.removeAttribute("aria-hidden");
      sidebar.removeAttribute("inert");
    }

    if (shouldOpen && !wasOpen) {
      var firstLink = sidebar.querySelector("a[href]");
      if (firstLink) {
        firstLink.focus();
      }
    }
  }

  function syncNavigationViewport() {
    setNavigationOpen(false);
    playerExpanded = false;
    syncPlayerDetails();
  }

  if (typeof mobileNavigation.addEventListener === "function") {
    mobileNavigation.addEventListener("change", syncNavigationViewport);
  } else {
    mobileNavigation.addListener(syncNavigationViewport);
  }
  syncNavigationViewport();

  function syncActiveNavigation() {
    var path = window.location.pathname;
    var section = "";
    if (path === "/") {
      section = "home";
    } else if (path.indexOf("/search") === 0) {
      section = "search";
    } else if (path.indexOf("/library") === 0) {
      section = "library";
    } else if (
      path.indexOf("/metadata") === 0 || path === "/credits" ||
      /^\/albums\/[^/]+\/musicbrainz/.test(path) || path.indexOf("/host-tools") === 0
    ) {
      section = "host-tools";
    } else if (path.indexOf("/mixes") === 0) {
      section = "mixes";
    } else if (path.indexOf("/recent") === 0) {
      section = "recent";
    } else if (path.indexOf("/artists") === 0 || path.indexOf("/tracks") === 0) {
      section = "artists";
    } else if (path.indexOf("/albums") === 0) {
      section = "albums";
    }
    document.querySelectorAll("[data-nav]").forEach(function (link) {
      var active = Boolean(section) && link.getAttribute("data-nav") === section;
      var exactPage = link.getAttribute("href") === path;
      link.classList.toggle("active", active);
      if (active) {
        link.setAttribute("aria-current", exactPage ? "page" : "location");
      } else {
        link.removeAttribute("aria-current");
      }
    });
  }

  function syncDocumentTitle() {
    var content = document.getElementById("content");
    if (!content) {
      return;
    }
    var heading = content.querySelector("h1");
    if (!heading) {
      return;
    }
    var title = heading.getAttribute("data-document-title") ||
      heading.textContent.replace(/\s+/g, " ").trim();
    if (title) {
      document.title = title + " · my-buddy-matt";
    }
  }

  function focusNewContent() {
    var content = document.getElementById("content");
    if (!content) {
      return;
    }
    var heading = content.querySelector("h1");
    var focusTarget = heading || content;
    focusTarget.setAttribute("tabindex", "-1");
    focusTarget.focus();
  }

  function syncContentAnchor() {
    if (!window.location.hash) {
      return false;
    }
    var id;
    try {
      id = decodeURIComponent(window.location.hash.slice(1));
    } catch (error) {
      return false;
    }
    var target = document.getElementById(id);
    var content = document.getElementById("content");
    if (!target || !content || !content.contains(target)) {
      return false;
    }
    if (!target.hasAttribute("tabindex")) {
      target.setAttribute("tabindex", "-1");
    }
    target.scrollIntoView({ block: "start" });
    target.focus({ preventScroll: true });
    return true;
  }

  if (navToggle) {
    navToggle.addEventListener("click", function () {
      setNavigationOpen(!document.body.classList.contains("nav-open"));
    });
  }
  if (playerExpand) {
    playerExpand.addEventListener("click", function () {
      if (playerExpanded && playerDetails && playerDetails.contains(document.activeElement)) {
        playerExpand.focus();
      }
      playerExpanded = !playerExpanded;
      syncPlayerDetails();
    });
  }
  var initialContent = document.getElementById("content");
  if (initialContent) {
    initialContent.setAttribute("tabindex", "-1");
  }
  document.addEventListener("click", function (event) {
    var skipLink = event.target.closest ? event.target.closest(".skip-link") : null;
    var content = document.getElementById("content");
    if (skipLink && content) {
      event.preventDefault();
      content.setAttribute("tabindex", "-1");
      content.focus();
    }
  });
  if (sidebarOverlay) {
    sidebarOverlay.addEventListener("click", function () {
      setNavigationOpen(false);
      if (navToggle) {
        navToggle.focus();
      }
    });
  }
  document.addEventListener("keydown", function (event) {
    var isOpen = document.body.classList.contains("nav-open");
    if (event.key === "Escape" && isOpen) {
      event.preventDefault();
      setNavigationOpen(false);
      if (navToggle) {
        navToggle.focus();
      }
      return;
    }
    if (event.key !== "Tab" || !isOpen || !sidebar) {
      return;
    }

    var focusable = sidebar.querySelectorAll("a[href], button:not([disabled])");
    var first = focusable[0];
    var last = focusable[focusable.length - 1];
    if (!first || !last) {
      return;
    }
    if (event.shiftKey && (document.activeElement === first || !sidebar.contains(document.activeElement))) {
      event.preventDefault();
      last.focus();
    } else if (!event.shiftKey && (document.activeElement === last || !sidebar.contains(document.activeElement))) {
      event.preventDefault();
      first.focus();
    }
  });
  document.addEventListener("click", function (event) {
    var link = event.target.closest ? event.target.closest(".sidebar a") : null;
    if (link) {
      setNavigationOpen(false);
    }
  });
  var localDateTimeFormatter = null;
  var localDateTimeFormatterFailed = false;

  function syncLocalTimes(root) {
    if (!root || !root.querySelectorAll) {
      return;
    }
    if (!localDateTimeFormatter && !localDateTimeFormatterFailed && typeof Intl !== "undefined") {
      try {
        localDateTimeFormatter = new Intl.DateTimeFormat(undefined, {
          dateStyle: "medium",
          timeStyle: "short",
        });
      } catch (error) {
        localDateTimeFormatterFailed = true;
      }
    }
    root.querySelectorAll("time[data-local-datetime]").forEach(function (time) {
      var exact = time.getAttribute("datetime");
      var date = new Date(exact);
      if (!exact || Number.isNaN(date.getTime())) {
        return;
      }
      if (localDateTimeFormatter) {
        time.textContent = localDateTimeFormatter.format(date);
      } else {
        time.textContent = date.toLocaleString();
      }
      time.title = exact;
    });
  }

  var scanDetailsOpen = false;
  var scanDismissed = false;

  function syncScanPanel(panel) {
    if (!panel) {
      return;
    }
    panel.hidden = scanDismissed;
    var details = panel.querySelector("[data-scan-details]");
    var toggleButton = panel.querySelector("[data-scan-toggle]");
    if (details) {
      details.hidden = !scanDetailsOpen;
    }
    if (toggleButton) {
      toggleButton.setAttribute("aria-expanded", scanDetailsOpen ? "true" : "false");
    }
  }

  document.addEventListener("click", function (event) {
    var target = event.target;
    var dismiss = target.closest ? target.closest("[data-scan-dismiss]") : null;
    if (dismiss) {
      scanDismissed = true;
      var dismissedPanel = dismiss.closest("[data-scan-panel]");
      if (dismissedPanel) {
        dismissedPanel.hidden = true;
      }
      return;
    }

    var toggleButton = target.closest ? target.closest("[data-scan-toggle]") : null;
    if (toggleButton) {
      scanDetailsOpen = !scanDetailsOpen;
      syncScanPanel(toggleButton.closest("[data-scan-panel]"));
    }
  });

  // HTMX 2.0.4 defaults history snapshots to body when hx-history-elt is
  // absent. #content carries that attribute in the shell, so both cache hits
  // and full-document cache misses replace only main content, never the
  // sibling player/audio elements. Discard pre-attribute body snapshots once;
  // restoring one would otherwise remount the player before any event handler
  // could protect it.
  var historyGeneration = 0;
  var historyRequest = null;
  var historyCacheVersionKey = "my-buddy-matt:content-history-v1";
  try {
    if (!window.localStorage.getItem(historyCacheVersionKey)) {
      window.localStorage.removeItem("htmx-history-cache");
      window.localStorage.setItem(historyCacheVersionKey, "1");
    }
  } catch (error) {
    // HTMX also falls back to cache-miss requests when storage is unavailable.
  }

  function normalizeHistoryPath(path) {
    try {
      var url = new URL(path, window.location.href);
      var normalized = url.pathname + url.search;
      return normalized.length > 1 ? normalized.replace(/\/+$/, "") : normalized;
    } catch (error) {
      return String(path || "").split("#")[0].replace(/\/+$/, "") || "/";
    }
  }

  function supersedeHistoryRequest() {
    historyGeneration += 1;
    if (historyRequest && historyRequest.xhr.readyState !== 4) {
      historyRequest.xhr.abort();
    }
    historyRequest = null;
  }

  // Vendored HTMX's raw history XHR emits historyCacheMiss but not the normal
  // beforeRequest/beforeSwap events. Register a capture-phase load guard before
  // HTMX assigns xhr.onload. A superseded response is stopped before its swap,
  // title update, or historyRestore event; abort alone is insufficient when an
  // old load callback is already queued.
  document.addEventListener("htmx:historyCacheMiss", function (event) {
    if (!event.detail || !event.detail.xhr) {
      return;
    }
    if (historyRequest) {
      supersedeHistoryRequest();
    }
    var xhr = event.detail.xhr;
    var request = {
      xhr: xhr,
      generation: historyGeneration,
      path: normalizeHistoryPath(event.detail.path ||
        (window.location.pathname + window.location.search)),
    };
    historyRequest = request;

    function stale() {
      return request.generation !== historyGeneration || request.path !==
        normalizeHistoryPath(window.location.pathname + window.location.search);
    }
    function cleanup() {
      if (historyRequest === request) {
        historyRequest = null;
      }
    }
    xhr.addEventListener("load", function (loadEvent) {
      if (stale()) {
        // The capture listener runs before the vendored onload property. Clear
        // it as defense in depth as well as stopping this event immediately.
        xhr.onload = null;
        loadEvent.preventDefault();
        loadEvent.stopImmediatePropagation();
      }
      cleanup();
    }, true);
    xhr.addEventListener("error", cleanup);
    xhr.addEventListener("abort", cleanup);
  });

  // Search is submit-based. Request identity, not a global focus Boolean,
  // determines which response may clear state or move focus.
  var searchRequest = null;
  var searchGeneration = 0;
  var retiredSearchXhrs = new WeakSet();
  var contentGeneration = 0;
  var contentGenerations = new WeakMap();

  function staleContentRequestForXhr(xhr) {
    var generation = contentGenerations.get(xhr) || 0;
    return retiredSearchXhrs.has(xhr) || (generation > 0 && generation < contentGeneration);
  }

  function guardStaleContentXhr(xhr) {
    if (!xhr || xhr.__staleContentGuard) {
      return;
    }
    xhr.__staleContentGuard = true;
    // A prevented beforeSwap is too late for HTMX's URL update path in some
    // responses. Suppress the retired XHR's load handler itself so it cannot
    // swap, retitle, focus, or push its stale URL after newer navigation.
    xhr.addEventListener("load", function (loadEvent) {
      if (staleContentRequestForXhr(xhr)) {
        xhr.onload = null;
        loadEvent.preventDefault();
        loadEvent.stopImmediatePropagation();
      }
    }, true);
  }

  function markContentRequest(event) {
    if (!event.detail || !event.detail.target || event.detail.target.id !== "content" ||
        !event.detail.xhr) {
      return;
    }
    contentGenerations.set(event.detail.xhr, contentGeneration);
    guardStaleContentXhr(event.detail.xhr);
  }

  function staleContentRequest(event) {
    if (!event.detail || !event.detail.xhr) {
      return false;
    }
    return staleContentRequestForXhr(event.detail.xhr);
  }

  function searchFormFor(element) {
    if (!element) {
      return null;
    }
    if (element.matches && element.matches("[data-search-form]")) {
      return element;
    }
    return element.closest ? element.closest("[data-search-form]") : null;
  }

  function searchRegionFor(element) {
    if (!element) {
      return null;
    }
    if (element.matches && element.matches("[data-search-results]")) {
      return element;
    }
    return element.closest ? element.closest("[data-search-results]") : null;
  }

  function searchPageLinkFor(element) {
    return element && element.closest ? element.closest("[data-search-page-link]") : null;
  }

  function searchContextFor(event) {
    var element = event.detail && event.detail.elt ? event.detail.elt : event.target;
    var form = searchFormFor(element);
    var pageLink = searchPageLinkFor(element);
    if (!form && !pageLink) {
      return null;
    }
    return {
      form: form,
      pageLink: pageLink,
      region: pageLink ? searchRegionFor(element) : null,
    };
  }

  function setSearchPending(form, pending) {
    if (!form) {
      return;
    }
    if (pending) {
      form.setAttribute("aria-busy", "true");
    } else {
      form.removeAttribute("aria-busy");
    }
    var submit = form.querySelector("[data-search-submit]");
    if (submit) {
      submit.disabled = pending;
    }
    var status = form.querySelector("[data-search-status]");
    if (status) {
      status.textContent = pending ? "Searching…" : "";
    }
    var error = form.querySelector("[data-search-error]");
    if (pending && error) {
      error.hidden = true;
      error.textContent = "";
    }
  }

  function setSearchRegionPending(region, pending) {
    if (!region) {
      return;
    }
    if (pending) {
      region.setAttribute("aria-busy", "true");
    } else {
      region.removeAttribute("aria-busy");
    }
    var status = region.querySelector("[data-search-region-status]");
    if (status) {
      status.textContent = pending ? "Loading results…" : "";
      status.hidden = !pending;
    }
    var error = region.querySelector("[data-search-region-error]");
    if (pending && error) {
      error.hidden = true;
      error.textContent = "";
    }
  }

  function retireSearchRequest(request) {
    if (!request || request.retired) {
      return;
    }
    request.retired = true;
    retiredSearchXhrs.add(request.xhr);
  }

  function retiredSearchRequest(event) {
    return Boolean(
      event.detail && event.detail.xhr && retiredSearchXhrs.has(event.detail.xhr)
    );
  }

  function clearSearchRequest(request) {
    if (!request) {
      return;
    }
    setSearchPending(request.form, false);
    setSearchRegionPending(request.region, false);
    if (request.pageLink) {
      request.pageLink.removeAttribute("aria-disabled");
    }
    if (searchRequest === request) {
      searchRequest = null;
    }
  }

  function supersedeSearchRequest() {
    var previous = searchRequest;
    searchGeneration += 1;
    contentGeneration += 1;
    retireSearchRequest(previous);
    searchRequest = null;
    if (!previous) {
      return;
    }
    clearSearchRequest(previous);
    if (previous.xhr && previous.xhr.readyState !== 4) {
      previous.xhr.abort();
    }
  }

  function matchingSearchRequest(event) {
    var request = searchRequest;
    if (!request || request.retired || !event.detail || event.detail.xhr !== request.xhr ||
        request.generation !== searchGeneration) {
      return null;
    }
    return request;
  }

  function completeSearchSwap(event, contentSwap, swapped) {
    if (retiredSearchRequest(event) || staleContentRequest(event)) {
      return { stale: true, target: null };
    }
    if (!contentSwap || !searchRequest) {
      return { stale: false, target: null };
    }
    var request = searchRequest;
    if (!event.detail || event.detail.xhr !== request.xhr ||
        request.generation !== searchGeneration) {
      // A different, non-retired full-page navigation is newer than this search.
      supersedeSearchRequest();
      return { stale: false, target: null };
    }
    clearSearchRequest(request);
    if (event.detail.successful === false) {
      return { stale: false, target: null };
    }
    var region = swapped && swapped.matches && swapped.matches("[data-search-results]")
      ? swapped
      : swapped && swapped.querySelector
        ? swapped.querySelector("[data-search-results]")
        : null;
    if (!region) {
      return { stale: false, target: null };
    }
    var category = request.pageLink
      ? request.pageLink.getAttribute("data-search-category") ||
        (request.pageLink.closest("[data-search-category]")
          ? request.pageLink.closest("[data-search-category]").getAttribute("data-search-category")
          : null)
      : null;
    // A category pager announces that category, not the overall total. Browse
    // pagination uses the summary above its rows, never the below-row pager.
    var announcement = category
      ? region.querySelector("[data-search-focus='" + category + "']")
      : region.querySelector("[data-search-focus]");
    announcement = announcement || region.querySelector("[role='status'][tabindex='-1']");
    var focusTarget = announcement || region;
    if (!focusTarget.hasAttribute("tabindex")) {
      focusTarget.setAttribute("tabindex", "-1");
    }
    return { stale: false, target: focusTarget };
  }

  function failSearchRequest(event) {
    var request = matchingSearchRequest(event);
    if (!request) {
      return;
    }
    retireSearchRequest(request);
    searchRequest = null;
    clearSearchRequest(request);
    var error = request.form
      ? request.form.querySelector("[data-search-error]")
      : request.region && request.region.querySelector("[data-search-region-error]");
    if (error) {
      error.textContent = request.form
        ? "Search could not be completed. Try again."
        : "Results could not be loaded. Try again.";
      error.hidden = false;
      error.focus();
    }
  }

  function cancelSearchRequest(event) {
    var request = matchingSearchRequest(event);
    if (!request) {
      return;
    }
    request.aborted = true;
    retireSearchRequest(request);
    searchRequest = null;
    clearSearchRequest(request);
  }

  document.addEventListener("htmx:beforeSwap", function (event) {
    if (retiredSearchRequest(event) || staleContentRequest(event)) {
      // Superseded Search/content requests must not replace newer content/focus.
      event.preventDefault();
    }
  });
  document.addEventListener("htmx:beforeRequest", function (event) {
    var context = searchContextFor(event);
    var fullContent = Boolean(
      event.detail && event.detail.target && event.detail.target.id === "content"
    );
    if (fullContent || context) {
      supersedeSearchRequest();
      if (fullContent) {
        supersedeHistoryRequest();
        supersedeFeedbackRequests();
      }
      markContentRequest(event);
    }
    if (!context || !event.detail || !event.detail.xhr) {
      return;
    }
    var request = {
      xhr: event.detail.xhr,
      generation: searchGeneration,
      form: context.form,
      pageLink: context.pageLink,
      region: context.region,
      aborted: false,
      retired: false,
    };
    searchRequest = request;
    setSearchPending(request.form, true);
    setSearchRegionPending(request.region, true);
    if (request.pageLink) {
      request.pageLink.setAttribute("aria-disabled", "true");
    }
  });
  document.addEventListener("htmx:sendError", failSearchRequest);
  document.addEventListener("htmx:responseError", failSearchRequest);
  document.addEventListener("htmx:timeout", failSearchRequest);
  document.addEventListener("htmx:abort", cancelSearchRequest);
  document.addEventListener("htmx:sendAbort", cancelSearchRequest);
  document.addEventListener("htmx:afterRequest", function (event) {
    var request = matchingSearchRequest(event);
    if (!request) {
      return;
    }
    if (event.detail.successful === true) {
      // Normally completeSearchSwap has already cleared this request.
      searchRequest = null;
      clearSearchRequest(request);
    } else if (request.aborted) {
      cancelSearchRequest(event);
    } else if (event.detail.xhr && event.detail.xhr.status === 0) {
      // sendError/sendAbort follows in the vendored HTMX. Clear visible pending
      // state now while retaining identity for that terminal notification.
      setSearchPending(request.form, false);
      setSearchRegionPending(request.region, false);
    } else {
      failSearchRequest(event);
    }
  });

  document.addEventListener("htmx:afterSwap", function (event) {
    var detail = event.detail || {};
    var swapped = detail.elt || event.target;
    var target = detail.target;
    syncScanPanel(document.getElementById("scan-status"));
    syncActiveNavigation();
    syncLocalTimes(swapped);
    syncTrackRows();
    syncQueueDrawer();
    // In the vendored HTMX, afterSwap detail.elt is the swapped element and
    // detail.target is its swap target. Only a full #content replacement gets
    // page-level title/focus treatment; feedback and scan fragments stay quiet.
    var contentSwap = Boolean(
      target && target.id === "content" && swapped && swapped.id === "content"
    );
    var searchSwap = completeSearchSwap(event, contentSwap, swapped);
    if (contentSwap && !searchSwap.stale) {
      syncDocumentTitle();
    }
    if (contentSwap && !searchSwap.stale && !syncContentAnchor()) {
      if (searchSwap.target) {
        searchSwap.target.focus();
      } else {
        focusNewContent();
      }
    }
  });
  document.addEventListener("htmx:pushedIntoHistory", syncActiveNavigation);
  document.addEventListener("htmx:historyRestore", function (event) {
    supersedeSearchRequest();
    syncActiveNavigation();
    syncDocumentTitle();
    syncLocalTimes(event.target);
    syncTrackRows();
    syncQueueDrawer();
    syncContentAnchor();
    if (window.location.hash) {
      // Vendored cache hits schedule their old scroll position before this
      // event. Reapply the valid anchor on the next turn so that older scroll
      // cannot win over the restored fragment's focus/scroll priority.
      window.setTimeout(function () {
        syncContentAnchor();
      }, 0);
    }
  });
  window.addEventListener("popstate", function () {
    // This listener is registered before HTMX installs window.onpopstate, so
    // the old raw history XHR is fenced before vendored restore begins.
    supersedeSearchRequest();
    supersedeHistoryRequest();
    supersedeFeedbackRequests();
    setNavigationOpen(false);
    syncActiveNavigation();
    // Title, localized times, row state, and hash focus are synchronized by
    // historyRestore after the new content exists, never against the old page.
  });

  syncScanPanel(document.getElementById("scan-status"));
  syncActiveNavigation();
  syncDocumentTitle();
  syncLocalTimes(document);
  syncPlayerDetails();
  // Initial load never moves focus. Anchor focus is reserved for HTMX/history
  // navigation, while the browser retains its native initial hash scrolling.

  var feedbackGenerations = Object.create(null);
  var feedbackRequests = new WeakMap();

  function supersedeFeedbackRequests() {
    Object.keys(feedbackGenerations).forEach(function (identity) {
      feedbackGenerations[identity] += 1;
    });
  }

  function feedbackContainer(target) {
    return target && target.closest ? target.closest("[data-feedback]") : null;
  }

  function feedbackEventTarget(event) {
    return event.detail && event.detail.elt ? event.detail.elt : event.target;
  }

  function feedbackRequest(event) {
    return event.detail && event.detail.xhr
      ? feedbackRequests.get(event.detail.xhr) || null
      : null;
  }

  function feedbackRequestCurrent(request) {
    return Boolean(request && feedbackGenerations[request.identity] === request.generation);
  }

  function setFeedbackControls(container, pending) {
    if (!container || !container.querySelectorAll) {
      return;
    }
    Array.prototype.forEach.call(
      container.querySelectorAll("button, input, select, textarea"),
      function (control) {
        if (pending) {
          if (!control.disabled) {
            control.disabled = true;
            control.setAttribute("data-feedback-disabled-by-request", "");
          }
        } else if (control.hasAttribute("data-feedback-disabled-by-request")) {
          control.disabled = false;
          control.removeAttribute("data-feedback-disabled-by-request");
        }
      }
    );
  }

  function feedbackPending(target) {
    var container = feedbackContainer(target);
    if (!container) {
      return;
    }
    container.setAttribute("data-feedback-state", "pending");
    container.setAttribute("aria-busy", "true");
    setFeedbackControls(container, true);
    var status = container.querySelector("[data-feedback-status]");
    var error = container.querySelector("[data-feedback-error]");
    if (status) {
      status.textContent = "Saving feedback…";
    }
    if (error) {
      error.hidden = true;
      error.textContent = "";
    }
  }

  function feedbackFailed(target) {
    var container = feedbackContainer(target);
    if (!container || container.getAttribute("data-feedback-state") === "error") {
      return;
    }
    container.setAttribute("data-feedback-state", "error");
    container.setAttribute("aria-busy", "false");
    setFeedbackControls(container, false);
    var status = container.querySelector("[data-feedback-status]");
    var error = container.querySelector("[data-feedback-error]");
    if (status) {
      // The alert below is the single error announcement.
      status.textContent = "";
    }
    if (error) {
      error.textContent = "Feedback could not be confirmed. The request failed or its result was lost. Reload to check current feedback before trying again.";
      error.hidden = false;
    }
  }

  document.addEventListener("htmx:beforeRequest", function (event) {
    var target = feedbackEventTarget(event);
    var container = feedbackContainer(target);
    if (!container) {
      return;
    }
    var identity = container.getAttribute("data-feedback-identity") || container.id;
    var generation = (feedbackGenerations[identity] || 0) + 1;
    feedbackGenerations[identity] = generation;
    if (event.detail && event.detail.xhr) {
      feedbackRequests.set(event.detail.xhr, {
        identity: identity,
        generation: generation,
        container: container,
        rejected: false,
      });
    }
    feedbackPending(target);
  });
  document.addEventListener("htmx:beforeSwap", function (event) {
    var request = feedbackRequest(event);
    if (!request) {
      return;
    }
    var xhr = event.detail.xhr;
    var responseIdentity = xhr.getResponseHeader
      ? xhr.getResponseHeader("HX-Feedback-Identity")
      : null;
    var responseContainer = xhr.getResponseHeader
      ? xhr.getResponseHeader("HX-Feedback-Container")
      : null;
    if (!feedbackRequestCurrent(request) ||
        (responseIdentity && responseIdentity !== request.identity) ||
        (responseContainer && responseContainer !== request.container.id)) {
      request.rejected = true;
      event.preventDefault();
    }
  });
  document.addEventListener("htmx:afterRequest", function (event) {
    var request = feedbackRequest(event);
    if (!feedbackRequestCurrent(request)) {
      return;
    }
    if (!event.detail.successful || request.rejected) {
      feedbackFailed(request.container);
    } else {
      setFeedbackControls(request.container, false);
    }
  });
  document.addEventListener("htmx:sendError", function (event) {
    var request = feedbackRequest(event);
    if (feedbackRequestCurrent(request)) {
      feedbackFailed(request.container);
    }
  });
  document.addEventListener("htmx:timeout", function (event) {
    var request = feedbackRequest(event);
    if (feedbackRequestCurrent(request)) {
      feedbackFailed(request.container);
    }
  });
  document.addEventListener("htmx:afterSwap", function (event) {
    var request = feedbackRequest(event);
    if (request && !feedbackRequestCurrent(request)) {
      return;
    }
    // Here afterSwap detail.elt is the new feedback section, not the form.
    var container = feedbackEventTarget(event);
    if (!container || !container.matches || !container.matches("[data-feedback]")) {
      return;
    }
    if (request && (container.getAttribute("data-feedback-identity") !== request.identity ||
        container.id !== request.container.id)) {
      return;
    }
    container.setAttribute("aria-busy", "false");
    setFeedbackControls(container, false);
    var status = container.querySelector("[data-feedback-status]");
    if (status && status.textContent.trim()) {
      // Only the latest identity-matched result may take focus.
      status.focus({ preventScroll: true });
    }
  });

  function formForHtmxEvent(event) {
    var element = event.detail && event.detail.elt;
    var form = element && element.closest ? element.closest("form") : null;
    // Track feedback and Search own their pending/error live regions/focus.
    if (form && (form.closest("[data-feedback]") || form.closest("[data-search-form]"))) {
      return null;
    }
    return form;
  }

  function setFormBusy(form, busy) {
    if (!form) {
      return;
    }
    form.classList.toggle("is-pending", busy);
    var pending = form.querySelector("[data-form-pending]");
    if (busy && !pending && !form.querySelector(".htmx-indicator")) {
      pending = document.createElement("span");
      pending.className = "pending-indicator form-pending";
      pending.setAttribute("data-form-pending", "");
      pending.setAttribute("role", "status");
      pending.setAttribute("aria-live", "polite");
      pending.textContent = "Working…";
      form.appendChild(pending);
    }
    if (pending) {
      pending.hidden = !busy;
    }
    if (busy) {
      form.setAttribute("aria-busy", "true");
    } else {
      form.removeAttribute("aria-busy");
    }
  }

  function clearFormError(form) {
    if (!form) {
      return;
    }
    var error = form.querySelector("[data-form-error]");
    if (error) {
      error.hidden = true;
      error.textContent = "";
    }
  }

  function showFormError(form, message) {
    if (!form) {
      return;
    }
    var error = form.querySelector("[data-form-error]");
    if (!error) {
      error = document.createElement("p");
      error.className = "form-error error-state";
      error.setAttribute("data-form-error", "");
      error.setAttribute("role", "alert");
      form.appendChild(error);
    }
    error.textContent = message;
    error.hidden = false;
  }

  document.addEventListener("htmx:beforeRequest", function (event) {
    var form = formForHtmxEvent(event);
    clearFormError(form);
    setFormBusy(form, true);
  });
  document.addEventListener("htmx:afterRequest", function (event) {
    setFormBusy(formForHtmxEvent(event), false);
  });
  document.addEventListener("htmx:responseError", function (event) {
    showFormError(
      formForHtmxEvent(event),
      "The request could not be completed. Please try again."
    );
  });
  document.addEventListener("htmx:sendError", function (event) {
    showFormError(
      formForHtmxEvent(event),
      "The request could not be sent. Check your connection and try again."
    );
  });
  document.addEventListener("htmx:timeout", function (event) {
    showFormError(
      formForHtmxEvent(event),
      "The request timed out. Check your connection and try again."
    );
  });

  if (!audioElA || !toggle) {
    return;
  }

  // Both audio elements share every listener. Handlers only run for the
  // currently active element; events from the pre-buffer element are ignored
  // until a swap makes it active.
  function addAudioListener(event, handler) {
    [audioElA, audioElB].forEach(function (el) {
      if (!el) {
        return;
      }
      el.addEventListener(event, function (e) {
        if (el === audio) {
          handler(e);
        }
      });
    });
  }

  function swapAudioElements() {
    if (!prebufferAudio) {
      return false;
    }
    var oldAudio = audio;
    audio = prebufferAudio;
    prebufferAudio = oldAudio;
    // Swap IDs so the active element always exposes id="player-audio".
    // Existing browser tests and external integrations locate the active
    // element by this ID; keeping it stable avoids breaking them.
    audio.id = "player-audio";
    prebufferAudio.id = "player-audio-prebuffer";
    // Carry volume/mute state to the newly active element.
    audio.volume = oldAudio.volume;
    audio.muted = oldAudio.muted;
    // Instrumentation: track swap count for browser test verification.
    if (player) {
      var swaps = Number(player.getAttribute("data-prebuffer-swaps") || "0");
      player.setAttribute("data-prebuffer-swaps", String(swaps + 1));
    }
    return true;
  }

  function clearPrebuffer() {
    if (!prebufferAudio) {
      return;
    }
    prebufferAudio.removeAttribute("src");
    prebufferAudio.removeAttribute("data-prebuffer-track-id");
    prebufferAudio.preload = "none";
    prebufferAudio.load();
  }

  function prebufferNextTrack(session, currentIndex) {
    if (!prebufferAudio || !session || !session.active) {
      return;
    }
    var nextIndex = currentIndex + 1;
    if (nextIndex >= session.queue.length) {
      clearPrebuffer();
      return;
    }
    var nextTrack = session.queue[nextIndex];
    if (!validTrack(nextTrack)) {
      clearPrebuffer();
      return;
    }
    if (prebufferAudio.getAttribute("data-prebuffer-track-id") === String(nextTrack.id)) {
      return;
    }
    prebufferAudio.setAttribute("data-prebuffer-track-id", String(nextTrack.id));
    prebufferAudio.preload = "auto";
    prebufferAudio.src = nextTrack.url;
    prebufferAudio.load();
  }

  var volumeStorageKey = "my-buddy-matt:volume";
  var lastNonZeroVolume = 100;

  function clampVolume(value) {
    return Math.min(100, Math.max(0, Math.round(value)));
  }

  function normalizeVolume(value) {
    return Math.min(100, Math.max(0, value));
  }

  function formatVolume(value) {
    var rounded = Math.round(value * 100) / 100;
    return value > 0 && rounded === 0 ? "<0.01" : String(rounded);
  }

  function readVolumePreference() {
    try {
      var stored = window.localStorage.getItem(volumeStorageKey);
      if (stored === null) {
        return null;
      }
      var parsed = JSON.parse(stored);
      if (
        !parsed ||
        typeof parsed.volume !== "number" ||
        !Number.isFinite(parsed.volume) ||
        typeof parsed.muted !== "boolean" ||
        (parsed.lastNonZeroVolume !== undefined &&
          (typeof parsed.lastNonZeroVolume !== "number" ||
            !Number.isFinite(parsed.lastNonZeroVolume)))
      ) {
        return null;
      }
      var lastNonZero =
        parsed.lastNonZeroVolume === undefined
          ? normalizeVolume(parsed.volume)
          : normalizeVolume(parsed.lastNonZeroVolume);
      return {
        volume: normalizeVolume(parsed.volume),
        muted: parsed.muted,
        lastNonZeroVolume: clampVolume(lastNonZero) > 0 ? lastNonZero : 100,
      };
    } catch (error) {
      return null;
    }
  }

  function persistVolumePreference() {
    try {
      window.localStorage.setItem(
        volumeStorageKey,
        JSON.stringify({
          volume: normalizeVolume(audio.volume * 100),
          muted: audio.muted,
          lastNonZeroVolume: lastNonZeroVolume,
        })
      );
    } catch (error) {
      // Storage can be unavailable in private or restricted browsing contexts.
    }
  }

  function syncVolumeControls() {
    var exactVolume = normalizeVolume(audio.volume * 100);
    if (clampVolume(exactVolume) === 0) {
      // The slider has whole-percent steps. A native or restored value that
      // rounds to its zero endpoint must be real silence before it is shown
      // or persisted, rather than an audible fraction behind a zero slider.
      audio.volume = 0;
      audio.muted = true;
      exactVolume = 0;
    }
    var sliderVolume = clampVolume(exactVolume);
    var displayedVolume = formatVolume(exactVolume);
    var muted = audio.muted || audio.volume === 0;
    if (exactVolume > 0) {
      lastNonZeroVolume = exactVolume;
    }
    if (volumeSlider) {
      volumeSlider.value = String(sliderVolume);
      volumeSlider.setAttribute(
        "aria-valuetext",
        displayedVolume + " percent" + (muted ? ", muted" : "")
      );
    }
    if (muteToggle) {
      // A toggle keeps a stable name; aria-pressed communicates its state.
      muteToggle.setAttribute("aria-pressed", muted ? "true" : "false");
      muteToggle.setAttribute("aria-label", "Mute");
      muteToggle.setAttribute("data-icon", muted ? "muted" : "volume");
      muteToggle.title = muted ? "Unmute" : "Mute";
      muteToggle.querySelectorAll("[data-volume-icon]").forEach(function (icon) {
        icon.toggleAttribute(
          "hidden",
          (icon.getAttribute("data-volume-icon") === "muted") !== muted
        );
      });
    }
  }

  function restoreVolumePreference() {
    var preference = readVolumePreference() || {
      volume: 100,
      muted: false,
      lastNonZeroVolume: 100,
    };
    audio.volume = preference.volume / 100;
    audio.muted = preference.muted || preference.volume === 0;
    lastNonZeroVolume = preference.lastNonZeroVolume;
    syncVolumeControls();
  }

  if (volumeSlider) {
    volumeSlider.addEventListener("input", function () {
      var next = Number(volumeSlider.value);
      if (!Number.isFinite(next)) {
        return;
      }
      next = clampVolume(next);
      var current = normalizeVolume(audio.volume * 100);
      if (clampVolume(current) > 0) {
        lastNonZeroVolume = current;
      }
      audio.volume = next / 100;
      audio.muted = next === 0 ? true : false;
      if (next > 0) {
        lastNonZeroVolume = next;
      }
      syncVolumeControls();
      persistVolumePreference();
    });
  }

  if (muteToggle) {
    muteToggle.addEventListener("click", function () {
      var current = normalizeVolume(audio.volume * 100);
      if (audio.muted || audio.volume === 0) {
        var restored =
          clampVolume(lastNonZeroVolume) > 0 ? lastNonZeroVolume : 100;
        audio.volume = restored / 100;
        audio.muted = false;
        lastNonZeroVolume = restored;
      } else {
        if (clampVolume(current) > 0) {
          lastNonZeroVolume = current;
        }
        audio.muted = true;
      }
      syncVolumeControls();
      persistVolumePreference();
    });
  }

  addAudioListener("volumechange", function () {
    syncVolumeControls();
    persistVolumePreference();
  });

  restoreVolumePreference();

  var skipToggle = document.getElementById("player-skip");
  var currentTrack = null;
  var currentTrackPlayback = null;
  var activeSession = null;
  var playbackState = "idle";
  var seeking = false;
  var playbackGeneration = 0;
  var sessionGeneration = 0;
  var ignoreNextPause = false;
  var unloadFinalized = false;
  var mixCandidateSaves = Object.create(null);

  function hasTrack() {
    return Boolean(currentTrack);
  }

  function duration() {
    return Number.isFinite(audio.duration) && audio.duration >= 0
      ? audio.duration
      : null;
  }

  function currentPositionMs() {
    return Number.isFinite(audio.currentTime)
      ? Math.max(0, Math.round(audio.currentTime * 1000))
      : 0;
  }

  function reportedDurationMs() {
    var total = duration();
    if (total !== null && total > 0) {
      return Math.round(total * 1000);
    }
    if (currentTrackPlayback && currentTrackPlayback.reportedDurationMs > 0) {
      return currentTrackPlayback.reportedDurationMs;
    }
    return currentTrack && Number.isFinite(currentTrack.durationMs)
      ? currentTrack.durationMs
      : 0;
  }

  function currentDurationMs() {
    return reportedDurationMs();
  }

  function qualifyingDurationMs() {
    // The API validates against the positive Library duration first, falling
    // back to the player-reported media duration when the Library has none.
    return currentTrack && currentTrack.durationMs > 0
      ? currentTrack.durationMs
      : reportedDurationMs();
  }

  function createPlaybackId(prefix) {
    if (window.crypto && typeof window.crypto.randomUUID === "function") {
      return prefix + "-" + window.crypto.randomUUID();
    }
    if (window.crypto && typeof window.crypto.getRandomValues === "function") {
      var bytes = new Uint8Array(16);
      window.crypto.getRandomValues(bytes);
      return prefix + "-" + Array.prototype.map.call(bytes, function (byte) {
        return String(byte).padStart(2, "0");
      }).join("");
    }
    return prefix + "-" + Date.now().toString(36) + "-" +
      Math.random().toString(36).slice(2) + Math.random().toString(36).slice(2);
  }

  function setPlayerData(name, value) {
    if (player) {
      player.setAttribute("data-" + name, value);
    }
  }

  function syncQueueDrawer() {
    var session = activeSession;
    var firstUpcomingIndex = session && session.active ? session.index + 1 : 0;
    var upcoming = session && session.active
      ? session.queue.slice(firstUpcomingIndex)
      : [];
    var signature = JSON.stringify({
      session: session ? session.id : "",
      active: Boolean(session && session.active),
      index: firstUpcomingIndex,
      state: session ? session.queueState : "idle",
      ids: upcoming.map(function (track) { return track.id; }),
    });
    if (queueCount) {
      queueCount.textContent = String(upcoming.length);
    }
    if (queueToggle) {
      queueToggle.setAttribute(
        "aria-label",
        "Up Next, " + upcoming.length + (upcoming.length === 1 ? " Track" : " Tracks")
      );
    }
    if (signature === queueRenderSignature) {
      syncPlayerHeight();
      return;
    }
    queueRenderSignature = signature;
    if (queueEmpty) {
      queueEmpty.hidden = upcoming.length > 0;
      queueEmpty.textContent = session && session.queueState === "refilling"
        ? "Preparing more Up Next…"
        : "No upcoming Tracks in the current Queue.";
    }
    if (!queueList) {
      syncPlayerHeight();
      return;
    }
    queueList.hidden = upcoming.length === 0;
    queueList.textContent = "";
    upcoming.forEach(function (track) {
      var item = document.createElement("li");
      item.setAttribute("data-track-id", String(track.id));
      var title = document.createElement("span");
      title.className = "player-queue-track-title";
      title.textContent = track.title;
      var meta = document.createElement("span");
      meta.className = "player-queue-track-meta";
      meta.textContent = [track.artists, track.album].filter(Boolean).join(" · ");
      item.appendChild(title);
      item.appendChild(meta);
      queueList.appendChild(item);
    });
    syncPlayerHeight();
  }

  function syncSessionData() {
    var sessionActive = Boolean(activeSession && activeSession.active);
    var playbackActive = Boolean(sessionActive && currentTrackPlayback);
    setPlayerData("session-id", sessionActive ? activeSession.id : "");
    setPlayerData("track-playback-id", playbackActive ? currentTrackPlayback.id : "");
    setPlayerData("selection-kind", sessionActive ? activeSession.selection.kind : "");
    setPlayerData("selection-id", sessionActive ? String(activeSession.selection.id) : "");
    setPlayerData("queue-state", activeSession ? activeSession.queueState : "idle");
    setPlayerData("queue-track-ids", activeSession ? activeSession.queue.map(function (track) {
      return track.id;
    }).join(",") : "");
    setPlayerData("queue-index", sessionActive && activeSession.queue.length > 0
      ? String(activeSession.index)
      : "");
    setPlayerData("queue-exhausted", activeSession && activeSession.queueState === "exhausted"
      ? "true"
      : "false");
    setPlayerData("up-next-state", activeSession ? activeSession.upNextState : "");
    setPlayerData("up-next-refill-state", activeSession ? activeSession.refillState : "idle");
    setPlayerData("up-next-refill-run-id", activeSession && activeSession.refillRunId !== null
      ? String(activeSession.refillRunId)
      : "");
    setPlayerData("genre-continuation-state", activeSession ? activeSession.genreState : "idle");
    setPlayerData("genre-anchor-track-id", activeSession && activeSession.genreAnchorTrackId !== null
      ? String(activeSession.genreAnchorTrackId)
      : "");
    setPlayerData("listened-ms", currentTrackPlayback
      ? String(currentTrackPlayback.listenedMs)
      : "0");
    setPlayerData("full-listen-state", currentTrackPlayback
      ? currentTrackPlayback.fullListenState
      : "none");
    if (queueSummary) {
      queueSummary.textContent = sessionActive
        ? "Queue " + (activeSession.index + 1) + " of " + activeSession.queue.length +
          " · " + activeSession.queueState
        : "Queue details appear during playback.";
    }
    syncQueueDrawer();
    syncCandidateMixUI();
  }

  function isCurrentSession(session, generation) {
    return activeSession === session && session.generation === generation;
  }

  function retryableStatus(status) {
    return status === 408 || status === 429 || status >= 500;
  }

  // The request body is serialized once. Every retry therefore has identical
  // IDs, evidence, and first-crossing timestamp, as required by the API.
  function requestWithRetry(path, method, payload, onRetry, maxRetries) {
    var body = JSON.stringify(payload);
    var attempt = 0;
    return new Promise(function (resolve, reject) {
      function scheduleRetry() {
        if (Number.isFinite(maxRetries) && attempt >= maxRetries) {
          reject(new Error(method + " " + path + " exhausted its retry budget"));
          return;
        }
        attempt += 1;
        var delay = Math.min(10000, 250 * Math.pow(2, attempt - 1));
        if (onRetry) {
          onRetry(attempt);
        }
        window.setTimeout(send, delay);
      }

      function send() {
        fetch(path, {
          method: method,
          headers: { "Content-Type": "application/json" },
          body: body,
          keepalive: true,
        }).then(function (response) {
          if (response.ok) {
            response.json().then(resolve, reject);
          } else if (retryableStatus(response.status)) {
            scheduleRetry();
          } else {
            reject(new Error(method + " " + path + " returned HTTP " + response.status));
          }
        }, scheduleRetry);
      }

      send();
    });
  }

  function markMixSaved(generationKey, mixId) {
    document.querySelectorAll("[data-mix-generation-key]").forEach(function (trigger) {
      if (trigger.getAttribute("data-mix-generation-key") === generationKey) {
        trigger.setAttribute("data-mix-id", String(mixId));
      }
    });
    if (player && typeof CustomEvent === "function") {
      player.dispatchEvent(new CustomEvent("player:mixsaved", {
        bubbles: true,
        detail: { generationKey: generationKey, mixId: mixId },
      }));
    }
  }

  function saveMixCandidate(generationKey, trackId) {
    var cached = mixCandidateSaves[generationKey];
    if (cached && cached.trackId === trackId) {
      return cached.promise;
    }
    var payload = { generation_key: generationKey, track_id: trackId };
    var promise = requestWithRetry("/api/mix-candidates/save", "POST", payload, null, 2).then(function (result) {
      markMixSaved(generationKey, result.mix_id);
      return result;
    });
    mixCandidateSaves[generationKey] = { trackId: trackId, promise: promise };
    promise.catch(function () {
      if (mixCandidateSaves[generationKey] &&
          mixCandidateSaves[generationKey].promise === promise) {
        delete mixCandidateSaves[generationKey];
      }
    });
    return promise;
  }

  function syncCandidateMixUI() {
    var session = activeSession;
    var dedicated = Boolean(session && session.active && session.candidateMixGenerationKey);
    var state = dedicated ? session.candidateMixSaveState : "not-applicable";
    var failedOnce = Boolean(dedicated && session.candidateMixFailedOnce);
    var unrecorded = dedicated ? session.unrecordedFullListenCount : 0;
    setPlayerData("candidate-mix-save-state", state);
    setPlayerData("unrecorded-full-listen-count", String(unrecorded || 0));

    if (mixSaveWarning) {
      mixSaveWarning.hidden = !dedicated || (state !== "failed" && !(state === "pending" && failedOnce));
    }
    if (mixSaveWarningText) {
      mixSaveWarningText.textContent = "Mix not saved; listening history paused";
    }
    if (mixSaveRetry) {
      mixSaveRetry.hidden = !dedicated || (state !== "failed" && !(state === "pending" && failedOnce));
      mixSaveRetry.disabled = state === "pending";
    }
    if (!mixSaveStatus) {
      return;
    }
    var message = "";
    if (dedicated && state === "pending") {
      message = failedOnce
        ? "Saving Mix; listening history remains paused…"
        : "Saving Mix; listening history is paused…";
    } else if (dedicated && state === "failed" && unrecorded > 0) {
      message = "Full Listens while the Mix is unsaved are unrecorded.";
    } else if (dedicated && state === "saved" && unrecorded > 0) {
      message = "Mix saved; listening history resumed. Earlier Full Listens remain unrecorded.";
    }
    mixSaveStatus.textContent = message;
    mixSaveStatus.hidden = !message;
    if (dedicated && state === "pending") {
      mixSaveStatus.setAttribute("aria-busy", "true");
    } else {
      mixSaveStatus.removeAttribute("aria-busy");
    }
  }

  function markFullListenUnrecorded(session, playback) {
    if (playback.fullListenState !== "unrecorded") {
      session.unrecordedFullListenCount += 1;
    }
    playback.fullListenCaptured = true;
    playback.fullListenState = "unrecorded";
  }

  function failDedicatedCandidateSave(session) {
    session.candidateMixSaved = false;
    session.candidateMixSaveState = "failed";
    session.candidateMixFailedOnce = true;
    session.candidateMixSavePromise = null;
    var pending = session.pendingFullListens;
    session.pendingFullListens = [];
    pending.forEach(function (record) {
      markFullListenUnrecorded(session, record.playback);
    });
    if (activeSession === session) {
      syncSessionData();
    }
  }

  function saveDedicatedCandidateMix(session, generationKey, trackId) {
    if (session.candidateMixSaveState === "pending" || session.candidateMixSaved) {
      return session.candidateMixSavePromise;
    }
    session.candidateMixGenerationKey = generationKey;
    session.candidateMixTrackId = trackId;
    session.candidateMixSaveState = "pending";
    session.candidateMixSaved = false;
    if (activeSession === session) {
      syncSessionData();
    }
    var promise = saveMixCandidate(generationKey, trackId);
    session.candidateMixSavePromise = promise;
    promise.then(function (result) {
      var mixId = Number(result.mix_id);
      if (!Number.isFinite(mixId) || mixId <= 0 || session.fullListenStarted) {
        // Full Listen submission is gated below, so fullListenStarted here would
        // indicate a broken invariant. Fail closed rather than rewriting a
        // fingerprint or silently retaining provisional Track attribution.
        failDedicatedCandidateSave(session);
        return;
      }
      // Finalize selection before releasing any deferred listen. Every payload
      // flushed below therefore has the saved Mix in its Session fingerprint.
      session.selection = { kind: "mix", id: mixId };
      session.candidateMixSaved = true;
      session.candidateMixSaveState = "saved";
      session.candidateMixFailedOnce = false;
      session.candidateMixSavePromise = null;
      if (activeSession === session) {
        syncSessionData();
      }
      flushPendingFullListens(session);
    }, function () {
      failDedicatedCandidateSave(session);
    });
    return promise;
  }

  function retryCandidateMixSave() {
    var session = activeSession;
    if (!session || !session.active || !session.candidateMixGenerationKey ||
        session.candidateMixSaveState === "pending" || session.candidateMixSaved) {
      return;
    }
    return saveDedicatedCandidateMix(
      session,
      session.candidateMixGenerationKey,
      session.candidateMixTrackId || session.startingTrackId
    );
  }

  function saveCandidateForConfirmedPlayback() {
    var playback = currentTrackPlayback;
    var session = activeSession;
    if (!playback || !session || !session.active || session.queueState !== "ready" ||
        playback.mixSaveRequested || !playback.mixGenerationKey ||
        audio.paused || audio.ended || audio.error || audio.readyState < 3) {
      return;
    }
    // A playing event with live, ready media is the first confirmed playback.
    // Incomplete Session setup, blocked play promises, and missing/failed audio
    // never reach this boundary and therefore cannot save an ephemeral Candidate.
    playback.mixSaveRequested = true;
    if (session.candidateMixGenerationKey) {
      // Dedicated Play Mix has one Session-wide save gate. A failure is retried
      // only by its visible Retry control, never silently by a later Queue Track.
      if (session.candidateMixSaveState === "idle") {
        saveDedicatedCandidateMix(session, playback.mixGenerationKey, playback.trackId);
      }
      return;
    }

    // Individual Candidate Track buttons intentionally remain Track selections.
    // Their independent Candidate save neither adopts a Mix nor pauses history.
    saveMixCandidate(playback.mixGenerationKey, playback.trackId).catch(function () {
      if (currentTrackPlayback === playback) {
        playback.mixSaveRequested = false;
      }
    });
  }

  function submitFullListen(session, record) {
    var playback = record.playback;
    if (session.candidateMixGenerationKey && !session.candidateMixSaved) {
      // Defense in depth: no caller can finalize the provisional fingerprint.
      if (session.candidateMixSaveState === "failed") {
        markFullListenUnrecorded(session, playback);
      } else {
        playback.fullListenState = "pending";
        session.pendingFullListens.push(record);
      }
      if (activeSession === session) {
        syncSessionData();
      }
      return;
    }

    playback.fullListenState = "recording";
    // Selection is final before this fingerprint boundary. Dedicated Candidate
    // Play Mix reaches here only after saveDedicatedCandidateMix adopts the Mix.
    session.fullListenStarted = true;
    var payload = {
      session: {
        selection: {
          kind: session.selection.kind,
          id: session.selection.id,
        },
        starting_track_id: session.startingTrackId,
        starting_track_playback_id: session.startingTrackPlaybackId,
        started_at: session.startedAt,
      },
      track_id: record.trackId,
      duration_ms: record.durationMs,
      listened_ms: record.listenedMs,
      position_ms: record.positionMs,
      crossed_at: record.crossedAt,
    };
    var path = "/api/playback-sessions/" + encodeURIComponent(session.id) +
      "/track-playbacks/" + encodeURIComponent(playback.id) + "/full-listen";
    if (activeSession === session) {
      syncSessionData();
    }
    requestWithRetry(path, "PUT", payload, function () {
      playback.fullListenState = "retrying";
      if (currentTrackPlayback === playback) {
        syncSessionData();
      }
    }).then(function (result) {
      playback.fullListenState = "recorded";
      if (currentTrackPlayback === playback) {
        syncSessionData();
      }
      if (player && typeof CustomEvent === "function") {
        player.dispatchEvent(new CustomEvent("player:fulllisten", {
          bubbles: true,
          detail: {
            sessionId: session.id,
            trackPlaybackId: playback.id,
            response: result,
          },
        }));
      }
    }, function () {
      playback.fullListenState = "failed";
      if (currentTrackPlayback === playback) {
        syncSessionData();
      }
    });
  }

  function flushPendingFullListens(session) {
    if (!session.candidateMixSaved || session.candidateMixSaveState !== "saved") {
      return;
    }
    var pending = session.pendingFullListens;
    session.pendingFullListens = [];
    pending.forEach(function (record) {
      submitFullListen(session, record);
    });
  }

  function captureFullListen() {
    var playback = currentTrackPlayback;
    var session = activeSession;
    if (!playback || !session || !session.active || playback.fullListenCaptured) {
      return;
    }
    var reported = reportedDurationMs();
    var qualifying = qualifyingDurationMs();
    var threshold = Math.ceil(qualifying / 2);
    if (reported <= 0 || qualifying <= 0 || playback.listenedMs < threshold) {
      return;
    }

    // Capture first-crossing evidence once, even when submission must wait.
    // Later samples cannot rewrite crossed_at/listened_ms in the idempotency
    // payload while a slow Candidate save is outstanding.
    playback.fullListenCaptured = true;
    var record = {
      playback: playback,
      trackId: currentTrack.id,
      durationMs: reported,
      listenedMs: playback.listenedMs,
      positionMs: Math.min(currentPositionMs(), reported),
      crossedAt: new Date().toISOString(),
    };
    if (session.candidateMixGenerationKey && !session.candidateMixSaved) {
      if (session.candidateMixSaveState === "failed") {
        markFullListenUnrecorded(session, playback);
      } else {
        playback.fullListenState = "pending";
        session.pendingFullListens.push(record);
      }
      syncSessionData();
      return;
    }
    submitFullListen(session, record);
  }

  function sampleAccumulator(finalSample, positionOverride) {
    var playback = currentTrackPlayback;
    if (!playback) {
      return;
    }
    var hasBoundaryPosition = Number.isFinite(positionOverride);
    var position = hasBoundaryPosition
      ? Math.max(0, Math.round(positionOverride))
      : currentPositionMs();
    // An explicit boundary position is captured before a seek/reset. Normal
    // samples still require continuous, unbuffered, advancing playback.
    var canSample = playback.accumulating && !playback.buffering &&
      (hasBoundaryPosition || (!seeking && !audio.seeking));
    var delta = 0;
    if (canSample && (finalSample || (!audio.paused && !audio.ended))) {
      delta = position - playback.lastPositionMs;
      if (delta > 0) {
        // Only advancing media position counts. Wall-clock time and playback
        // rate never contribute directly; repeated positive passages do count.
        playback.listenedMs += delta;
      } else {
        delta = 0;
      }
    }
    playback.lastPositionMs = position;
    if (!finalSample && (audio.paused || audio.ended || seeking || audio.seeking)) {
      playback.accumulating = false;
    }
    if (delta > 0) {
      syncSessionData();
    }
    if (delta > 0 || finalSample) {
      captureFullListen();
    }
  }

  function finishContentSample(positionOverride) {
    var playback = currentTrackPlayback;
    if (!playback) {
      return;
    }
    var position = Number.isFinite(positionOverride)
      ? positionOverride
      : (seeking || audio.seeking ? playback.lastPositionMs : currentPositionMs());
    if (playback.accumulating && !playback.buffering) {
      // Capture the old, valid media position before clearing the boundary.
      // During a native seek, lastPositionMs is the latest pre-seek frame;
      // the destination reported by audio.currentTime is never sampled.
      sampleAccumulator(true, position);
    }
    playback.accumulating = false;
    // Also flush evidence that crossed on an earlier sample but could not yet
    // be submitted (for example, while duration metadata was unavailable).
    captureFullListen();
  }

  function installCurrentTimeBoundary() {
    if (typeof HTMLMediaElement === "undefined") {
      return;
    }
    var descriptor = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, "currentTime");
    if (!descriptor || !descriptor.get || !descriptor.set) {
      return;
    }
    [audioElA, audioElB].forEach(function (el) {
      if (!el) {
        return;
      }
      try {
        Object.defineProperty(el, "currentTime", {
          configurable: true,
          enumerable: descriptor.enumerable,
          get: function () {
            return descriptor.get.call(el);
          },
          set: function (value) {
            // Only the active element participates in listen tracking.
            // The pre-buffer element's currentTime is never sampled.
            if (el !== audio) {
              descriptor.set.call(el, value);
              return;
            }
            // The native setter changes the official playback position before
            // firing seeking. Sample the old position first so a threshold
            // crossed since the last timer/frame is not lost or replaced by the
            // seek destination. All player and script-initiated seeks use this
            // boundary; native seeking below retains the latest pre-seek frame.
            if (!seeking && !audio.seeking) {
              finishContentSample(currentPositionMs());
            }
            if (currentTrackPlayback) {
              currentTrackPlayback.accumulating = false;
            }
            seeking = true;
            descriptor.set.call(el, value);
          },
        });
      } catch (error) {
        // Browsers that do not allow an instance override still use the explicit
        // slider/reset/unload boundaries and pre-seek animation-frame sample.
      }
    });
  }

  installCurrentTimeBoundary();

  function formatTime(value) {
    if (!Number.isFinite(value) || value < 0) {
      return "--:--";
    }

    var totalSeconds = Math.floor(value);
    var hours = Math.floor(totalSeconds / 3600);
    var minutes = Math.floor((totalSeconds % 3600) / 60);
    var seconds = String(totalSeconds % 60);
    if (seconds.length < 2) {
      seconds = "0" + seconds;
    }

    if (hours > 0) {
      return hours + ":" + String(minutes).padStart(2, "0") + ":" + seconds;
    }
    return minutes + ":" + seconds;
  }

  function clearError() {
    if (errorLabel) {
      errorLabel.textContent = "";
      errorLabel.hidden = true;
    }
  }

  function defaultStatusMessage(state) {
    var title = currentTrack ? currentTrack.title : "";
    var messages = {
      idle: "",
      loading: currentTrack ? "Loading " + title + "…" : "Loading Track…",
      playing: currentTrack ? "Playing " + title : "Playing",
      paused: currentTrack ? "Paused " + title : "Paused",
      ended: currentTrack ? "Ended " + title : "Ended",
      error: currentTrack ? "Playback error — " + title : "Playback error",
    };
    return messages[state] === undefined ? state : messages[state];
  }

  function setPlaybackState(state, message) {
    if (["idle", "loading", "playing", "paused", "ended", "error"].indexOf(state) === -1) {
      return;
    }
    var previousState = playbackState;
    var nextMessage = message || defaultStatusMessage(state);
    playbackState = state;
    if (player) {
      player.setAttribute("data-playback-state", state);
    }
    if (statusLabel && statusLabel.textContent !== nextMessage) {
      statusLabel.textContent = nextMessage;
    }
    syncPlayerHeight();
    if (player && previousState !== state && typeof CustomEvent === "function") {
      player.dispatchEvent(
        new CustomEvent("player:statuschange", {
          bubbles: true,
          detail: {
            state: state,
            previousState: previousState,
            track: currentTrack
              ? {
                  id: currentTrack.id,
                  title: currentTrack.title,
                  artists: currentTrack.artists,
                  album: currentTrack.album,
                }
              : null,
            positionMs: currentPositionMs(),
            durationMs: currentDurationMs(),
            sessionId: activeSession && activeSession.active ? activeSession.id : null,
            trackPlaybackId: currentTrackPlayback ? currentTrackPlayback.id : null,
            listenedMs: currentTrackPlayback ? currentTrackPlayback.listenedMs : 0,
            queueIndex: activeSession ? activeSession.index : null,
            queueLength: activeSession ? activeSession.queue.length : 0,
          },
        })
      );
    }
  }

  function showError(message) {
    if (currentTrackPlayback) {
      finishContentSample(currentTrackPlayback.lastPositionMs);
    }
    seeking = false;
    if (errorLabel) {
      errorLabel.textContent = message;
      errorLabel.hidden = false;
    }
    var title = currentTrack ? currentTrack.title : "Track";
    setPlaybackState("error", "Playback error — " + title + ": " + message);
  }

  function syncTrackIdentity() {
    var title = currentTrack ? currentTrack.title : "";
    var artists = currentTrack ? currentTrack.artists || "" : "";
    var album = currentTrack ? currentTrack.album || "" : "";
    if (trackLabel) {
      trackLabel.textContent = title;
    }
    if (artistsLabel) {
      artistsLabel.textContent = artists;
      artistsLabel.hidden = !artists;
    }
    if (albumLabel) {
      albumLabel.textContent = album;
      albumLabel.hidden = !album;
    }
  }

  function updateProgress(position) {
    var current =
      typeof position === "number" && Number.isFinite(position)
        ? Math.max(0, position)
        : Number.isFinite(audio.currentTime)
          ? Math.max(0, audio.currentTime)
          : 0;
    var total = duration();
    if (timeLabel) {
      timeLabel.textContent =
        formatTime(current) + " / " + (total === null ? "--:--" : formatTime(total));
      timeLabel.setAttribute("aria-label", "Playback time: " + timeLabel.textContent);
    }

    if (!seek) {
      return;
    }

    seek.setAttribute(
      "aria-label",
      currentTrack ? "Seek " + currentTrack.title : "Seek"
    );
    if (total !== null && total > 0) {
      seek.max = String(total);
      if (!seeking) {
        seek.value = String(Math.min(current, total));
      }
      seek.setAttribute(
        "aria-valuetext",
        formatTime(Number(seek.value)) + " elapsed of " + formatTime(total)
      );
    } else {
      seek.max = "100";
      if (!seeking) {
        seek.value = "0";
      }
      seek.setAttribute(
        "aria-valuetext",
        currentTrack ? "Duration unavailable" : ""
      );
    }

    seek.disabled =
      !hasTrack() || !activeSession || !activeSession.active ||
      activeSession.queueState !== "ready" || !currentTrackPlayback ||
      playbackState === "error" || total === null || total <= 0;
  }

  function syncTrackRows() {
    var buttons = document.querySelectorAll("[data-play-track]");
    Array.prototype.forEach.call(buttons, function (button, index) {
      var isCurrent = Boolean(currentTrack &&
        Number(button.getAttribute("data-track-id")) === currentTrack.id);
      var row = button.closest("li");
      var stateContainer = row || button.parentNode;
      var stateLabel = button._playbackStateLabel || null;
      var describedBy = button.getAttribute("aria-describedby");
      // HTMX history restores HTML, not JavaScript expando properties. Recover
      // the persisted label within this row so Back/Forward cannot duplicate it.
      if (!stateLabel && stateContainer && describedBy) {
        var existingLabels = stateContainer.querySelectorAll("[data-track-playback-state]");
        for (var labelIndex = 0; labelIndex < existingLabels.length; labelIndex += 1) {
          if (existingLabels[labelIndex].id === describedBy) {
            stateLabel = existingLabels[labelIndex];
            button._playbackStateLabel = stateLabel;
            break;
          }
        }
      }
      if (!isCurrent) {
        button.removeAttribute("aria-current");
        button.removeAttribute("aria-describedby");
        button.removeAttribute("data-playback-state");
        if (row) {
          row.removeAttribute("data-current-track");
          row.removeAttribute("data-playback-state");
        }
        if (stateLabel) {
          stateLabel.parentNode.removeChild(stateLabel);
          button._playbackStateLabel = null;
        }
        return;
      }

      var stateText = {
        idle: "Current Track",
        loading: "Loading",
        playing: "Playing",
        paused: "Paused",
        ended: "Ended",
        error: "Playback error",
      }[playbackState] || "Current Track";
      button.setAttribute("aria-current", "true");
      button.setAttribute("data-playback-state", playbackState);
      if (row) {
        row.setAttribute("data-current-track", "true");
        row.setAttribute("data-playback-state", playbackState);
      }
      if (!stateLabel) {
        stateLabel = document.createElement("span");
        stateLabel.className = "track-playback-state";
        stateLabel.setAttribute("data-track-playback-state", "");
        // Album rows are CSS grids. Keep the badge inside their existing
        // metadata cell rather than adding a fourth grid item.
        var stateParent = row ? row.querySelector(".track-meta") : null;
        (stateParent || stateContainer).appendChild(stateLabel);
        button._playbackStateLabel = stateLabel;
      }
      stateLabel.id = "track-playback-state-" + index;
      stateLabel.textContent = stateText;
      button.setAttribute("aria-describedby", stateLabel.id);
    });
  }

  function syncControls() {
    var selected = hasTrack();
    var action = "Play";
    if (selected && playbackState === "error") {
      action = "Retry";
    } else if (selected && playbackState === "ended") {
      action = "Replay";
    } else if (selected && !audio.paused) {
      action = "Pause";
    }
    var replayAvailable = Boolean(selected && playbackState === "ended" &&
      activeSession && !activeSession.active && activeSession.queueState === "exhausted");
    toggle.disabled = !selected || (!currentTrackPlayback && !replayAvailable) ||
      Boolean(activeSession && activeSession.active && activeSession.queueState === "refilling");
    toggle.setAttribute("data-action", action);
    toggle.querySelectorAll("[data-player-icon]").forEach(function (icon) {
      var visibleIcon = action === "Pause" ? "pause" : "play";
      icon.toggleAttribute(
        "hidden",
        icon.getAttribute("data-player-icon") !== visibleIcon
      );
    });
    toggle.setAttribute(
      "aria-label",
      action + (currentTrack ? " " + currentTrack.title : "")
    );
    if (skipToggle) {
      var canSkip = Boolean(activeSession && activeSession.active &&
        activeSession.queueState === "ready" && currentTrackPlayback);
      skipToggle.disabled = !canSkip;
      skipToggle.setAttribute(
        "aria-label",
        currentTrack ? "Skip Track " + currentTrack.title : "Skip Track"
      );
    }
    syncTrackIdentity();
    syncSessionData();

    if (!selected) {
      clearError();
      setPlaybackState("idle");
      updateThumbnail(null);
    }

    updateProgress();
    syncTrackRows();
    syncPlayerHeight();
  }

  function playbackErrorMessage() {
    if (audio.error) {
      switch (audio.error.code) {
        case 2:
          return "The Track file could not be loaded. It may be missing or the connection was interrupted.";
        case 3:
          return "The Track file could not be decoded. It may be damaged.";
        case 4:
          return "The Track file is unavailable or its codec is not supported by this browser.";
      }
    }
    return "This Track cannot be played. The file may be unavailable or the browser may not support its codec.";
  }

  function playbackFailed(error) {
    if (error && error.name === "AbortError") {
      if (audio.paused && !audio.ended && playbackState !== "error") {
        setPlaybackState("paused");
      }
    } else if (error && error.name === "NotAllowedError") {
      setPlaybackState(
        "paused",
        currentTrack
          ? "Paused — " + currentTrack.title + "; press Play to start"
          : "Paused; press Play to start"
      );
    } else {
      showError(playbackErrorMessage());
    }
    syncControls();
  }

  function startPlayback() {
    if (!currentTrack || !currentTrackPlayback || !activeSession ||
        !activeSession.active || activeSession.queueState !== "ready") {
      return;
    }
    playbackGeneration += 1;
    var generation = playbackGeneration;
    clearError();
    setPlaybackState("loading");
    if (audio.error) {
      audio.load();
    }

    var playback;
    try {
      playback = audio.play();
    } catch (error) {
      if (generation === playbackGeneration) {
        playbackFailed(error);
      }
      return;
    }
    if (playback && typeof playback.catch === "function") {
      playback.catch(function (error) {
        if (generation === playbackGeneration) {
          playbackFailed(error);
        }
      });
    }
  }

  function trackFromTrigger(trigger) {
    var id = Number(trigger.getAttribute("data-track-id"));
    var total = Number(trigger.getAttribute("data-track-duration-ms"));
    return {
      id: id,
      url: trigger.getAttribute("data-track-url"),
      title: trigger.getAttribute("data-track-title") || "Track",
      artists: trigger.getAttribute("data-track-artists") || "",
      album: trigger.getAttribute("data-track-album") || "",
      durationMs: Number.isFinite(total) && total >= 0 ? total : 0,
      albumPlaceholder: trigger.getAttribute("data-album-placeholder") || "",
      mixGenerationKey: trigger.getAttribute("data-mix-generation-key") || null,
    };
  }

  function trackFromPreparedCandidate(track) {
    return {
      id: Number(track.id),
      url: track.audio_url,
      title: track.title || "Track",
      artists: track.artist_names || "",
      album: track.album_title || "",
      durationMs: Number(track.duration_ms) || 0,
      albumPlaceholder: track.album_placeholder_svg || "",
      mixGenerationKey: null,
    };
  }

  function validTrack(track) {
    return track && Number.isFinite(track.id) && track.id > 0 && Boolean(track.url);
  }

  function uniqueTracks(tracks) {
    var seen = Object.create(null);
    return tracks.filter(function (track) {
      if (!validTrack(track) || seen[track.id]) {
        return false;
      }
      seen[track.id] = true;
      return true;
    });
  }

  function contextTracks(container) {
    if (!container) {
      return [];
    }
    return Array.prototype.map.call(
      container.querySelectorAll("[data-play-track]"),
      trackFromTrigger
    ).filter(validTrack);
  }

  function finishSession(queueState) {
    finishContentSample();
    if (activeSession) {
      activeSession.active = false;
      activeSession.queue = [];
      activeSession.queueState = queueState;
      activeSession.upNextState = "closed";
    }
    // Exhaustion is a hard playback boundary for both natural ends and
    // explicit skips. In particular, skipping the final Track must not leave
    // the old media playing after its Session and Queue have been destroyed.
    playbackGeneration += 1;
    if (!audio.paused) {
      ignoreNextPause = true;
      audio.pause();
    }
    clearPrebuffer();
    seeking = false;
    currentTrackPlayback = null;
    syncControls();
  }

  function loadQueueTrack(index, trackPlaybackId, options, thumbnailUpdated) {
    var session = activeSession;
    if (!session || !session.active || session.queueState !== "ready" ||
        index < 0 || index >= session.queue.length) {
      return;
    }
    session.index = index;
    currentTrack = session.queue[index];
    currentTrackPlayback = {
      id: trackPlaybackId,
      trackId: currentTrack.id,
      mixGenerationKey: options.mixGenerationKey || currentTrack.mixGenerationKey || null,
      mixSaveRequested: false,
      listenedMs: 0,
      lastPositionMs: 0,
      reportedDurationMs: 0,
      accumulating: false,
      buffering: true,
      fullListenCaptured: false,
      fullListenState: "none",
    };
    rememberGenreTrack(session, currentTrack.id);
    seeking = false;
    clearError();
    if (!thumbnailUpdated) {
      updateThumbnail(currentTrack);
    }
    syncTrackIdentity();
    setPlaybackState("loading");
    syncControls();
    updateProgress(0);

    playbackGeneration += 1;

    // Use the pre-buffered element when it holds this exact track. The swap
    // makes the already-loading element active, eliminating the cold start.
    // Track ID is the authoritative identity; src URLs are normalized by the
    // browser (relative → absolute) so direct string comparison is unreliable.
    var prebufferedId = prebufferAudio
      ? prebufferAudio.getAttribute("data-prebuffer-track-id")
      : null;
    if (prebufferAudio && prebufferedId === String(currentTrack.id) &&
        prebufferAudio.getAttribute("src")) {
      swapAudioElements();
    } else {
      clearPrebuffer();
      audio.src = currentTrack.url;
      audio.load();
    }
    startPlayback();

    // Pre-buffer the next Queue track while this one plays.
    prebufferNextTrack(session, index);

    if (session.genreActive) {
      prefetchGenreContinuation(session, session.generation);
    }
  }

  function advanceQueue() {
    var session = activeSession;
    if (!session || !session.active) {
      return;
    }
    if (session.queueState === "refilling") {
      return session.genreActive ? session.genrePromise : session.refillPromise;
    }
    finishContentSample();
    var nextIndex = session.index + 1;
    if (nextIndex < session.queue.length) {
      if (!audio.paused) {
        ignoreNextPause = true;
        audio.pause();
      }
      loadQueueTrack(nextIndex, createPlaybackId("playback"), {});
      return;
    }

    if (session.upNextState === "ready" && session.refillState === "idle" &&
        session.refillRunId !== null && session.refillAfterPosition !== null &&
        currentTrackPlayback !== null) {
      refillExhaustedQueue(session, session.generation);
      return;
    }

    // Only after every selected/prepared Queue boundary has been exhausted do
    // we enter the separate, metadata-genre continuation phase.
    return continuePastQueue(session);
  }

  function finishPreparedQueue(session, generation, anchorTrackId, response) {
    if (!isCurrentSession(session, generation) || !session.active ||
        session.queueState !== "ready" || session.genreActive) {
      return;
    }
    if (!response || Number(response.anchor_track_id) !== anchorTrackId ||
        response.status !== "ready" || !Array.isArray(response.candidates)) {
      session.upNextState = "fallback";
      syncSessionData();
      return;
    }

    var candidates;
    try {
      // Convert the complete response before changing the Queue so malformed
      // data cannot leave a partially appended prepared prefix.
      candidates = response.candidates.map(trackFromPreparedCandidate);
    } catch (error) {
      session.upNextState = "fallback";
      syncSessionData();
      return;
    }

    // Prepared order is authoritative. Filter the anchor, selected context,
    // every already-queued Track (including skipped Tracks), and duplicates
    // without sorting or otherwise reordering the remaining candidates.
    var queued = Object.create(null);
    session.queue.forEach(function (track) {
      queued[track.id] = true;
    });
    queued[anchorTrackId] = true;
    candidates.forEach(function (track) {
      if (!validTrack(track) || queued[track.id]) {
        return;
      }
      queued[track.id] = true;
      session.queue.push(track);
    });
    session.refillRunId = Number.isInteger(response.refill_run_id) && response.refill_run_id > 0
      ? response.refill_run_id
      : null;
    session.refillAfterPosition = Number.isInteger(response.refill_after_position) &&
      response.refill_after_position >= -1
      ? response.refill_after_position
      : null;
    session.upNextState = "ready";
    syncSessionData();
  }

  function readPreparedUpNext(session, generation, anchorTrackId) {
    var path = "/api/tracks/" + encodeURIComponent(anchorTrackId) + "/up-next";
    fetch(path, { headers: { "Accept": "application/json" } }).then(function (response) {
      if (!response.ok) {
        throw new Error("Prepared Up Next returned HTTP " + response.status);
      }
      return response.json();
    }).then(function (response) {
      finishPreparedQueue(session, generation, anchorTrackId, response);
    }).catch(function () {
      if (!isCurrentSession(session, generation) || !session.active ||
          session.queueState !== "ready" || session.genreActive) {
        return;
      }
      // Missing, stale, pending, unavailable, malformed, and failed reads all
      // retain the immediate context-only fallback. Never rank on the click path.
      session.upNextState = "fallback";
      syncSessionData();
    });
  }

  function cancelRefill(session) {
    if (!session) {
      return;
    }
    if (session.refillState === "pending") {
      session.refillState = "cancelled";
    }
    if (session.refillController) {
      session.refillController.abort();
      session.refillController = null;
    }
  }

  function refillFailed(session, generation) {
    if (!isCurrentSession(session, generation) || !session.active ||
        session.queueState !== "refilling") {
      return;
    }
    session.refillState = "failed";
    session.refillController = null;
    var title = currentTrack ? currentTrack.title : "Track";
    // The final content sample was captured before exhaustion. End cleanly and
    // leave Replay available; most importantly, do not schedule another request.
    finishSession("exhausted");
    session.upNextState = "failed";
    if (errorLabel) {
      errorLabel.textContent =
        "Could not prepare more Up Next candidates. Listening history was preserved.";
      errorLabel.hidden = false;
    }
    setPlaybackState("ended", "Up Next refill failed — Ended " + title);
    syncControls();
  }

  function finishRefill(session, generation, response) {
    if (!isCurrentSession(session, generation) || !session.active ||
        session.queueState !== "refilling") {
      return;
    }
    if (!response || response.status !== "ready" ||
        response.session_id !== session.id ||
        Number(response.anchor_track_id) !== session.startingTrackId ||
        Number(response.run_id) !== session.refillRunId ||
        Number(response.after_position) !== session.refillAfterPosition ||
        !Number.isInteger(response.next_position) ||
        response.next_position < session.refillAfterPosition ||
        !response.provenance || !response.current_provenance ||
        !Array.isArray(response.candidates)) {
      refillFailed(session, generation);
      return;
    }

    var candidates;
    try {
      // As with the initial prepared read, validate the complete response before
      // changing the Queue so malformed data cannot cause a partial append.
      candidates = response.candidates.map(trackFromPreparedCandidate);
    } catch (error) {
      refillFailed(session, generation);
      return;
    }

    var queued = Object.create(null);
    session.queue.forEach(function (track) {
      queued[track.id] = true;
    });
    queued[session.startingTrackId] = true;
    var appended = [];
    candidates.forEach(function (track) {
      if (!validTrack(track) || queued[track.id]) {
        return;
      }
      queued[track.id] = true;
      appended.push(track);
    });

    session.refillController = null;
    session.refillProvenance = response.provenance;
    if (appended.length === 0) {
      session.refillState = "exhausted";
      return continuePastQueue(session);
    }

    // Prepared order is authoritative. Existing entries and the current index
    // are untouched; only previously unseen Tracks append in response order.
    appended.forEach(function (track) {
      session.queue.push(track);
    });
    session.queueState = "ready";
    session.upNextState = "ready";
    session.refillState = "ready";
    syncSessionData();
    loadQueueTrack(session.index + 1, createPlaybackId("playback"), {});
  }

  function refillExhaustedQueue(session, generation) {
    if (!isCurrentSession(session, generation) || !session.active) {
      return session.refillPromise;
    }
    if (session.refillState !== "idle") {
      return session.refillPromise;
    }
    if (session.queueState !== "ready" || session.upNextState !== "ready" ||
        session.refillRunId === null || session.refillAfterPosition === null) {
      return session.refillPromise;
    }

    // This state and one stored promise are the Session-wide idempotency boundary.
    // Natural ended events, explicit skips, and retries all share this one fetch.
    session.queueState = "refilling";
    session.refillState = "pending";
    var controller = typeof AbortController === "function" ? new AbortController() : null;
    session.refillController = controller;
    var payload = {
      anchor_track_id: session.startingTrackId,
      run_id: session.refillRunId,
      after_position: session.refillAfterPosition,
      exclude_track_ids: session.queue.map(function (track) { return track.id; }),
      queue_index: session.index,
      final_track_playback_id: currentTrackPlayback.id,
    };
    var path = "/api/playback-sessions/" + encodeURIComponent(session.id) + "/up-next/refill";
    var options = {
      method: "POST",
      headers: { "Accept": "application/json", "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    };
    if (controller) {
      options.signal = controller.signal;
    }

    if (!audio.paused) {
      ignoreNextPause = true;
      audio.pause();
    }
    clearError();
    setPlaybackState(audio.ended ? "ended" : "paused",
      "Preparing more Up Next — " + (currentTrack ? currentTrack.title : "Track"));
    syncControls();

    var promise = fetch(path, options).then(function (response) {
      if (!response.ok) {
        throw new Error("Up Next refill returned HTTP " + response.status);
      }
      return response.json();
    }).then(function (response) {
      finishRefill(session, generation, response);
    }).catch(function () {
      // Abort/new Selection/reload and every late result are invalidated by the
      // Session identity checks. Failure has no retry or polling path.
      refillFailed(session, generation);
    });
    session.refillPromise = promise;
    return promise;
  }

  function rememberGenreTrack(session, trackId) {
    if (!session || !Number.isFinite(trackId) || trackId <= 0) {
      return;
    }
    // A rolling window, not an ever-growing Session Queue. Re-adding an ID
    // moves it to the newest position and keeps the exclusion list unique.
    session.genreHistory = session.genreHistory.filter(function (id) {
      return id !== trackId;
    });
    session.genreHistory.push(trackId);
    if (session.genreHistory.length > 50) {
      session.genreHistory = session.genreHistory.slice(-50);
    }
  }

  function cancelGenreContinuation(session) {
    if (!session) {
      return;
    }
    if (session.genreState === "pending") {
      session.genreState = "cancelled";
    }
    if (session.genreController) {
      session.genreController.abort();
      session.genreController = null;
    }
    session.genrePromise = null;
    session.genrePrefetch = null;
    session.genreBoundaryWaiting = false;
  }

  function continuePastQueue(session) {
    if (!isCurrentSession(session, session.generation) || !session.active) {
      return;
    }
    if (!currentTrack) {
      finishSession("exhausted");
      syncControls();
      return;
    }
    if (!session.genreActive) {
      // Pin the original boundary Track's genres for the whole continuation,
      // rather than allowing each new Track to drift into another genre.
      session.genreActive = true;
      session.genreAnchorTrackId = currentTrack.id;
      session.genreAfterTrackId = currentTrack.id;
      session.genreState = "idle";
      session.upNextState = "exhausted";
    }
    return advanceGenreContinuation(session, session.generation);
  }

  function prefetchGenreContinuation(session, generation) {
    if (!isCurrentSession(session, generation) || !session.active ||
        !session.genreActive || session.queueState !== "ready" ||
        session.genreState !== "idle" || session.genrePrefetch ||
        session.genreAnchorTrackId === null) {
      return session.genrePromise;
    }
    // The audio has already been dispatched. This local indexed lookup runs
    // during the current Track so the next boundary normally has no wait.
    return requestGenreContinuation(session, generation);
  }

  function advanceGenreContinuation(session, generation) {
    if (!isCurrentSession(session, generation) || !session.active ||
        !session.genreActive) {
      return session.genrePromise;
    }
    if (session.genreState === "ready" && session.genrePrefetch) {
      var response = session.genrePrefetch;
      session.genrePrefetch = null;
      session.genrePromise = null;
      session.genreState = "idle";
      session.genreBoundaryWaiting = true;
      session.queueState = "ready";
      return applyGenreResponse(session, generation, response);
    }
    if (session.genreState === "failed") {
      session.genreBoundaryWaiting = true;
      failGenreContinuation(session, generation);
      return session.genrePromise;
    }
    if (session.genreState !== "pending" && session.genreState !== "idle") {
      return session.genrePromise;
    }

    // Natural ends, explicit skips, and player-toggle retries all share the
    // same prefetch/request and become a single boundary wait.
    session.genreBoundaryWaiting = true;
    session.queueState = "refilling";
    if (!audio.paused) {
      ignoreNextPause = true;
      audio.pause();
    }
    setPlaybackState(audio.ended ? "ended" : "paused",
      "Preparing same-genre continuation — " +
        (currentTrack ? currentTrack.title : "Track"));
    syncControls();
    if (session.genreState === "pending") {
      return session.genrePromise;
    }
    return requestGenreContinuation(session, generation);
  }

  function requestGenreContinuation(session, generation) {
    if (session.genreState === "pending") {
      return session.genrePromise;
    }
    var payload = {
      after_track_id: session.genreAfterTrackId,
      exclude_track_ids: session.genreHistory.slice(-50),
    };
    var path = "/api/tracks/" + encodeURIComponent(session.genreAnchorTrackId) +
      "/genre-continuation";
    var controller = typeof AbortController === "function" ? new AbortController() : null;
    var options = {
      method: "POST",
      headers: { "Accept": "application/json", "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    };
    if (controller) {
      options.signal = controller.signal;
    }
    session.genreState = "pending";
    session.genreController = controller;
    session.genrePrefetch = null;
    syncSessionData();

    var promise = fetch(path, options).then(function (response) {
      if (!response.ok) {
        throw new Error("Genre continuation returned HTTP " + response.status);
      }
      return response.json();
    }).then(function (response) {
      return finishGenreRequest(session, generation, response);
    }).catch(function () {
      failGenreContinuation(session, generation);
    });
    session.genrePromise = promise;
    return promise;
  }

  function validGenreResponse(session, response) {
    if (!response || Number(response.anchor_track_id) !== session.genreAnchorTrackId ||
        !Number.isInteger(response.after_track_id) || response.after_track_id < 0 ||
        typeof response.wrapped !== "boolean" ||
        typeof response.exhausted !== "boolean" ||
        !Array.isArray(response.matched_genres)) {
      return false;
    }
    if (response.track === null) {
      return response.exhausted;
    }
    if (response.exhausted || response.matched_genres.length === 0) {
      return false;
    }
    try {
      var track = trackFromPreparedCandidate(response.track);
      return validTrack(track) && Number(response.after_track_id) === track.id;
    } catch (error) {
      return false;
    }
  }

  function finishGenreRequest(session, generation, response) {
    if (!isCurrentSession(session, generation) || !session.active ||
        !session.genreActive || session.genreState !== "pending") {
      return;
    }
    if (!validGenreResponse(session, response)) {
      failGenreContinuation(session, generation);
      return;
    }
    session.genreController = null;
    session.genrePrefetch = response;
    session.genreState = "ready";
    syncSessionData();
    if (session.genreBoundaryWaiting) {
      session.genreBoundaryWaiting = false;
      return advanceGenreContinuation(session, generation);
    }
    return response;
  }

  function applyGenreResponse(session, generation, response) {
    if (!isCurrentSession(session, generation) || !session.active ||
        !session.genreActive) {
      return;
    }
    if (response.track === null) {
      session.genreState = "exhausted";
      session.genrePromise = null;
      finishSession("exhausted");
      setPlaybackState("ended", "Playback Queue exhausted — no more same-genre Tracks — Ended " +
        (currentTrack ? currentTrack.title : "Track"));
      syncControls();
      return;
    }

    var track = trackFromPreparedCandidate(response.track);
    // Independently enforce the rolling window even if a stale or malformed
    // server response slips through; never append a repeated Track.
    if (!validTrack(track) || session.genreHistory.indexOf(track.id) !== -1) {
      failGenreContinuation(session, generation);
      return;
    }
    session.genreAfterTrackId = Number(response.after_track_id);
    // The original Queue is already exhausted. Keep only the current
    // continuation Track visible; genreHistory retains the rolling exclusions.
    session.queue = [track];
    session.index = 0;
    session.queueState = "ready";
    session.genreState = "idle";
    session.genrePromise = null;
    session.genrePrefetch = null;
    session.genreBoundaryWaiting = false;
    syncSessionData();
    loadQueueTrack(0, createPlaybackId("playback"), {});
  }

  function failGenreContinuation(session, generation) {
    if (!isCurrentSession(session, generation) || !session.active ||
        !session.genreActive) {
      return;
    }
    if (!session.genreBoundaryWaiting && !audio.ended) {
      // A background prefetch failure must not interrupt healthy playback.
      // Report it at the boundary instead.
      session.genreController = null;
      session.genrePromise = null;
      session.genrePrefetch = null;
      session.genreState = "failed";
      syncSessionData();
      return;
    }
    session.genreController = null;
    session.genrePromise = null;
    session.genrePrefetch = null;
    session.genreBoundaryWaiting = false;
    session.genreState = "failed";
    finishSession("exhausted");
    if (errorLabel) {
      errorLabel.textContent =
        "Could not prepare same-genre continuation. Listening history was preserved.";
      errorLabel.hidden = false;
    }
    setPlaybackState("ended", "Same-genre continuation failed — Ended " +
      (currentTrack ? currentTrack.title : "Track"));
    syncControls();
  }

  function beginManualSession(selection, context, options) {
    context = uniqueTracks(context);
    if (context.length === 0) {
      showError("The selected context has no playable Tracks.");
      syncControls();
      return;
    }

    finishContentSample();
    if (activeSession) {
      activeSession.active = false;
      cancelRefill(activeSession);
      cancelGenreContinuation(activeSession);
      activeSession.queue = [];
    }
    if (!audio.paused) {
      ignoreNextPause = true;
      audio.pause();
    }

    var generation = ++sessionGeneration;
    var session = {
      id: createPlaybackId("session"),
      selection: { kind: selection.kind, id: Number(selection.id) },
      candidateMixGenerationKey: options.candidateMixGenerationKey || null,
      candidateMixSaved: false,
      candidateMixSaveState: options.candidateMixGenerationKey ? "idle" : "not-applicable",
      candidateMixFailedOnce: false,
      candidateMixTrackId: null,
      candidateMixSavePromise: null,
      pendingFullListens: [],
      unrecordedFullListenCount: 0,
      fullListenStarted: false,
      startingTrackId: context[0].id,
      startingTrackPlaybackId: createPlaybackId("playback"),
      startedAt: new Date().toISOString(),
      queue: context.slice(),
      index: 0,
      queueState: "ready",
      upNextState: options.upNext === false ? "disabled" : "loading",
      refillState: "idle",
      refillPromise: null,
      refillController: null,
      refillRunId: null,
      refillAfterPosition: null,
      refillProvenance: null,
      genreActive: false,
      genreAnchorTrackId: null,
      genreAfterTrackId: 0,
      genreState: "idle",
      genrePromise: null,
      genreController: null,
      genrePrefetch: null,
      genreBoundaryWaiting: false,
      genreHistory: [],
      active: true,
      generation: generation,
    };
    activeSession = session;
    currentTrack = context[0];
    currentTrackPlayback = null;
    seeking = false;
    playbackGeneration += 1;
    clearPrebuffer();
    audio.removeAttribute("src");
    audio.load();
    clearError();
    // Update art before the synchronous loading status event. The initial
    // loadQueueTrack call below receives thumbnailUpdated=true to avoid a
    // duplicate replacement; subsequent Queue loads update normally.
    updateThumbnail(currentTrack);
    syncTrackIdentity();
    setPlaybackState("loading", "Starting " + currentTrack.title);
    syncControls();
    updateProgress(0);

    // Every selection starts its existing context in the original User-action
    // call stack. When enabled, the prepared read may complete the Queue later,
    // but audio and the context-only fallback never wait for it.
    syncSessionData();
    loadQueueTrack(0, session.startingTrackPlaybackId, options, true);
    if (options.upNext !== false) {
      readPreparedUpNext(session, generation, session.startingTrackId);
    }
  }

  document.addEventListener("click", function (event) {
    var target = event.target;
    var trackTrigger = target.closest ? target.closest("[data-play-track]") : null;
    if (trackTrigger) {
      var track = trackFromTrigger(trackTrigger);
      if (!validTrack(track)) {
        return;
      }
      event.preventDefault();
      var trackContext = [track];
      var upNext = true;
      // Dedicated Album page picks continue through the remaining Album order
      // and stop at its boundary instead of appending Up Next candidates.
      var albumContainer = trackTrigger.closest(".album");
      if (albumContainer) {
        var albumTracks = contextTracks(albumContainer);
        var selectedIndex = -1;
        for (var trackIndex = 0; trackIndex < albumTracks.length; trackIndex += 1) {
          if (albumTracks[trackIndex].id === track.id) {
            selectedIndex = trackIndex;
            break;
          }
        }
        if (selectedIndex >= 0) {
          trackContext = albumTracks.slice(selectedIndex);
          upNext = false;
        }
      }
      beginManualSession(
        { kind: "track", id: track.id },
        trackContext,
        { mixGenerationKey: track.mixGenerationKey, upNext: upNext }
      );
      return;
    }

    var albumTrigger = target.closest ? target.closest("[data-play-album]") : null;
    if (albumTrigger) {
      var albumContext = contextTracks(albumTrigger.closest(".album"));
      var albumId = Number(albumTrigger.getAttribute("data-album-id"));
      if (albumContext.length > 0 && albumId > 0) {
        event.preventDefault();
        beginManualSession({ kind: "album", id: albumId }, albumContext, {});
      }
      return;
    }

    var mixTrigger = target.closest ? target.closest("[data-play-mix]") : null;
    if (mixTrigger) {
      var mixContainer = mixTrigger.closest(".mix-detail") ||
        mixTrigger.closest("[data-selected-mix-kind]");
      var mixContext = contextTracks(mixContainer);
      var mixId = Number(mixTrigger.getAttribute("data-mix-id"));
      var mixGenerationKey = mixTrigger.getAttribute("data-mix-generation-key") || null;
      if (mixContext.length > 0 && (mixId > 0 || mixGenerationKey)) {
        event.preventDefault();
        if (mixId > 0) {
          // A Candidate that already has a saved ID is played as that immutable
          // Mix, not as a new Candidate-save workflow.
          mixContext.forEach(function (track) { track.mixGenerationKey = null; });
          beginManualSession({ kind: "mix", id: mixId }, mixContext, {});
        } else {
          // Unsaved Candidates use their first Track until confirmed playback
          // saves the Candidate and supplies its immutable Mix ID.
          beginManualSession(
            { kind: "track", id: mixContext[0].id },
            mixContext,
            {
              mixGenerationKey: mixGenerationKey,
              candidateMixGenerationKey: mixGenerationKey,
            }
          );
        }
      }
    }
  });

  if (mixSaveRetry) {
    mixSaveRetry.addEventListener("click", function () {
      retryCandidateMixSave();
    });
  }

  toggle.addEventListener("click", function () {
    if (!hasTrack()) {
      return;
    }
    if (playbackState === "ended" && activeSession && !activeSession.active) {
      // Replay is a new manual Track pick with new Session/Track Playback IDs,
      // never a resume of the exhausted Session or its destroyed Queue.
      beginManualSession(
        { kind: "track", id: currentTrack.id },
        [currentTrack],
        { mixGenerationKey: currentTrack.mixGenerationKey }
      );
      return;
    }
    if (!activeSession || !activeSession.active || !currentTrackPlayback) {
      return;
    }
    if (audio.ended) {
      advanceQueue();
    } else if (audio.paused) {
      startPlayback();
    } else {
      audio.pause();
    }
  });

  if (skipToggle) {
    skipToggle.addEventListener("click", function () {
      if (!activeSession || !activeSession.active || !currentTrackPlayback) {
        return;
      }
      // Track Skips are deliberately not submitted. Advancing retains the
      // Session and its current Queue, just like a natural media end.
      advanceQueue();
    });
  }

  if (seek) {
    seek.addEventListener("input", function () {
      if (seek.disabled) {
        return;
      }
      // Capture content up to the old position before applying the slider's
      // destination. The native currentTime boundary also covers script seeks.
      finishContentSample(currentPositionMs());
      seeking = true;
      if (currentTrackPlayback) {
        currentTrackPlayback.accumulating = false;
      }
      var position = Number(seek.value);
      if (Number.isFinite(position)) {
        audio.currentTime = position;
        updateProgress(position);
      }
    });
    seek.addEventListener("change", function () {
      if (!audio.seeking) {
        seeking = false;
      }
      updateProgress();
    });
    seek.addEventListener("blur", function () {
      if (!audio.seeking) {
        seeking = false;
      }
      updateProgress();
    });
  }

  addAudioListener("loadstart", function () {
    if (currentTrackPlayback) {
      finishContentSample(currentTrackPlayback.lastPositionMs);
      currentTrackPlayback.buffering = true;
      currentTrackPlayback.lastPositionMs = currentPositionMs();
      if (playbackState !== "paused") {
        setPlaybackState("loading");
      }
      syncControls();
    }
  });
  addAudioListener("play", function () {
    if (currentTrackPlayback) {
      currentTrackPlayback.buffering = audio.readyState < 3;
      currentTrackPlayback.lastPositionMs = currentPositionMs();
      currentTrackPlayback.accumulating = !currentTrackPlayback.buffering && !seeking && !audio.seeking;
    }
    setPlaybackState(audio.readyState >= 3 ? "playing" : "loading");
    syncControls();
  });
  addAudioListener("playing", function () {
    if (currentTrackPlayback) {
      // Open the Candidate save gate before any sample on this same event can
      // cross the Full Listen threshold. Audio has already been dispatched;
      // only attribution/history submission waits for the save.
      saveCandidateForConfirmedPlayback();
      if (currentTrackPlayback.accumulating && !currentTrackPlayback.buffering) {
        sampleAccumulator(false);
      }
      currentTrackPlayback.buffering = false;
      currentTrackPlayback.lastPositionMs = currentPositionMs();
      currentTrackPlayback.accumulating = !seeking && !audio.seeking;
      setPlaybackState("playing");
      syncControls();
    }
  });
  addAudioListener("pause", function () {
    if (ignoreNextPause) {
      ignoreNextPause = false;
      return;
    }
    if (currentTrackPlayback) {
      finishContentSample();
      currentTrackPlayback.lastPositionMs = currentPositionMs();
    }
    if (hasTrack() && audio.paused && !audio.ended && playbackState !== "error") {
      setPlaybackState("paused");
    }
    syncControls();
  });
  addAudioListener("ended", function () {
    if (!audio.ended || !currentTrackPlayback) {
      return;
    }
    advanceQueue();
  });
  addAudioListener("waiting", function () {
    if (currentTrackPlayback && !audio.paused && !audio.ended && !audio.error) {
      finishContentSample();
      currentTrackPlayback.buffering = true;
      currentTrackPlayback.lastPositionMs = currentPositionMs();
      setPlaybackState("loading");
      syncControls();
    }
  });
  addAudioListener("timeupdate", function () {
    if (!seeking) {
      updateProgress();
    }
    sampleAccumulator(false);
  });
  addAudioListener("loadedmetadata", function () {
    var total = duration();
    if (currentTrackPlayback && total !== null && total > 0) {
      currentTrackPlayback.reportedDurationMs = Math.round(total * 1000);
      captureFullListen();
    }
    syncControls();
  });
  addAudioListener("durationchange", function () {
    var total = duration();
    if (currentTrackPlayback && total !== null && total > 0) {
      currentTrackPlayback.reportedDurationMs = Math.round(total * 1000);
      captureFullListen();
    }
    syncControls();
  });
  addAudioListener("ratechange", function () {
    sampleAccumulator(false);
  });
  addAudioListener("seeking", function () {
    if (currentTrackPlayback) {
      // Script seeks were already sampled by the currentTime setter. For a
      // native seek, retain only the latest pre-seek frame; currentTime may
      // already be the destination and must never become listening evidence.
      finishContentSample(currentTrackPlayback.lastPositionMs);
      currentTrackPlayback.lastPositionMs = currentPositionMs();
      updateProgress();
    }
    seeking = true;
  });
  addAudioListener("seeked", function () {
    seeking = false;
    if (currentTrackPlayback) {
      currentTrackPlayback.lastPositionMs = currentPositionMs();
      currentTrackPlayback.buffering = audio.readyState < 3;
      currentTrackPlayback.accumulating = Boolean(activeSession && activeSession.active &&
        activeSession.queueState === "ready") && !audio.paused && !audio.ended &&
        !currentTrackPlayback.buffering;
    }
    syncControls();
  });
  addAudioListener("error", function () {
    if (!currentTrackPlayback) {
      return;
    }
    showError(playbackErrorMessage());
    syncControls();
  });

  // Animation frames provide a recent pre-boundary position; the timer is a
  // background-tab fallback. Neither adds wall time—both sample media position.
  function sampleAnimationFrame() {
    if (currentTrackPlayback && currentTrackPlayback.accumulating) {
      sampleAccumulator(false);
    }
    window.requestAnimationFrame(sampleAnimationFrame);
  }
  if (typeof window.requestAnimationFrame === "function") {
    window.requestAnimationFrame(sampleAnimationFrame);
  }
  window.setInterval(function () {
    if (currentTrackPlayback && currentTrackPlayback.accumulating) {
      sampleAccumulator(false);
    }
  }, 100);

  function finalizeForUnload() {
    if (unloadFinalized) {
      return;
    }
    unloadFinalized = true;
    // Submit any newly crossed threshold before ending the Session. The Full
    // Listen request uses fetch keepalive and retains its idempotency payload.
    finishContentSample();
    playbackGeneration += 1;
    if (activeSession) {
      activeSession.active = false;
      cancelRefill(activeSession);
      cancelGenreContinuation(activeSession);
      activeSession.queue = [];
    }
  }
  window.addEventListener("beforeunload", finalizeForUnload);
  window.addEventListener("pagehide", finalizeForUnload);

  syncControls();
})();
