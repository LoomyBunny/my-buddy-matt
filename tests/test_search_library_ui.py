"""Fast source contracts for integrated Search/browse behavior.

These are not compiled Rust, Askama, SQL-execution, or browser behavior proof.
"""

from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[1]


def read(relative: str) -> str:
    return (ROOT / relative).read_text(encoding="utf-8")


class SearchLibrarySourceContracts(unittest.TestCase):
    def test_ranking_pagination_and_ascii_boundaries_are_present(self) -> None:
        search = read("src/search.rs")
        self.assertIn("pub const PAGE_SIZE: usize = 25;", search)
        self.assertIn("pub const BEST_MATCH_LIMIT: usize = 6;", search)
        self.assertIn("instr(lower(", search)
        self.assertGreaterEqual(search.count("ORDER BY direct_relevance, relevance"), 3)
        self.assertIn("left.raw_title.cmp(&right.raw_title)", search)
        self.assertIn("to_ascii_lowercase", search)
        self.assertIn("production_sql_treats_like_wildcards_as_literal_characters", search)
        self.assertIn("best_match_case_only_ties_use_raw_title_before_id", search)
        self.assertIn("load_albums(pool, query, requested_page.max(1), false)", search)

        routes = read("src/routes.rs")
        for field in ("artist_page", "album_page", "track_page"):
            self.assertIn(field, routes)
        self.assertIn("const MAX_SEARCH_QUERY_CHARS: usize = 200;", routes)
        self.assertIn("const LIBRARY_ARTIST_PREVIEW_COUNT: usize = 25;", routes)
        self.assertIn("artists.truncate(LIBRARY_ARTIST_PREVIEW_COUNT);", routes)

    def test_form_context_allows_blank_browse_but_requires_global_query(self) -> None:
        routes = read("src/routes.rs")
        self.assertRegex(
            routes,
            r'"/artists",\s*&results\.query,\s*"Search Artists",\s*"artist-search",\s*false,',
        )
        self.assertRegex(
            routes,
            r'"/albums",\s*&results\.query,\s*"Search Albums",\s*"album-search",\s*false,',
        )
        self.assertGreaterEqual(len(re.findall(r'"library-search",\s*true,', routes)), 2)
        form = read("templates/search_form.html")
        self.assertIn("{% if search.required %} required{% endif %}", form)
        self.assertIn('for="{{ search.input_id }}"', form)
        self.assertNotIn("aria-label=\"{{ search.label }}\"", form)

    def test_results_pagination_and_artwork_use_final_models(self) -> None:
        search = read("templates/search.html")
        self.assertIn("results.best_matches", search)
        self.assertIn("item.artwork_url()", search)
        self.assertIn("item.placeholder_svg()", search)
        for model in ("artist", "album", "track"):
            self.assertIn(f"results.{model}s.items", search)
            self.assertIn(f"{model}.placeholder_svg()", search)
        self.assertIn("data-search-results", search)
        self.assertIn('{% include "search_region_status.html" %}', search)
        self.assertIn("data-search-page-link", search)

        pagination = read("templates/browse_pagination.html")
        self.assertIn("results.pagination.summary", pagination)
        self.assertIn("results.pagination.previous_url", pagination)
        self.assertIn("results.pagination.next_url", pagination)
        self.assertIn("data-search-page-link", pagination)
        library = read("templates/library_live.html")
        self.assertIn("artist_total > artists.len()", library)
        self.assertIn("View all Artists", library)

    def test_search_request_identity_abort_and_focus_are_scoped(self) -> None:
        script = read("static/app.js")
        for expected in (
            "var searchRequest = null;",
            "var searchGeneration = 0;",
            "request.generation !== searchGeneration",
            "previous.xhr.abort()",
            "retireSearchRequest",
            "retiredSearchRequest",
            "staleContentRequest",
            "contentGenerations = new WeakMap()",
            'htmx:beforeSwap", function (event)',
            "completeSearchSwap",
            "matchingSearchRequest",
            'htmx:abort", cancelSearchRequest',
            'htmx:sendAbort", cancelSearchRequest',
            "event.detail.successful === true",
            "event.detail.xhr.status === 0",
            "form.closest(\"[data-search-form]\")",
        ):
            self.assertIn(expected, script)
        self.assertNotIn("filterArtistCards", script)
        self.assertIn("if (contentSwap && !searchSwap.stale && !syncContentAnchor())", script)
        self.assertIn("Initial load never moves focus.", script)


if __name__ == "__main__":
    unittest.main()
