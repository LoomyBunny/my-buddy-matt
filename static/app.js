(function () {
  "use strict";

  var audio = document.getElementById("player-audio");
  var toggle = document.getElementById("player-toggle");
  var trackLabel = document.getElementById("player-track");
  var timeLabel = document.getElementById("player-time");
  var seek = document.getElementById("player-seek");
  var errorLabel = document.getElementById("player-error");
  var volumeSlider = document.getElementById("player-volume");
  var volumeValue = document.getElementById("player-volume-value");
  var muteToggle = document.getElementById("player-mute");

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
        lastNonZeroVolume: lastNonZero > 0 ? lastNonZero : 100,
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
    var sliderVolume = clampVolume(exactVolume);
    var displayedVolume = formatVolume(exactVolume);
    var muted = audio.muted || audio.volume === 0;
    if (audio.volume > 0) {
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
      if (current > 0) {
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
        var restored = lastNonZeroVolume > 0 ? lastNonZeroVolume : 100;
        audio.volume = restored / 100;
        audio.muted = false;
        lastNonZeroVolume = restored;
      } else {
        if (current > 0) {
          lastNonZeroVolume = current;
        }
        audio.muted = true;
      }
      syncVolumeControls();
      persistVolumePreference();
    });
  }

  audio.addEventListener("volumechange", function () {
    if (audio.volume === 0 && !audio.muted) {
      audio.muted = true;
      return;
    }
    syncVolumeControls();
    persistVolumePreference();
  });

  restoreVolumePreference();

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

  function playTrack(url, title, trackId, durationMs, mixGenerationKey, mixId) {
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
