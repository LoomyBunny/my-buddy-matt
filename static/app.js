(function () {
  "use strict";

  var player = document.getElementById("player");
  var audio = document.getElementById("player-audio");
  var toggle = document.getElementById("player-toggle");
  var trackLabel = document.getElementById("player-track");
  var artistsLabel = document.getElementById("player-artists");
  var albumLabel = document.getElementById("player-album");
  var timeLabel = document.getElementById("player-time");
  var seek = document.getElementById("player-seek");
  var statusLabel = document.getElementById("player-status");
  var errorLabel = document.getElementById("player-error");
  var volumeSlider = document.getElementById("player-volume");
  var volumeValue = document.getElementById("player-volume-value");
  var muteToggle = document.getElementById("player-mute");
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
    if (volumeValue) {
      volumeValue.textContent =
        displayedVolume + "%" + (muted ? " (muted)" : "");
    }
    if (muteToggle) {
      // A toggle keeps a stable name; aria-pressed communicates its state.
      muteToggle.textContent = "Mute";
      muteToggle.setAttribute("aria-pressed", muted ? "true" : "false");
      muteToggle.setAttribute("aria-label", "Mute");
      muteToggle.title = muted ? "Unmute" : "Mute";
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

  audio.addEventListener("volumechange", function () {
    syncVolumeControls();
    persistVolumePreference();
  });

  restoreVolumePreference();

  var currentTrack = null;
  var playbackState = "idle";
  var seeking = false;
  var playbackGeneration = 0;
  var startedEmitted = false;
  var completedEmitted = false;
  var lastProgressPositionMs = 0;
  var thresholdProgressSent = false;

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

  function defaultStatusMessage(state) {
    var title = currentTrack ? currentTrack.title : "No Track selected";
    var messages = {
      idle: "Idle — no Track selected",
      loading: currentTrack ? "Loading " + title + "…" : "Loading Track…",
      playing: currentTrack ? "Playing " + title : "Playing",
      paused: currentTrack ? "Paused " + title : "Paused",
      ended: currentTrack ? "Ended " + title : "Ended",
      error: currentTrack ? "Playback error — " + title : "Playback error",
    };
    return messages[state] || state;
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
          },
        })
      );
    }
  }

  function showError(message) {
    seeking = false;
    if (errorLabel) {
      errorLabel.textContent = message;
      errorLabel.hidden = false;
    }
    var title = currentTrack ? currentTrack.title : "Track";
    setPlaybackState("error", "Playback error — " + title + ": " + message);
  }

  function syncTrackIdentity() {
    var title = currentTrack ? currentTrack.title : "No Track selected";
    var artists = currentTrack ? currentTrack.artists || "" : "";
    var album = currentTrack ? currentTrack.album || "" : "";
    if (trackLabel) {
      trackLabel.textContent = title;
    }
    if (artistsLabel) {
      artistsLabel.textContent = artists ? "Artists: " + artists : "";
      artistsLabel.hidden = !artists;
    }
    if (albumLabel) {
      albumLabel.textContent = album ? "Album: " + album : "";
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
        currentTrack ? "Duration unavailable" : "No Track selected"
      );
    }

    seek.disabled =
      !hasTrack() || playbackState === "error" || total === null || total <= 0;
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
    toggle.disabled = !selected;
    toggle.textContent = action;
    toggle.setAttribute(
      "aria-label",
      action + (currentTrack ? " " + currentTrack.title : "")
    );
    syncTrackIdentity();

    if (!selected) {
      clearError();
      setPlaybackState("idle");
      updateThumbnail("");
    }

    updateProgress();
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
    if (!currentTrack) {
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

  function playTrack(selection) {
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

    playbackGeneration += 1;
    var id = Number(selection.trackId);
    if (!Number.isFinite(id) || id <= 0) {
      id = trackIdFromUrl(selection.url);
    }
    var total = Number(selection.durationMs);
    currentTrack = {
      id: id,
      url: selection.url,
      title: selection.title || "Track",
      artists: selection.artists || "",
      album: selection.album || "",
      durationMs: Number.isFinite(total) && total >= 0 ? total : 0,
      mixGenerationKey: selection.mixGenerationKey || null,
      mixId: Number(selection.mixId) > 0 ? Number(selection.mixId) : null,
    };
    updateThumbnail(selection.albumPlaceholder);
    resetPlaybackFlags();
    seeking = false;
    clearError();
    syncTrackIdentity();
    setPlaybackState("loading");
    audio.src = selection.url;
    audio.load();
    syncControls();
    updateProgress(0);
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
    playTrack({
      url: url,
      title: trigger.getAttribute("data-track-title"),
      trackId: trigger.getAttribute("data-track-id"),
      durationMs: trigger.getAttribute("data-track-duration-ms"),
      artists: trigger.getAttribute("data-track-artists"),
      album: trigger.getAttribute("data-track-album"),
      albumPlaceholder: trigger.getAttribute("data-album-placeholder"),
      mixGenerationKey: trigger.getAttribute("data-mix-generation-key"),
      mixId: trigger.getAttribute("data-mix-id"),
    });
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

  audio.addEventListener("loadstart", function () {
    if (hasTrack() && !audio.error) {
      setPlaybackState("loading");
      syncControls();
    }
  });
  audio.addEventListener("play", function () {
    markStarted();
    setPlaybackState(audio.readyState >= 3 ? "playing" : "loading");
    syncControls();
  });
  audio.addEventListener("playing", function () {
    if (hasTrack()) {
      setPlaybackState("playing");
      syncControls();
    }
  });
  audio.addEventListener("pause", function () {
    if (hasTrack() && audio.paused && !audio.ended && playbackState !== "error") {
      setPlaybackState("paused");
    }
    syncControls();
  });
  audio.addEventListener("ended", function () {
    if (!audio.ended) {
      return;
    }
    completePlayback();
    setPlaybackState("ended");
    syncControls();
  });
  audio.addEventListener("waiting", function () {
    if (hasTrack() && !audio.paused && !audio.ended && !audio.error) {
      setPlaybackState("loading");
      syncControls();
    }
  });
  audio.addEventListener("timeupdate", function () {
    if (!seeking) {
      updateProgress();
    }
    emitProgress(false);
  });
  audio.addEventListener("loadedmetadata", function () {
    var total = duration();
    if (currentTrack && total !== null && total > 0) {
      currentTrack.durationMs = Math.round(total * 1000);
    }
    syncControls();
  });
  audio.addEventListener("durationchange", function () {
    var total = duration();
    if (currentTrack && total !== null && total > 0) {
      currentTrack.durationMs = Math.round(total * 1000);
    }
    syncControls();
  });
  audio.addEventListener("seeking", function () {
    if (hasTrack()) {
      seeking = true;
      updateProgress();
    }
  });
  audio.addEventListener("seeked", function () {
    seeking = false;
    syncControls();
    emitProgress(true);
  });
  audio.addEventListener("error", function () {
    if (!hasTrack()) {
      return;
    }
    showError(playbackErrorMessage());
    syncControls();
  });

  syncControls();
})();
