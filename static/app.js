(function () {
  "use strict";

  var audio = document.getElementById("player-audio");
  var toggle = document.getElementById("player-toggle");
  var trackLabel = document.getElementById("player-track");
  var timeLabel = document.getElementById("player-time");
  var seek = document.getElementById("player-seek");
  var errorLabel = document.getElementById("player-error");
  var thumbnail = document.getElementById("player-thumbnail");
  var navToggle = document.getElementById("nav-toggle");
  var sidebar = document.getElementById("sidebar");
  var sidebarOverlay = document.getElementById("sidebar-overlay");

  // Play buttons carry SVG rendered by Rust. This keeps Unicode initials,
  // hashing, escaping, and colors identical in every placeholder placement.
  function updateThumbnail(albumPlaceholder) {
    if (thumbnail) {
      thumbnail.innerHTML = albumPlaceholder || "";
    }
  }

  var mobileNavigation = window.matchMedia("(max-width: 700px)");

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
  }

  if (typeof mobileNavigation.addEventListener === "function") {
    mobileNavigation.addEventListener("change", syncNavigationViewport);
  } else {
    mobileNavigation.addListener(syncNavigationViewport);
  }
  syncNavigationViewport();

  function syncActiveNavigation() {
    var path = window.location.pathname;
    var section = "home";
    if (path.indexOf("/library") === 0) {
      section = "library";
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
      var active = link.getAttribute("data-nav") === section;
      link.classList.toggle("active", active);
      if (active) {
        link.setAttribute("aria-current", "page");
      } else {
        link.removeAttribute("aria-current");
      }
    });
  }

  function filterArtistCards(input) {
    var query = input.value.trim().toLowerCase();
    var cards = document.querySelectorAll("#artist-grid .artist-card");
    var visible = 0;
    cards.forEach(function (card) {
      var name = (card.getAttribute("data-artist-name") || card.textContent).toLowerCase();
      var matches = name.indexOf(query) !== -1;
      card.hidden = !matches;
      if (matches) {
        visible += 1;
      }
    });
    var emptyMessage = document.getElementById("artist-search-empty");
    if (emptyMessage) {
      emptyMessage.hidden = visible !== 0;
    }
  }

  if (navToggle) {
    navToggle.addEventListener("click", function () {
      setNavigationOpen(!document.body.classList.contains("nav-open"));
    });
  }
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
  document.addEventListener("input", function (event) {
    if (event.target.id === "artist-search") {
      filterArtistCards(event.target);
    }
  });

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

  document.addEventListener("htmx:afterSwap", function () {
    syncScanPanel(document.getElementById("scan-status"));
    syncActiveNavigation();
  });
  document.addEventListener("htmx:pushedIntoHistory", syncActiveNavigation);
  window.addEventListener("popstate", function () {
    setNavigationOpen(false);
    syncActiveNavigation();
  });

  syncScanPanel(document.getElementById("scan-status"));
  syncActiveNavigation();

  if (!audio || !toggle) {
    return;
  }

  var currentTitle = "No Track selected";
  var currentTrack = null;
  var seeking = false;
  var playbackGeneration = 0;
  var startedEmitted = false;
  var completedEmitted = false;
  var lastProgressPositionMs = 0;
  var thresholdProgressSent = false;

  function hasTrack() {
    return Boolean(audio.getAttribute("src"));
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

  function currentDurationMs() {
    var total = duration();
    if (total !== null) {
      return Math.max(0, Math.round(total * 1000));
    }
    return currentTrack && Number.isFinite(currentTrack.durationMs)
      ? currentTrack.durationMs
      : 0;
  }

  function trackIdFromUrl(url) {
    var match = /\/tracks\/(\d+)\/audio/.exec(url);
    return match ? Number(match[1]) : null;
  }

  function emitPlayEvent(eventType, track, positionMs, durationMs) {
    if (!track || !Number.isFinite(track.id) || track.id <= 0) {
      return;
    }
    var total = Number.isFinite(durationMs) ? durationMs : track.durationMs;
    var payload = {
      track_id: track.id,
      event_type: eventType,
      position_ms: Math.max(0, Math.round(Number.isFinite(positionMs) ? positionMs : 0)),
      duration_ms: Math.max(0, Math.round(Number.isFinite(total) ? total : 0)),
    };
    if (track.mixGenerationKey) {
      payload.mix_generation_key = track.mixGenerationKey;
    }
    if (Number.isFinite(track.mixId) && track.mixId > 0) {
      payload.mix_id = track.mixId;
    }
    fetch("/api/play-events", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
      keepalive: true,
    }).catch(function () {
      // Playback must continue if event reporting is unavailable.
    });
  }

  function resetPlaybackFlags() {
    startedEmitted = false;
    completedEmitted = false;
    lastProgressPositionMs = 0;
    thresholdProgressSent = false;
  }

  function markStarted() {
    if (!currentTrack || startedEmitted || completedEmitted) {
      return;
    }
    startedEmitted = true;
    var position = currentPositionMs();
    lastProgressPositionMs = position;
    emitPlayEvent("started", currentTrack, position, currentDurationMs());
  }

  function emitProgress(force) {
    if (!currentTrack || !startedEmitted || completedEmitted) {
      return;
    }
    var position = currentPositionMs();
    var total = currentDurationMs();
    if (total <= 0) {
      return;
    }
    var crossesThreshold = position * 2 >= total;
    var shouldSend =
      force ||
      Math.abs(position - lastProgressPositionMs) >= 5000 ||
      (crossesThreshold && !thresholdProgressSent);
    if (!shouldSend) {
      return;
    }
    emitPlayEvent("progress", currentTrack, position, total);
    lastProgressPositionMs = position;
    if (crossesThreshold) {
      thresholdProgressSent = true;
    }
  }

  function completePlayback() {
    if (!currentTrack || completedEmitted) {
      return;
    }
    markStarted();
    completedEmitted = true;
    emitPlayEvent("completed", currentTrack, currentPositionMs(), currentDurationMs());
  }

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

  function showError(message) {
    if (errorLabel) {
      errorLabel.textContent = message;
      errorLabel.hidden = false;
    }
  }

  function updateProgress(position) {
    if (timeLabel) {
      var current =
        typeof position === "number" && Number.isFinite(position)
          ? position
          : Number.isFinite(audio.currentTime)
            ? audio.currentTime
            : 0;
      var total = duration();
      timeLabel.textContent =
        formatTime(current) + " / " + (total === null ? "--:--" : formatTime(total));
    }

    if (!seek) {
      return;
    }

    var total = duration();
    if (total !== null) {
      seek.max = String(total);
      if (!seeking) {
        var current = Number.isFinite(audio.currentTime) ? audio.currentTime : 0;
        seek.value = String(Math.min(current, total));
      }
      seek.setAttribute(
        "aria-valuetext",
        formatTime(Number(seek.value)) + " of " + formatTime(total)
      );
    } else {
      seek.value = "0";
      seek.removeAttribute("aria-valuetext");
    }

    seek.disabled =
      !hasTrack() ||
      Boolean(audio.error) ||
      Boolean(errorLabel && !errorLabel.hidden) ||
      total === null ||
      total <= 0;
  }

  function syncControls() {
    var selected = hasTrack();
    toggle.disabled = !selected;
    toggle.textContent = selected && !audio.paused ? "Pause" : "Play";

    if (!selected) {
      currentTitle = "No Track selected";
      if (trackLabel) {
        trackLabel.textContent = currentTitle;
      }
      clearError();
      updateThumbnail("");
    }

    updateProgress();
  }

  function playbackFailed(error) {
    if (error && error.name === "AbortError") {
      syncControls();
      return;
    }
    if (error && error.name === "NotAllowedError") {
      if (trackLabel) {
        trackLabel.textContent = currentTitle + " — press Play to start playback";
      }
    } else {
      showError(
        "This Track cannot be played. The file may be unavailable or the browser may not support its codec."
      );
    }
    syncControls();
  }

  function startPlayback() {
    playbackGeneration += 1;
    var generation = playbackGeneration;
    if (audio.error) {
      audio.load();
    }
    clearError();
    if (trackLabel) {
      trackLabel.textContent = currentTitle;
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

  function playTrack(url, title, trackId, durationMs, albumPlaceholder, mixGenerationKey, mixId) {
    var previousTrack = currentTrack;
    if (previousTrack && startedEmitted && !completedEmitted) {
      if (audio.ended) {
        completedEmitted = true;
        emitPlayEvent(
          "completed",
          previousTrack,
          currentPositionMs(),
          currentDurationMs()
        );
      } else {
        emitPlayEvent(
          "skipped",
          previousTrack,
          currentPositionMs(),
          currentDurationMs()
        );
      }
    }

    var id = Number(trackId);
    if (!Number.isFinite(id) || id <= 0) {
      id = trackIdFromUrl(url);
    }
    var total = Number(durationMs);
    currentTrack = {
      id: id,
      url: url,
      title: title || "Track",
      durationMs: Number.isFinite(total) && total >= 0 ? total : 0,
      mixGenerationKey: mixGenerationKey || null,
      mixId: Number(mixId) > 0 ? Number(mixId) : null,
    };
    currentTitle = currentTrack.title;
    updateThumbnail(albumPlaceholder);
    resetPlaybackFlags();
    seeking = false;
    clearError();
    audio.src = url;
    audio.load();
    if (trackLabel) {
      trackLabel.textContent = currentTitle;
    }
    if (timeLabel) {
      timeLabel.textContent = "0:00 / --:--";
    }
    if (seek) {
      seek.value = "0";
      seek.disabled = true;
    }
    syncControls();
    startPlayback();
  }

  document.addEventListener("click", function (event) {
    var trigger = event.target.closest
      ? event.target.closest("[data-play-track]")
      : null;
    if (!trigger) {
      return;
    }
    var url = trigger.getAttribute("data-track-url");
    if (!url) {
      return;
    }
    event.preventDefault();
    playTrack(
      url,
      trigger.getAttribute("data-track-title"),
      trigger.getAttribute("data-track-id"),
      trigger.getAttribute("data-track-duration-ms"),
      trigger.getAttribute("data-album-placeholder"),
      trigger.getAttribute("data-mix-generation-key"),
      trigger.getAttribute("data-mix-id")
    );
  });

  toggle.addEventListener("click", function () {
    if (!hasTrack()) {
      return;
    }
    if (audio.paused) {
      if (audio.ended && currentTrack) {
        resetPlaybackFlags();
        audio.currentTime = 0;
      }
      startPlayback();
    } else {
      audio.pause();
    }
  });

  if (seek) {
    seek.addEventListener("input", function () {
      if (seek.disabled) {
        return;
      }
      seeking = true;
      var position = Number(seek.value);
      if (Number.isFinite(position)) {
        audio.currentTime = position;
        updateProgress(position);
      }
    });
    seek.addEventListener("change", function () {
      seeking = false;
      updateProgress();
      emitProgress(true);
    });
    seek.addEventListener("blur", function () {
      seeking = false;
      updateProgress();
    });
  }

  audio.addEventListener("play", function () {
    markStarted();
    if (trackLabel) {
      trackLabel.textContent = currentTitle;
    }
    syncControls();
  });
  audio.addEventListener("pause", syncControls);
  audio.addEventListener("ended", function () {
    if (!audio.ended) {
      return;
    }
    completePlayback();
    syncControls();
  });
  audio.addEventListener("timeupdate", function () {
    if (!seeking) {
      updateProgress();
    }
    emitProgress(false);
  });
  audio.addEventListener("loadedmetadata", function () {
    var total = currentDurationMs();
    if (currentTrack && total > 0) {
      currentTrack.durationMs = total;
    }
    syncControls();
  });
  audio.addEventListener("durationchange", syncControls);
  audio.addEventListener("seeking", function () {
    updateProgress();
  });
  audio.addEventListener("seeked", function () {
    syncControls();
    emitProgress(true);
  });
  audio.addEventListener("error", function () {
    if (!hasTrack()) {
      return;
    }
    showError(
      "This Track cannot be played. The file may be unavailable or the browser may not support its codec."
    );
    syncControls();
  });

  syncControls();
})();
