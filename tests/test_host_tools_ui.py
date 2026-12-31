"""Fast, offline source contracts for the Host-tools information architecture.

These checks intentionally use only the standard library so they remain short
routine checks. Rendered Rust coverage lives beside the existing Rust tests.
"""

from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[1]
TEMPLATES = ROOT / "templates"


def read(relative: str) -> str:
    return (ROOT / relative).read_text(encoding="utf-8")


class HostToolsUiContracts(unittest.TestCase):
    def test_user_navigation_defers_to_one_host_destination(self) -> None:
        base = read("templates/base.html")
        primary = base.split('<nav class="sidebar-nav"', 1)[1].split("</nav>", 1)[0]
        self.assertIn('href="/search"', primary)
        self.assertNotIn('href="/metadata"', primary)
        self.assertNotIn('href="/credits"', primary)
        self.assertNotIn("musicbrainz", primary)
        self.assertIn('class="sidebar-nav host-tools-nav"', base)
        self.assertIn('data-nav="host-tools"', base)
        self.assertEqual(base.count('href="/host-tools"'), 1)
        self.assertIn('class="skip-link" href="#content"', base)
        self.assertIn("{% block title %}", base)

        destination = read("templates/host_tools.html")
        self.assertIn("{% block title %}", destination)
        self.assertEqual(destination.count("<h1"), 1)
        for path in ("/metadata", "/albums", "/credits"):
            self.assertIn(f'href="{path}"', destination)
        routes = read("src/routes.rs")
        self.assertIn('.route("/host-tools", get(host_tools_page))', routes)
        self.assertIn('#[template(path = "host_tools.html")]', routes)

    def test_metadata_default_is_summary_and_detail_is_explicit(self) -> None:
        template = read("templates/metadata_coverage.html")
        self.assertIn("{% if !report.details_requested %}", template)
        self.assertIn("{% if report.details_requested %}", template)
        self.assertIn('class="metadata-review-list"', template)
        self.assertIn('class="advanced-details metadata-coverage-advanced" open', template)
        self.assertIn("at most 25 Tracks per page", template)

        rust = read("src/metadata_coverage.rs")
        self.assertIn(
            "let details_requested = query.issue.is_some() || query.after.is_some();",
            rust,
        )
        self.assertIn("let details = if include_details {", rust)
        self.assertIn("ORDER BY tc.id LIMIT {}", rust)
        tests = read("src/metadata_coverage/tests.rs")
        self.assertIn("load_report_with_details(pool, fixture.host_id, Issue::All, None, false)", tests)
        self.assertIn('assert!(!summary_html.contains("<table"));', tests)

    def test_advanced_evidence_and_every_action_remain_available(self) -> None:
        correction = read("templates/metadata_correction.html")
        for marker in (
            "Original and corrected values",
            "Original raw identifier Tag observations",
            "Effective identifiers",
            "Audio Enrichment and review notes",
            "Correction history and raw values",
        ):
            self.assertIn(marker, correction)
        self.assertEqual(correction.count("<form "), 4)
        self.assertEqual(correction.count("hx-post="), 4)
        self.assertIn("view.album_id", correction)

        musicbrainz = read("templates/musicbrainz_album.html")
        for action in ("verify", "refresh", "purge", "search", "confirm", "supplementary"):
            self.assertIn(f"/musicbrainz/{action}", musicbrainz)
        self.assertIn("/reject", musicbrainz)
        self.assertEqual(musicbrainz.count("<form "), musicbrainz.count("hx-post="))
        self.assertIn('hx-target="#content"', musicbrainz)
        for marker in (
            "Raw Tag observations and file provenance",
            "Verification evidence:",
            "Optional supplementary raw cache",
            "Per-Album source and modification attribution",
            "Review original and effective values",
        ):
            self.assertIn(marker, musicbrainz)
        self.assertGreaterEqual(musicbrainz.count("<details"), 8)

    def test_purge_alone_has_a_no_js_confirmation_gate(self) -> None:
        musicbrainz = read("templates/musicbrainz_album.html")
        purge_form = re.search(
            r'(<form[^>]*action="/albums/\{\{ album_id \}\}/musicbrainz/purge"[^>]*>.*?</form>)',
            musicbrainz,
            re.DOTALL,
        )
        self.assertIsNotNone(purge_form)
        form = purge_form.group(1)
        self.assertIn('type="checkbox" name="confirmation" value="purge" required', form)
        self.assertIn("This works without JavaScript", form)
        self.assertNotIn("data-confirm", musicbrainz)
        self.assertNotIn("data-confirm", read("templates/track.html"))

        javascript = read("static/app.js")
        self.assertNotIn("window.confirm", javascript)
        routes = read("src/routes.rs")
        purge_handler = routes.split("async fn purge_album_musicbrainz", 1)[1].split("async fn", 1)[0]
        self.assertIn("require_explicit_instance_action", purge_handler)
        self.assertIn("Form::<PurgeMusicBrainzForm>::from_request", purge_handler)
        self.assertIn('form.confirmation.as_deref() != Some("purge")', purge_handler)
        self.assertLess(purge_handler.index("require_explicit_instance_action"), purge_handler.index("Form::<PurgeMusicBrainzForm>::from_request"))
        self.assertIn("StatusCode::BAD_REQUEST", purge_handler)
        self.assertLess(purge_handler.index("require_explicit_instance_action"), purge_handler.index("form.confirmation"))
        self.assertLess(purge_handler.index("form.confirmation"), purge_handler.index(".purge(id)"))
        self.assertIn("if is_htmx(&headers)", purge_handler)
        self.assertIn("render_album_musicbrainz_page(", purge_handler)
        pilot_tests = read("tests/musicbrainz_pilot.rs")
        self.assertIn("post_form_htmx(&app, &purge_path", pilot_tests)
        self.assertIn("unconfirmed purge deleted cached responses", pilot_tests)
        self.assertIn('post_form(&app, &purge_path, "confirmation=purge")', pilot_tests)

    def test_table_headers_scopes_and_containment_are_present(self) -> None:
        for path in TEMPLATES.glob("*.html"):
            for tag in re.findall(r"<th\b[^>]*>", path.read_text(encoding="utf-8")):
                self.assertIn("scope=", tag, f"unscoped header in {path.name}: {tag}")
        for name in (
            "metadata_coverage.html",
            "metadata_correction.html",
            "musicbrainz_album.html",
        ):
            template = read(f"templates/{name}")
            if "<table" in template:
                self.assertIn('class="table-scroll"', template, name)
        styles = read("static/styles.css")
        self.assertIn("overflow-x: auto", styles)
        self.assertIn("overscroll-behavior-x: contain", styles)
        self.assertRegex(styles, r"pre\s*\{[^}]*max-width: 100%[^}]*overflow-x: auto")
        self.assertIn(".table-scroll:focus-visible", styles)
        self.assertIn("repeat(auto-fit, minmax(min(100%, 16rem), 1fr))", styles)

    def test_existing_browser_scripts_follow_the_new_disclosures(self) -> None:
        corrections = read("scripts/metadata-corrections-browser-test.py")
        self.assertIn('/metadata?issue=all#details', corrections)
        self.assertIn('document.getElementById(arguments[0]).open = true;', corrections)
        self.assertIn('"Review Track Metadata"', corrections)
        artist = read("scripts/artist-browser-test.py")
        self.assertIn('.host-tools-nav a[href=\\"/host-tools\\"]', artist)
        self.assertNotIn('a[href=\\"/credits\\"]', artist)
        for name in ("scripts/browser-smoke-test.py", "scripts/player-status-browser-test.mjs"):
            script = read(name)
            self.assertIn('.host-tools-nav a:last-child', script)
            self.assertNotIn('.sidebar-nav a:last-child', script)

    def test_host_page_internal_links_are_htmx_ready(self) -> None:
        names = (
            "base.html",
            "host_tools.html",
            "metadata_coverage.html",
            "metadata_correction.html",
            "musicbrainz_album.html",
            "credits.html",
            "album_tracks.html",
        )
        for name in names:
            template = read(f"templates/{name}")
            for tag in re.findall(r"<a\b[^>]*>", template):
                href = re.search(r'href="([^"]+)"', tag)
                if href and href.group(1).startswith("/"):
                    self.assertIn("hx-get=", tag, f"full-reload link in {name}: {tag}")
                    self.assertIn('hx-target="#content"', tag, name)
                    self.assertIn('hx-swap="outerHTML"', tag, name)
                    self.assertIn('hx-push-url="true"', tag, name)

        javascript = read("static/app.js")
        self.assertIn('section = "host-tools"', javascript)
        self.assertIn('path.indexOf("/metadata") === 0', javascript)
        self.assertIn('path === "/credits"', javascript)
        self.assertIn("/musicbrainz/.test(path)", javascript)
        self.assertIn('var exactPage = link.getAttribute("href") === path;', javascript)
        self.assertIn('exactPage ? "page" : "location"', javascript)


if __name__ == "__main__":
    unittest.main()
