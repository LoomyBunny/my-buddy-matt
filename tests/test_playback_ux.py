"""Fast source contracts for the integrated playback/navigation/player UX.

These checks intentionally do not boot the application, access the network, or
replace compiled Rust/Askama tests and real browser behavior suites.
"""

from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[1]
TEMPLATES = ROOT / "templates"


def read(relative: str) -> str:
    return (ROOT / relative).read_text(encoding="utf-8")


def tags(source: str, name: str) -> list[str]:
    return re.findall(rf"<{name}\b[^>]*>", source, flags=re.DOTALL)


class PlaybackUxSourceContracts(unittest.TestCase):
    def test_literal_internal_navigation_and_forms_use_htmx(self) -> None:
        for path in sorted(TEMPLATES.glob("*.html")):
            source = path.read_text(encoding="utf-8")
            for tag in tags(source, "a"):
                href = re.search(r'\bhref="([^"]+)"', tag)
                if href and href.group(1).startswith("/") and not href.group(1).startswith("//"):
                    self.assertIn("hx-get=", tag, f"{path.name}: full-reload link: {tag}")
                    self.assertIn('hx-target="#content"', tag, f"{path.name}: {tag}")
            for tag in tags(source, "form"):
                action = re.search(r'\baction="([^"]+)"', tag)
                if action and action.group(1).startswith("/"):
                    self.assertRegex(tag, r"hx-(?:get|post)=", f"{path.name}: {tag}")
                    self.assertIn('hx-target="', tag, f"{path.name}: {tag}")

    def test_canonical_search_form_has_explicit_context_and_announcements(self) -> None:
        form = read("templates/search_form.html")
        for field in ("action", "query", "label", "input_id", "required"):
            self.assertIn(f"search.{field}", form)
        self.assertIn('for="{{ search.input_id }}"', form)
        self.assertIn("data-search-form", form)
        self.assertIn("data-search-status", form)
        self.assertIn("data-search-error", form)
        self.assertIn("{% if search.required %} required{% endif %}", form)
        for name in ("dashboard.html", "search.html", "artists.html", "albums.html"):
            self.assertIn('{% include "search_form.html" %}', read(f"templates/{name}"))
        routes = read("src/routes.rs")
        self.assertIn("results: search::Results", routes)
        self.assertIn("results: search::BrowseResults<search::ArtistMatch>", routes)
        self.assertIn("results: search::BrowseResults<search::AlbumMatch>", routes)
        self.assertIn("full_listens: Vec<playback::FullListenResponse>", routes)

    def test_candidate_play_mix_is_complete_and_on_selected_detail(self) -> None:
        mixes = read("templates/mixes.html")
        self.assertIn('id="{{ candidate.anchor_id() }}"', mixes)
        self.assertIn("data-selected-mix-kind=", mixes)
        summaries, detail = mixes.split('<section class="mix-candidate-detail"', 1)
        self.assertNotIn("data-play-mix", summaries)
        play_mix = next(tag for tag in tags(detail, "button") if "data-play-mix" in tag)
        self.assertIn('data-mix-generation-key="{{ candidate.generation_key }}"', play_mix)
        self.assertIn('aria-label="Play Mix {{ candidate.kind_label }}"', play_mix)
        self.assertIn(">Play Mix</button>", detail)
        self.assertIn('hx-get="{{ candidate.saved_url }}"', mixes)
        self.assertIn("?candidate={{ candidate.kind.as_str() }}", mixes)
        self.assertIn("#{{ candidate.anchor_id() }}", mixes)

        routes = read("src/routes.rs")
        self.assertIn('format!("/mixes?candidate={}#{}", kind.as_str(), kind.anchor_id())', routes)
        self.assertIn('path.push_str(&format!("#{}", candidate.anchor_id()))', routes)
        script = read("static/app.js")
        self.assertIn('mixTrigger.closest("[data-selected-mix-kind]")', script)
        self.assertIn("contextTracks(mixContainer)", script)
        self.assertIn("beginManualSession(", script)

    def test_every_track_play_button_has_a_unique_accessible_name(self) -> None:
        checked = 0
        for path in sorted(TEMPLATES.glob("*.html")):
            source = path.read_text(encoding="utf-8")
            for tag in tags(source, "button"):
                if "data-play-track" not in tag:
                    continue
                checked += 1
                label = re.search(r'aria-label="([^"]+)"', tag)
                self.assertIsNotNone(label, f"{path.name}: {tag}")
                self.assertRegex(
                    label.group(1),
                    r"\{\{ (?:track\.title|metadata\.title) \}\}",
                    f"{path.name}: {tag}",
                )
                self.assertRegex(
                    label.group(1),
                    r"\{\{ (?:track\.artist_names|metadata\.artist_names|artist_names) \}\}",
                    f"{path.name}: {tag}",
                )
        self.assertEqual(checked, 5, "all five Track Play template variants should be covered")
        track = read("templates/track.html")
        self.assertIn("Play {{ metadata.title }} by {{ metadata.artist_names }}", track)
        self.assertIn("Track ID {{ track.id }}", track)
        album = read("templates/album_tracks.html")
        self.assertIn(">Play from here</button>", album)
        self.assertIn("Track ID {{ track.id }}", album)
        self.assertIn("Disc {{ disc }}", album)
        self.assertIn("Track number {{ number }}", album)
        self.assertIn("Mix position {{ loop.index }}", read("templates/mixes.html"))
        self.assertIn("Mix position {{ loop.index }}", read("templates/mix_detail.html"))

    def test_intentional_search_focus_and_track_specific_correction_title(self) -> None:
        search = read("templates/search.html")
        self.assertIn('data-search-focus="global"', search)
        for category in ("artists", "albums", "tracks"):
            self.assertIn(f'data-search-focus="{category}"', search)
            self.assertIn(f'data-search-category="{category}"', search)
        for name in ("artists.html", "albums.html"):
            browse = read(f"templates/{name}")
            self.assertIn('data-search-focus="browse"', browse)
        pagination = read("templates/browse_pagination.html")
        self.assertNotIn('role="status"', pagination)
        self.assertIn('data-search-category="browse"', pagination)
        script = read("static/app.js")
        self.assertIn('region.querySelector("[data-search-focus=\'" + category + "\']")', script)
        correction = read("templates/metadata_correction.html")
        self.assertIn('data-document-title="Review Track Metadata — Track {{ view.track_id }}"', correction)

    def test_player_clearance_fallbacks_and_mobile_targets_are_nonzero(self) -> None:
        styles = read("static/styles.css")
        self.assertIn("max(10rem, calc(var(--player-height) + 1.5rem))", styles)
        self.assertIn("max(15rem, calc(var(--player-height) + 1rem))", styles)
        mobile = styles.split("@media (max-width: 700px)", 1)[1]
        for selector in (
            ".sidebar .brand",
            ".recent-view-switch a",
            ".recent-track-title",
            ".recent-track-details summary",
            ".search-pagination a",
        ):
            self.assertIn(selector, mobile)
        self.assertIn("min-height: var(--touch-target)", mobile)
        self.assertEqual(styles.count(".mix-grid {"), 3, "one base and two responsive Mix grid blocks")

    def test_native_up_next_compact_player_and_row_state_are_wired(self) -> None:
        base = read("templates/base.html")
        self.assertIn('id="player-expand"', base)
        self.assertIn('id="player-details"', base)
        self.assertIn('<details id="player-queue" class="player-queue">', base)
        self.assertIn('<summary id="player-queue-toggle"', base)
        self.assertIn('id="player-queue-list" aria-label="Up Next Tracks" hidden', base)
        self.assertIn('Mix not saved; listening history paused', base)
        self.assertIn('id="player-mix-save-retry"', base)
        self.assertIn('id="player-mix-save-status" class="player-mix-save-status" role="status"', base)
        self.assertIn('<main id="content" hx-history-elt>', base)
        self.assertLess(base.index('id="player-details"'), base.index('id="player-queue"'))
        self.assertLess(base.index("</main>"), base.index('<details id="player-queue"'))

        script = read("static/app.js")
        for expected in (
            "session.queue.slice(firstUpcomingIndex)",
            "session: session ? session.id",
            "syncQueueDrawer();",
            "syncTrackRows();",
            'playing: "Playing"',
            'paused: "Paused"',
            'button.setAttribute("aria-current", "true")',
            'button.setAttribute("aria-describedby", stateLabel.id)',
            "syncContentAnchor();",
            "ResizeObserver",
            "--player-height",
            'queueDrawer.addEventListener("toggle", syncPlayerHeight)',
        ):
            self.assertIn(expected, script)

    def test_thumbnail_update_precedes_initial_loading_without_duplicate(self) -> None:
        script = read("static/app.js")
        self.assertIn("function updateThumbnail(track)", script)
        self.assertIn(
            "function loadQueueTrack(index, trackPlaybackId, options, thumbnailUpdated)",
            script,
        )
        manual = script.split("function beginManualSession", 1)[1]
        self.assertLess(
            manual.index("updateThumbnail(currentTrack)"),
            manual.index('setPlaybackState("loading", "Starting "'),
        )
        self.assertIn("if (!thumbnailUpdated)", script)
        self.assertIn(
            "loadQueueTrack(0, session.startingTrackPlaybackId, options, true)",
            script,
        )
        self.assertIn("options.mixGenerationKey || currentTrack.mixGenerationKey", script)

    def test_content_anchor_search_and_feedback_focus_do_not_conflict(self) -> None:
        script = read("static/app.js")
        self.assertIn("var searchSwap = completeSearchSwap(event, contentSwap, swapped)", script)
        self.assertIn("matchingSearchRequest(event)", script)
        self.assertIn("retiredSearchRequest(event)", script)
        self.assertIn("staleContentRequest(event)", script)
        self.assertIn('htmx:beforeSwap", function (event)', script)
        self.assertIn("if (contentSwap && !searchSwap.stale && !syncContentAnchor())", script)
        self.assertIn("target.id === \"content\" && swapped && swapped.id === \"content\"", script)
        self.assertIn('container.matches("[data-feedback]")', script)
        self.assertIn('form.closest("[data-search-form]")', script)
        self.assertIn('htmx:abort", cancelSearchRequest', script)
        self.assertIn('htmx:sendAbort", cancelSearchRequest', script)
        self.assertIn("Initial load never moves focus.", script)

    def test_flat_recent_default_and_optional_session_grouping_are_explicit(self) -> None:
        glossary = read("GLOSSARY.md")
        self.assertIn("The default flat view orders individual Full Listens", glossary)
        self.assertIn("optional Session-grouped view (`?view=sessions`)", glossary)
        adr = read("docs/adr/0007-session-scoped-full-listens-and-fixed-auto-play.md")
        self.assertIn("2026-12-31 — flat Recent default amendment", adr)
        self.assertIn("does **not** change Session-scoped Full Listen evidence", adr)
        readme = read("README.md")
        self.assertIn("**Recent is flat by default:**", readme)
        self.assertIn("dashboard's five-Track **Continue Listening** preview", readme)
        api = read("docs/playback-api.md")
        self.assertIn("**The default is flat:**", api)
        self.assertIn("`GET /recent?view=sessions` is the optional grouped representation", api)
        dashboard = read("templates/dashboard.html")
        self.assertIn('{% include "recent_tracks.html" %}', dashboard)
        self.assertNotIn('{% include "recent_list.html" %}', dashboard)

    def test_htmx_post_actions_keep_non_htmx_redirects_and_purge_guard(self) -> None:
        routes = read("src/routes.rs")
        refresh = routes.split("async fn refresh_mixes(", 1)[1].split(
            "async fn mix_detail_page(", 1
        )[0]
        self.assertIn("if is_htmx(&headers)", refresh)
        self.assertIn(
            "render_mixes_page(",
            refresh,
        )
        self.assertIn("Redirect::to(&mix_return_path(candidate, genre_enabled))", refresh)
        for function in ["reject_album_musicbrainz_candidate", "purge_album_musicbrainz"]:
            body = routes.split(f"async fn {function}(", 1)[1].split("\nasync fn ", 1)[0]
            self.assertIn("if is_htmx(&headers)", body, function)
            self.assertIn("render_album_musicbrainz_page(", body, function)
            self.assertIn("Redirect::to", body, function)
        purge = routes.split("async fn purge_album_musicbrainz(", 1)[1].split("\nasync fn ", 1)[0]
        self.assertLess(purge.index("require_explicit_instance_action"), purge.index("Form::<PurgeMusicBrainzForm>::from_request"))
        self.assertLess(purge.index("require_explicit_instance_action"), purge.index("form.confirmation"))
        self.assertLess(purge.index("form.confirmation"), purge.index(".purge(id)"))
        self.assertIn('form.confirmation.as_deref() != Some("purge")', purge)


if __name__ == "__main__":
    unittest.main()
