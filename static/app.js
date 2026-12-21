(function () {
  "use strict";

  var audio = document.getElementById("player-audio");
  var toggle = document.getElementById("player-toggle");
  var trackLabel = document.getElementById("player-track");

  if (!audio || !toggle) {
    return;
  }

  function syncControls() {
    if (audio.src) {
      toggle.disabled = false;
      toggle.textContent = audio.paused ? "Play" : "Pause";
    } else {
      toggle.disabled = true;
      toggle.textContent = "Play";
      if (trackLabel) {
        trackLabel.textContent = "No Track selected";
      }
    }
  }

  function playTrack(url, title) {
    audio.src = url;
    if (trackLabel) {
      trackLabel.textContent = title || "Track";
    }
    syncControls();
    var playback = audio.play();
    if (playback && typeof playback.catch === "function") {
      playback.catch(function () {
        syncControls();
        if (trackLabel) {
          trackLabel.textContent =
            (title || "Track") + " — press Play to start playback";
        }
      });
    }
  }

  document.addEventListener("click", function (event) {
    var trigger = event.target.closest
      ? event.target.closest("[data-play-track]")
      : null;
    if (!trigger) {
      return;
    }
    event.preventDefault();
    var url = trigger.getAttribute("data-track-url");
    if (!url) {
      return;
    }
    playTrack(url, trigger.getAttribute("data-track-title"));
  });

  toggle.addEventListener("click", function () {
    if (audio.paused) {
      audio.play().catch(function () {
        if (trackLabel) {
          trackLabel.textContent = "This Track cannot be played in this browser";
        }
      });
    } else {
      audio.pause();
    }
  });

  audio.addEventListener("play", syncControls);
  audio.addEventListener("pause", syncControls);
  audio.addEventListener("ended", syncControls);

  syncControls();
})();
