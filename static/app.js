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
  });

  syncScanPanel(document.getElementById("scan-status"));

  if (!audio || !toggle) {
    return;
  }

  var currentTitle = "No Track selected";
  var currentTrack = null;
  var playbackState = "idle";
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
    setPlaybackState("error");
  }

  function setPlaybackState(state, message) {
    playbackState = state;
    if (player) {
      player.setAttribute("data-playback-state", state);
    }
    if (!statusLabel) {
      return;
    }
    var messages = {
      idle: "Idle — no Track selected",
      loading: currentTrack ? "Loading " + currentTitle + "…" : "Loading Track…",
      playing: currentTrack ? "Playing " + currentTitle : "Playing",
      paused: currentTrack ? "Paused " + currentTitle : "Paused",
      ended: currentTrack ? "Ended " + currentTitle : "Ended",
      error: currentTrack ? "Playback error — " + currentTitle : "Playback error",
    };
    statusLabel.textContent = message || messages[state] || state;
  }

  function syncTrackIdentity() {
    var selected = hasTrack() && currentTrack;
    currentTitle = selected ? currentTrack.title : "No Track selected";
    var artists = selected ? currentTrack.artists || "" : "";
    var album = selected ? currentTrack.album || "" : "";
    if (trackLabel) {
      trackLabel.textContent = currentTitle;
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
    syncTrackIdentity();

    if (!selected) {
      clearError();
      setPlaybackState("idle");
    }

    updateProgress();
  }

  function playbackFailed(error) {
    if (error && error.name === "AbortError") {
      setPlaybackState("paused");
    } else if (error && error.name === "NotAllowedError") {
      setPlaybackState("paused", currentTitle + " — paused; press Play to start");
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
    syncTrackIdentity();
    setPlaybackState("loading");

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

  function playTrack(url, title, trackId, durationMs, artists, album) {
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
      artists: artists || "",
      album: album || "",
      durationMs: Number.isFinite(total) && total >= 0 ? total : 0,
    };
    currentTitle = currentTrack.title;
    resetPlaybackFlags();
    seeking = false;
    clearError();
    audio.src = url;
    audio.load();
    syncTrackIdentity();
    setPlaybackState("loading");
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
      trigger.getAttribute("data-track-artists"),
      trigger.getAttribute("data-track-album")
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

  audio.addEventListener("loadstart", function () {
    if (hasTrack()) {
      setPlaybackState("loading");
      syncControls();
    }
  });
  audio.addEventListener("play", function () {
    markStarted();
    setPlaybackState("playing");
    syncControls();
  });
  audio.addEventListener("playing", function () {
    setPlaybackState("playing");
    syncControls();
  });
  audio.addEventListener("pause", function () {
    if (hasTrack() && !audio.ended) {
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
    if (hasTrack() && !audio.ended && !audio.error) {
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
