use std::fs;
use std::path::Path;

fn read(relative: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(relative))
        .unwrap_or_else(|error| panic!("failed to read {relative}: {error}"))
}

#[test]
fn shell_exposes_accessible_navigation_and_persistent_player_primitives() {
    let base = read("templates/base.html");
    let javascript = read("static/app.js");
    let styles = read("static/styles.css");

    assert!(base.contains("class=\"skip-link\" href=\"#content\""));
    assert!(base.contains("{% block title %}"));
    assert!(base.contains("data-nav=\"search\""));
    assert!(base.contains("data-nav=\"host-tools\""));
    assert!(base.contains("class=\"sidebar-nav host-tools-nav\""));
    assert!(!base.contains("data-nav=\"metadata\""));
    assert!(!base.contains("data-nav=\"credits\""));
    assert!(base.contains("id=\"player-expand\""));
    assert!(base.contains("aria-controls=\"player-details\""));
    assert!(base.contains("id=\"player-details\""));
    assert!(base.contains("id=\"player-queue\""));
    assert!(base.contains("id=\"player-queue-toggle\""));
    assert!(base.contains("id=\"player-queue-list\""));
    assert!(base.contains("id=\"player-thumbnail\" class=\"player-thumbnail artwork-frame\""));
    assert!(
        base.find("id=\"player-details\"").unwrap() < base.find("id=\"player-queue\"").unwrap()
    );
    assert!(base.find("</main>").unwrap() < base.find("<footer id=\"player\"").unwrap());

    for route in ["/search", "/metadata", "/credits", "/host-tools"] {
        assert!(
            javascript.contains(route),
            "missing active navigation state for {route}"
        );
    }
    assert!(javascript.contains("section = \"host-tools\";"));
    assert!(javascript.contains("var section = \"\";"));
    assert!(javascript.contains("var exactPage = link.getAttribute(\"href\") === path;"));
    assert!(javascript.contains("exactPage ? \"page\" : \"location\""));
    assert!(javascript.contains("function focusNewContent()"));
    assert!(javascript.contains("completeSearchSwap"));
    assert!(javascript.contains("syncContentAnchor"));
    assert!(javascript.contains("container.matches(\"[data-feedback]\")"));
    assert!(javascript.contains("form.closest(\"[data-search-form]\")"));
    assert!(javascript.contains("htmx:abort"));
    assert!(javascript.contains("htmx:sendAbort"));
    assert!(javascript.contains("ResizeObserver"));
    assert!(javascript.contains("--player-height"));
    assert!(javascript.contains("data-form-pending"));
    assert!(javascript.contains("data-form-error"));

    assert!(styles.contains(".table-scroll"));
    assert!(styles.contains("overflow-x: auto"));
    assert!(styles.contains("--player-height"));
    assert!(styles.contains(".button-primary"));
    assert!(styles.contains(".button-secondary"));
    assert!(styles.contains(".button-danger"));
    assert!(styles.contains("--touch-target: 44px"));
    assert!(styles.contains(".artwork-frame"));
    assert!(styles.contains(".search-pagination"));
    assert!(!styles.contains("var(--player-max-height)"));
}

#[test]
fn page_templates_define_titles_and_one_primary_heading() {
    for name in [
        "dashboard.html",
        "search.html",
        "artists.html",
        "albums.html",
        "artist_albums.html",
        "album_tracks.html",
        "track.html",
        "mixes.html",
        "mix_detail.html",
        "metadata_coverage.html",
        "metadata_correction.html",
        "musicbrainz_album.html",
        "credits.html",
        "recent.html",
        "library_live.html",
        "host_tools.html",
    ] {
        let template = read(&format!("templates/{name}"));
        if name != "library_live.html" {
            assert!(
                template.contains("{% block title %}"),
                "{name} needs a title"
            );
        }
        assert_eq!(
            template.matches("<h1").count(),
            1,
            "{name} should have exactly one primary H1"
        );
    }

    let library = read("templates/library.html");
    assert!(library.contains("{% block title %}Library{% endblock %}"));
    assert!(library.contains("{% include \"library_live.html\" %}"));
}

#[test]
fn wide_tables_have_local_scroll_containers() {
    for name in [
        "metadata_coverage.html",
        "metadata_correction.html",
        "musicbrainz_album.html",
    ] {
        let template = read(&format!("templates/{name}"));
        assert_eq!(
            template.matches("<table").count(),
            template.matches("class=\"table-scroll\"").count(),
            "{name} has an unwrapped wide table"
        );
        assert_eq!(
            template.matches("<table").count(),
            template.matches("</table>").count()
        );
    }
}
