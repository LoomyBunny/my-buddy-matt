use sqlx::SqlitePool;

use crate::placeholder::Placeholder;

pub const PAGE_SIZE: usize = 25;
pub const BEST_MATCH_LIMIT: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MatchRank {
    Exact = 0,
    Prefix = 1,
    Substring = 2,
}

/// Rank a literal query using the existing Library search's SQLite `lower()`
/// semantics (ASCII case-insensitive). Exact/prefix/substring boundaries and
/// wildcard handling are explicit here and mirrored by the production SQL.
/// Unicode casefolding requires a separate shared-key migration and is not
/// implied by this helper.
pub fn rank_text(query: &str, candidate: &str) -> Option<MatchRank> {
    let query = query.trim().to_ascii_lowercase();
    if query.is_empty() {
        return None;
    }
    let candidate = candidate.to_ascii_lowercase();
    if candidate == query {
        Some(MatchRank::Exact)
    } else if candidate.starts_with(&query) {
        Some(MatchRank::Prefix)
    } else if candidate.contains(&query) {
        Some(MatchRank::Substring)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pages {
    pub artists: usize,
    pub albums: usize,
    pub tracks: usize,
}

impl Pages {
    fn first() -> Self {
        Self {
            artists: 1,
            albums: 1,
            tracks: 1,
        }
    }
}

pub fn page_number(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.parse::<usize>().ok())
        .filter(|page| *page > 0)
        .unwrap_or(1)
}

fn total_pages(total: usize) -> usize {
    total.max(1).div_ceil(PAGE_SIZE)
}

fn clamp_page(requested: usize, total: usize) -> usize {
    requested.max(1).min(total_pages(total))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pagination {
    pub page: usize,
    pub total_pages: usize,
    pub total: usize,
    pub start: usize,
    pub end: usize,
    pub summary: String,
    pub previous_url: Option<String>,
    pub next_url: Option<String>,
}

#[derive(Debug)]
struct RawPage<T> {
    items: Vec<T>,
    total: usize,
    page: usize,
}

fn pagination_for<T>(
    raw: &RawPage<T>,
    singular: &str,
    plural: &str,
    url_for_page: impl Fn(usize) -> String,
) -> Pagination {
    let pages = total_pages(raw.total);
    let start = if raw.total == 0 {
        0
    } else {
        (raw.page - 1) * PAGE_SIZE + 1
    };
    let end = (raw.page * PAGE_SIZE).min(raw.total);
    let summary = if raw.total == 0 {
        format!("No {plural}.")
    } else if pages == 1 {
        format!(
            "{} {}.",
            raw.total,
            if raw.total == 1 { singular } else { plural }
        )
    } else {
        format!("Showing {start}–{end} of {} {plural}.", raw.total)
    };

    Pagination {
        page: raw.page,
        total_pages: pages,
        total: raw.total,
        start,
        end,
        summary,
        previous_url: (raw.page > 1).then(|| url_for_page(raw.page - 1)),
        next_url: (raw.page < pages).then(|| url_for_page(raw.page + 1)),
    }
}

fn empty_pagination(singular: &str, plural: &str) -> Pagination {
    pagination_for(
        &RawPage {
            items: Vec::<()>::new(),
            total: 0,
            page: 1,
        },
        singular,
        plural,
        |_| String::new(),
    )
}

#[derive(Debug, sqlx::FromRow, Clone)]
pub struct ArtistMatch {
    pub id: i64,
    pub name: String,
    pub album_count: i64,
    pub track_count: i64,
    pub relevance: i64,
    pub direct_relevance: i64,
}

impl ArtistMatch {
    pub fn placeholder_svg(&self) -> String {
        Placeholder::from_name(&self.name).svg()
    }
}

#[derive(Debug, sqlx::FromRow, Clone)]
pub struct AlbumMatch {
    pub id: i64,
    pub title: String,
    pub album_artist_name: String,
    pub track_count: i64,
    pub relevance: i64,
    pub direct_relevance: i64,
}

impl AlbumMatch {
    pub fn placeholder_svg(&self) -> String {
        Placeholder::from_name(&self.title).svg()
    }
}

#[derive(Debug, sqlx::FromRow, Clone)]
pub struct TrackMatch {
    pub id: i64,
    pub title: String,
    pub artist_names: String,
    pub album_title: String,
    pub relevance: i64,
    pub direct_relevance: i64,
}

impl TrackMatch {
    pub fn placeholder_svg(&self) -> String {
        Placeholder::from_name(&self.album_title).svg()
    }
}

#[derive(Debug)]
pub struct Category<T> {
    pub items: Vec<T>,
    pub pagination: Pagination,
}

#[derive(Debug)]
pub struct BestMatch {
    pub id: i64,
    pub title: String,
    pub kind_label: &'static str,
    pub kind_slug: &'static str,
    pub meta: String,
    pub url: String,
    relevance: i64,
    direct_relevance: i64,
    kind_order: u8,
    normalized_title: String,
    raw_title: String,
    artwork_placeholder: String,
}

impl BestMatch {
    pub fn artwork_url(&self) -> String {
        match self.kind_slug {
            "artist" => format!("/artists/{}/artwork", self.id),
            "album" => format!("/albums/{}/artwork", self.id),
            "track" => format!("/tracks/{}/artwork", self.id),
            _ => unreachable!("unknown Best Match kind"),
        }
    }

    pub fn placeholder_svg(&self) -> String {
        Placeholder::from_name(&self.artwork_placeholder).svg()
    }
}

#[derive(Debug)]
pub struct Results {
    pub query: String,
    pub artists: Category<ArtistMatch>,
    pub albums: Category<AlbumMatch>,
    pub tracks: Category<TrackMatch>,
    pub best_matches: Vec<BestMatch>,
    pub show_best_matches: bool,
    pub total: usize,
    pub status: String,
}

#[derive(Debug)]
pub struct BrowseResults<T> {
    pub query: String,
    pub items: Vec<T>,
    pub pagination: Pagination,
}

impl Results {
    pub fn blank() -> Self {
        Self {
            query: String::new(),
            artists: Category {
                items: Vec::new(),
                pagination: empty_pagination("Artist", "Artists"),
            },
            albums: Category {
                items: Vec::new(),
                pagination: empty_pagination("Album", "Albums"),
            },
            tracks: Category {
                items: Vec::new(),
                pagination: empty_pagination("Track", "Tracks"),
            },
            best_matches: Vec::new(),
            show_best_matches: false,
            total: 0,
            status: "Enter an Artist, Album, or Track name to search your Library.".to_string(),
        }
    }
}

fn count_word<'a>(count: usize, singular: &'a str, plural: &'a str) -> &'a str {
    if count == 1 { singular } else { plural }
}

fn result_status(query: &str, artists: usize, albums: usize, tracks: usize) -> String {
    let total = artists + albums + tracks;
    if total == 0 {
        return format!("No Artists, Albums, or Tracks match “{query}”.");
    }
    format!(
        "{total} {} for “{query}”: {artists} {}, {albums} {}, {tracks} {}.",
        count_word(total, "result", "results"),
        count_word(artists, "Artist", "Artists"),
        count_word(albums, "Album", "Albums"),
        count_word(tracks, "Track", "Tracks"),
    )
}

fn percent_encode(value: &str) -> String {
    let mut output = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            output.push(byte as char);
        } else if byte == b' ' {
            output.push('+');
        } else {
            output.push_str(&format!("%{byte:02X}"));
        }
    }
    output
}

fn search_url(query: &str, pages: Pages) -> String {
    let mut url = format!("/search?q={}", percent_encode(query));
    if pages.artists > 1 {
        url.push_str(&format!("&artist_page={}", pages.artists));
    }
    if pages.albums > 1 {
        url.push_str(&format!("&album_page={}", pages.albums));
    }
    if pages.tracks > 1 {
        url.push_str(&format!("&track_page={}", pages.tracks));
    }
    url
}

fn browse_url(path: &str, query: &str, page: usize) -> String {
    let mut url = path.to_string();
    let mut separator = '?';
    if !query.is_empty() {
        url.push_str(&format!("{separator}q={}", percent_encode(query)));
        separator = '&';
    }
    if page > 1 {
        url.push_str(&format!("{separator}page={page}"));
    }
    url
}

async fn load_artists(
    pool: &SqlitePool,
    query: &str,
    requested_page: usize,
) -> Result<RawPage<ArtistMatch>, sqlx::Error> {
    let total = sqlx::query_scalar::<_, i64>(
        "WITH search(q) AS (SELECT ?) \
         SELECT COUNT(*) FROM artists ar CROSS JOIN search \
         WHERE (search.q = '' OR instr(lower(ar.name), lower(search.q)) > 0) AND ( \
           EXISTS ( \
             SELECT 1 FROM albums a JOIN tracks t ON t.album_id = a.id \
             WHERE a.album_artist_id = ar.id AND t.preferred_media_file_id IS NOT NULL \
           ) OR EXISTS ( \
             SELECT 1 FROM track_artists ta JOIN tracks t ON t.id = ta.track_id \
             WHERE ta.artist_id = ar.id AND t.preferred_media_file_id IS NOT NULL \
           ) \
         )",
    )
    .bind(query)
    .fetch_one(pool)
    .await?;
    let total = total.max(0) as usize;
    let page = clamp_page(requested_page, total);
    if total == 0 {
        return Ok(RawPage {
            items: Vec::new(),
            total,
            page,
        });
    }

    let items = sqlx::query_as::<_, ArtistMatch>(
        "WITH search(q) AS (SELECT ?) \
         SELECT ar.id, ar.name, \
           (SELECT COUNT(DISTINCT t.album_id) FROM tracks t \
            WHERE t.preferred_media_file_id IS NOT NULL AND ( \
              EXISTS (SELECT 1 FROM albums a WHERE a.id = t.album_id AND a.album_artist_id = ar.id) \
              OR EXISTS (SELECT 1 FROM track_artists ta WHERE ta.track_id = t.id AND ta.artist_id = ar.id) \
            )) AS album_count, \
           (SELECT COUNT(*) FROM tracks t \
            WHERE t.preferred_media_file_id IS NOT NULL AND ( \
              EXISTS (SELECT 1 FROM albums a WHERE a.id = t.album_id AND a.album_artist_id = ar.id) \
              OR EXISTS (SELECT 1 FROM track_artists ta WHERE ta.track_id = t.id AND ta.artist_id = ar.id) \
            )) AS track_count, \
           CASE \
             WHEN search.q = '' THEN 3 \
             WHEN lower(ar.name) = lower(search.q) THEN 0 \
             WHEN substr(lower(ar.name), 1, length(search.q)) = lower(search.q) THEN 1 \
             ELSE 2 END AS relevance, \
           CASE \
             WHEN search.q = '' THEN 3 \
             WHEN lower(ar.name) = lower(search.q) THEN 0 \
             WHEN substr(lower(ar.name), 1, length(search.q)) = lower(search.q) THEN 1 \
             ELSE 2 END AS direct_relevance \
         FROM artists ar CROSS JOIN search \
         WHERE (search.q = '' OR instr(lower(ar.name), lower(search.q)) > 0) AND ( \
           EXISTS ( \
             SELECT 1 FROM albums a JOIN tracks t ON t.album_id = a.id \
             WHERE a.album_artist_id = ar.id AND t.preferred_media_file_id IS NOT NULL \
           ) OR EXISTS ( \
             SELECT 1 FROM track_artists ta JOIN tracks t ON t.id = ta.track_id \
             WHERE ta.artist_id = ar.id AND t.preferred_media_file_id IS NOT NULL \
           ) \
         ) \
         ORDER BY direct_relevance, relevance, lower(ar.name), ar.name, ar.id \
         LIMIT ? OFFSET ?",
    )
    .bind(query)
    .bind(PAGE_SIZE as i64)
    .bind(((page - 1) * PAGE_SIZE) as i64)
    .fetch_all(pool)
    .await?;

    Ok(RawPage { items, total, page })
}

async fn load_albums(
    pool: &SqlitePool,
    query: &str,
    requested_page: usize,
    include_artist_matches: bool,
) -> Result<RawPage<AlbumMatch>, sqlx::Error> {
    let total = sqlx::query_scalar::<_, i64>(
        "WITH search(q, expand) AS (SELECT ?, ?) \
         SELECT COUNT(*) FROM albums a \
         JOIN artists ar ON ar.id = a.album_artist_id CROSS JOIN search \
         WHERE EXISTS ( \
           SELECT 1 FROM tracks t \
           WHERE t.album_id = a.id AND t.preferred_media_file_id IS NOT NULL \
         ) AND (search.q = '' OR instr(lower(a.title), lower(search.q)) > 0 \
           OR (search.expand AND (instr(lower(ar.name), lower(search.q)) > 0 OR EXISTS ( \
             SELECT 1 FROM tracks match_t \
             JOIN track_artists match_ta ON match_ta.track_id = match_t.id \
             JOIN artists match_ar ON match_ar.id = match_ta.artist_id \
             WHERE match_t.album_id = a.id AND match_t.preferred_media_file_id IS NOT NULL \
               AND instr(lower(match_ar.name), lower(search.q)) > 0 \
           ))))",
    )
    .bind(query)
    .bind(include_artist_matches)
    .fetch_one(pool)
    .await?;
    let total = total.max(0) as usize;
    let page = clamp_page(requested_page, total);
    if total == 0 {
        return Ok(RawPage {
            items: Vec::new(),
            total,
            page,
        });
    }

    let items = sqlx::query_as::<_, AlbumMatch>(
        "WITH search(q, expand) AS (SELECT ?, ?) \
         SELECT a.id, a.title, ar.name AS album_artist_name, \
           (SELECT COUNT(*) FROM tracks t \
            WHERE t.album_id = a.id AND t.preferred_media_file_id IS NOT NULL) AS track_count, \
           CASE \
             WHEN search.q = '' THEN 3 \
             WHEN lower(a.title) = lower(search.q) THEN 0 \
             WHEN search.expand AND (lower(ar.name) = lower(search.q) OR EXISTS ( \
               SELECT 1 FROM tracks match_t \
               JOIN track_artists match_ta ON match_ta.track_id = match_t.id \
               JOIN artists match_ar ON match_ar.id = match_ta.artist_id \
               WHERE match_t.album_id = a.id AND match_t.preferred_media_file_id IS NOT NULL \
                 AND lower(match_ar.name) = lower(search.q) \
             )) THEN 0 \
             WHEN substr(lower(a.title), 1, length(search.q)) = lower(search.q) THEN 1 \
             WHEN search.expand AND (substr(lower(ar.name), 1, length(search.q)) = lower(search.q) \
               OR EXISTS ( \
                 SELECT 1 FROM tracks match_t \
                 JOIN track_artists match_ta ON match_ta.track_id = match_t.id \
                 JOIN artists match_ar ON match_ar.id = match_ta.artist_id \
                 WHERE match_t.album_id = a.id AND match_t.preferred_media_file_id IS NOT NULL \
                   AND substr(lower(match_ar.name), 1, length(search.q)) = lower(search.q) \
               )) THEN 1 \
             ELSE 2 END AS relevance, \
           CASE \
             WHEN search.q = '' THEN 3 \
             WHEN lower(a.title) = lower(search.q) THEN 0 \
             WHEN substr(lower(a.title), 1, length(search.q)) = lower(search.q) THEN 1 \
             WHEN instr(lower(a.title), lower(search.q)) > 0 THEN 2 \
             ELSE 3 END AS direct_relevance \
         FROM albums a \
         JOIN artists ar ON ar.id = a.album_artist_id CROSS JOIN search \
         WHERE EXISTS ( \
           SELECT 1 FROM tracks t \
           WHERE t.album_id = a.id AND t.preferred_media_file_id IS NOT NULL \
         ) AND (search.q = '' OR instr(lower(a.title), lower(search.q)) > 0 \
           OR (search.expand AND (instr(lower(ar.name), lower(search.q)) > 0 OR EXISTS ( \
             SELECT 1 FROM tracks match_t \
             JOIN track_artists match_ta ON match_ta.track_id = match_t.id \
             JOIN artists match_ar ON match_ar.id = match_ta.artist_id \
             WHERE match_t.album_id = a.id AND match_t.preferred_media_file_id IS NOT NULL \
               AND instr(lower(match_ar.name), lower(search.q)) > 0 \
           )))) \
         ORDER BY direct_relevance, relevance, lower(a.title), a.title, a.id \
         LIMIT ? OFFSET ?",
    )
    .bind(query)
    .bind(include_artist_matches)
    .bind(PAGE_SIZE as i64)
    .bind(((page - 1) * PAGE_SIZE) as i64)
    .fetch_all(pool)
    .await?;

    Ok(RawPage { items, total, page })
}

async fn load_tracks(
    pool: &SqlitePool,
    query: &str,
    requested_page: usize,
) -> Result<RawPage<TrackMatch>, sqlx::Error> {
    let total = sqlx::query_scalar::<_, i64>(
        "WITH search(q) AS (SELECT ?) \
         SELECT COUNT(*) FROM tracks t \
         JOIN albums a ON a.id = t.album_id \
         JOIN artists album_artist ON album_artist.id = a.album_artist_id CROSS JOIN search \
         WHERE t.preferred_media_file_id IS NOT NULL AND (search.q = '' \
           OR instr(lower(t.title), lower(search.q)) > 0 \
           OR instr(lower(album_artist.name), lower(search.q)) > 0 OR EXISTS ( \
             SELECT 1 FROM track_artists match_ta \
             JOIN artists match_ar ON match_ar.id = match_ta.artist_id \
             WHERE match_ta.track_id = t.id \
               AND instr(lower(match_ar.name), lower(search.q)) > 0 \
           ))",
    )
    .bind(query)
    .fetch_one(pool)
    .await?;
    let total = total.max(0) as usize;
    let page = clamp_page(requested_page, total);
    if total == 0 {
        return Ok(RawPage {
            items: Vec::new(),
            total,
            page,
        });
    }

    let items = sqlx::query_as::<_, TrackMatch>(
        "WITH search(q) AS (SELECT ?) \
         SELECT t.id, t.title, \
           COALESCE(( \
             SELECT group_concat(ordered_artists.name, ', ') FROM ( \
               SELECT ar.name AS name FROM track_artists ta \
               JOIN artists ar ON ar.id = ta.artist_id \
               WHERE ta.track_id = t.id ORDER BY ta.position, ar.name \
             ) ordered_artists \
           ), album_artist.name) AS artist_names, \
           a.title AS album_title, \
           CASE \
             WHEN search.q = '' THEN 3 \
             WHEN lower(t.title) = lower(search.q) \
               OR lower(album_artist.name) = lower(search.q) OR EXISTS ( \
                 SELECT 1 FROM track_artists match_ta \
                 JOIN artists match_ar ON match_ar.id = match_ta.artist_id \
                 WHERE match_ta.track_id = t.id AND lower(match_ar.name) = lower(search.q) \
               ) THEN 0 \
             WHEN substr(lower(t.title), 1, length(search.q)) = lower(search.q) \
               OR substr(lower(album_artist.name), 1, length(search.q)) = lower(search.q) \
               OR EXISTS ( \
                 SELECT 1 FROM track_artists match_ta \
                 JOIN artists match_ar ON match_ar.id = match_ta.artist_id \
                 WHERE match_ta.track_id = t.id \
                   AND substr(lower(match_ar.name), 1, length(search.q)) = lower(search.q) \
               ) THEN 1 \
             ELSE 2 END AS relevance, \
           CASE \
             WHEN search.q = '' THEN 3 \
             WHEN lower(t.title) = lower(search.q) THEN 0 \
             WHEN substr(lower(t.title), 1, length(search.q)) = lower(search.q) THEN 1 \
             WHEN instr(lower(t.title), lower(search.q)) > 0 THEN 2 \
             ELSE 3 END AS direct_relevance \
         FROM tracks t \
         JOIN albums a ON a.id = t.album_id \
         JOIN artists album_artist ON album_artist.id = a.album_artist_id CROSS JOIN search \
         WHERE t.preferred_media_file_id IS NOT NULL AND (search.q = '' \
           OR instr(lower(t.title), lower(search.q)) > 0 \
           OR instr(lower(album_artist.name), lower(search.q)) > 0 OR EXISTS ( \
             SELECT 1 FROM track_artists match_ta \
             JOIN artists match_ar ON match_ar.id = match_ta.artist_id \
             WHERE match_ta.track_id = t.id \
               AND instr(lower(match_ar.name), lower(search.q)) > 0 \
           )) \
         ORDER BY direct_relevance, relevance, lower(t.title), t.title, t.id \
         LIMIT ? OFFSET ?",
    )
    .bind(query)
    .bind(PAGE_SIZE as i64)
    .bind(((page - 1) * PAGE_SIZE) as i64)
    .fetch_all(pool)
    .await?;

    Ok(RawPage { items, total, page })
}

/// Direct name/title matches precede Artist-expanded rows. Within those two
/// groups, exact/prefix/substring relevance and deterministic tie-breakers apply.
fn compare_best(left: &BestMatch, right: &BestMatch) -> std::cmp::Ordering {
    left.direct_relevance
        .cmp(&right.direct_relevance)
        .then_with(|| left.relevance.cmp(&right.relevance))
        .then_with(|| left.kind_order.cmp(&right.kind_order))
        .then_with(|| left.normalized_title.cmp(&right.normalized_title))
        .then_with(|| left.raw_title.cmp(&right.raw_title))
        .then_with(|| left.id.cmp(&right.id))
}

fn select_diverse_group(group: Vec<BestMatch>, limit: usize) -> Vec<BestMatch> {
    debug_assert!(group.len() > limit);
    debug_assert!(
        group
            .windows(2)
            .all(|pair| (pair[0].direct_relevance, pair[0].relevance)
                == (pair[1].direct_relevance, pair[1].relevance))
    );

    let mut selected = Vec::with_capacity(limit);
    let mut deferred = Vec::new();
    let mut represented = [false; 3];
    for item in group {
        let kind = item.kind_order as usize;
        if selected.len() < limit && !represented[kind] {
            represented[kind] = true;
            selected.push(item);
        } else {
            deferred.push(item);
        }
    }
    for item in deferred {
        if selected.len() == limit {
            break;
        }
        selected.push(item);
    }
    debug_assert_eq!(selected.len(), limit);
    selected
}

fn best_matches(
    artists: &[ArtistMatch],
    albums: &[AlbumMatch],
    tracks: &[TrackMatch],
) -> Vec<BestMatch> {
    let mut best = Vec::new();
    best.extend(
        artists
            .iter()
            .take(BEST_MATCH_LIMIT)
            .map(|artist| BestMatch {
                id: artist.id,
                title: artist.name.clone(),
                kind_label: "Artist",
                kind_slug: "artist",
                meta: format!(
                    "{} {} · {} {}",
                    artist.album_count,
                    count_word(artist.album_count.max(0) as usize, "Album", "Albums"),
                    artist.track_count,
                    count_word(artist.track_count.max(0) as usize, "Track", "Tracks")
                ),
                url: format!("/artists/{}", artist.id),
                relevance: artist.relevance,
                direct_relevance: artist.direct_relevance,
                kind_order: 0,
                normalized_title: artist.name.to_ascii_lowercase(),
                raw_title: artist.name.clone(),
                artwork_placeholder: artist.name.clone(),
            }),
    );
    best.extend(albums.iter().take(BEST_MATCH_LIMIT).map(|album| BestMatch {
        id: album.id,
        title: album.title.clone(),
        kind_label: "Album",
        kind_slug: "album",
        meta: format!(
            "{} · {} {}",
            album.album_artist_name,
            album.track_count,
            count_word(album.track_count.max(0) as usize, "Track", "Tracks")
        ),
        url: format!("/albums/{}", album.id),
        relevance: album.relevance,
        direct_relevance: album.direct_relevance,
        kind_order: 1,
        normalized_title: album.title.to_ascii_lowercase(),
        raw_title: album.title.clone(),
        artwork_placeholder: album.title.clone(),
    }));
    best.extend(tracks.iter().take(BEST_MATCH_LIMIT).map(|track| BestMatch {
        id: track.id,
        title: track.title.clone(),
        kind_label: "Track",
        kind_slug: "track",
        meta: format!("{} · {}", track.artist_names, track.album_title),
        url: format!("/tracks/{}", track.id),
        relevance: track.relevance,
        direct_relevance: track.direct_relevance,
        kind_order: 2,
        normalized_title: track.title.to_ascii_lowercase(),
        raw_title: track.title.clone(),
        artwork_placeholder: track.album_title.clone(),
    }));

    best.sort_by(compare_best);
    if best.len() > BEST_MATCH_LIMIT {
        // Fill complete rank groups before considering a lower-ranked group.
        // Diversity is allowed only inside one identical direct/expansion rank
        // group, so it can never displace a better direct or relevance match.
        let mut ranked = best.into_iter().peekable();
        let mut selected = Vec::with_capacity(BEST_MATCH_LIMIT);
        while selected.len() < BEST_MATCH_LIMIT {
            let Some(first) = ranked.next() else {
                break;
            };
            let rank = (first.direct_relevance, first.relevance);
            let mut group = vec![first];
            while ranked
                .peek()
                .map(|item| (item.direct_relevance, item.relevance) == rank)
                .unwrap_or(false)
            {
                group.push(ranked.next().expect("peeked Best match must exist"));
            }

            let remaining = BEST_MATCH_LIMIT - selected.len();
            if group.len() <= remaining {
                selected.extend(group);
            } else {
                selected.extend(select_diverse_group(group, remaining));
                break;
            }
        }
        best = selected;
    }
    best.sort_by(compare_best);
    best.truncate(BEST_MATCH_LIMIT);
    best
}

pub async fn search(
    pool: &SqlitePool,
    query: &str,
    requested: Pages,
) -> Result<Results, sqlx::Error> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Results::blank());
    }
    let requested = Pages {
        artists: requested.artists.max(1),
        albums: requested.albums.max(1),
        tracks: requested.tracks.max(1),
    };

    let artist_rows = load_artists(pool, query, requested.artists).await?;
    let album_rows = load_albums(pool, query, requested.albums, true).await?;
    let track_rows = load_tracks(pool, query, requested.tracks).await?;
    let actual = Pages {
        artists: artist_rows.page,
        albums: album_rows.page,
        tracks: track_rows.page,
    };
    let total = artist_rows.total + album_rows.total + track_rows.total;
    let status = result_status(query, artist_rows.total, album_rows.total, track_rows.total);
    let show_best_matches = actual == Pages::first();

    let artist_pagination = pagination_for(&artist_rows, "Artist", "Artists", |page| {
        let mut pages = actual;
        pages.artists = page;
        search_url(query, pages)
    });
    let album_pagination = pagination_for(&album_rows, "Album", "Albums", |page| {
        let mut pages = actual;
        pages.albums = page;
        search_url(query, pages)
    });
    let track_pagination = pagination_for(&track_rows, "Track", "Tracks", |page| {
        let mut pages = actual;
        pages.tracks = page;
        search_url(query, pages)
    });
    let best_matches = if show_best_matches {
        best_matches(&artist_rows.items, &album_rows.items, &track_rows.items)
    } else {
        Vec::new()
    };

    Ok(Results {
        query: query.to_string(),
        artists: Category {
            items: artist_rows.items,
            pagination: artist_pagination,
        },
        albums: Category {
            items: album_rows.items,
            pagination: album_pagination,
        },
        tracks: Category {
            items: track_rows.items,
            pagination: track_pagination,
        },
        best_matches,
        show_best_matches,
        total,
        status,
    })
}

pub async fn browse_artists(
    pool: &SqlitePool,
    query: &str,
    requested_page: usize,
) -> Result<BrowseResults<ArtistMatch>, sqlx::Error> {
    let query = query.trim();
    let raw = load_artists(pool, query, requested_page.max(1)).await?;
    let pagination = pagination_for(&raw, "Artist", "Artists", |page| {
        browse_url("/artists", query, page)
    });
    Ok(BrowseResults {
        query: query.to_string(),
        items: raw.items,
        pagination,
    })
}

pub async fn browse_albums(
    pool: &SqlitePool,
    query: &str,
    requested_page: usize,
) -> Result<BrowseResults<AlbumMatch>, sqlx::Error> {
    let query = query.trim();
    let raw = load_albums(pool, query, requested_page.max(1), false).await?;
    let pagination = pagination_for(&raw, "Album", "Albums", |page| {
        browse_url("/albums", query, page)
    });
    Ok(BrowseResults {
        query: query.to_string(),
        items: raw.items,
        pagination,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    async fn pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        for statement in [
            "CREATE TABLE artists (id INTEGER PRIMARY KEY, name TEXT NOT NULL UNIQUE)",
            "CREATE TABLE albums (id INTEGER PRIMARY KEY, title TEXT NOT NULL, album_artist_id INTEGER NOT NULL, UNIQUE(title, album_artist_id))",
            "CREATE TABLE tracks (id INTEGER PRIMARY KEY, title TEXT NOT NULL, album_id INTEGER NOT NULL, preferred_media_file_id INTEGER)",
            "CREATE TABLE track_artists (track_id INTEGER NOT NULL, artist_id INTEGER NOT NULL, position INTEGER NOT NULL, PRIMARY KEY(track_id, artist_id))",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }
        pool
    }

    async fn add_track(
        pool: &SqlitePool,
        id: i64,
        title: &str,
        artist: &str,
        album: &str,
        available: bool,
    ) {
        sqlx::query("INSERT OR IGNORE INTO artists (id, name) VALUES (?, ?)")
            .bind(id)
            .bind(artist)
            .execute(pool)
            .await
            .unwrap();
        let artist_id = sqlx::query_scalar::<_, i64>("SELECT id FROM artists WHERE name = ?")
            .bind(artist)
            .fetch_one(pool)
            .await
            .unwrap();
        sqlx::query("INSERT OR IGNORE INTO albums (id, title, album_artist_id) VALUES (?, ?, ?)")
            .bind(id)
            .bind(album)
            .bind(artist_id)
            .execute(pool)
            .await
            .unwrap();
        let album_id = sqlx::query_scalar::<_, i64>(
            "SELECT id FROM albums WHERE title = ? AND album_artist_id = ?",
        )
        .bind(album)
        .bind(artist_id)
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO tracks (id, title, album_id, preferred_media_file_id) VALUES (?, ?, ?, ?)",
        )
        .bind(id)
        .bind(title)
        .bind(album_id)
        .bind(available.then_some(id))
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO track_artists (track_id, artist_id, position) VALUES (?, ?, 0)")
            .bind(id)
            .bind(artist_id)
            .execute(pool)
            .await
            .unwrap();
    }

    fn best_stub(kind_order: u8, title: &str) -> BestMatch {
        let (kind_label, kind_slug) = match kind_order {
            0 => ("Artist", "artist"),
            1 => ("Album", "album"),
            _ => ("Track", "track"),
        };
        BestMatch {
            id: i64::from(kind_order),
            title: title.to_string(),
            kind_label,
            kind_slug,
            meta: String::new(),
            url: String::new(),
            relevance: 1,
            direct_relevance: 1,
            kind_order,
            normalized_title: title.to_ascii_lowercase(),
            raw_title: title.to_string(),
            artwork_placeholder: title.to_string(),
        }
    }

    #[test]
    fn best_match_case_only_ties_use_raw_title_before_id() {
        let mut upper = best_stub(0, "Same");
        upper.id = 2;
        let mut lower = best_stub(0, "same");
        lower.id = 1;
        assert_eq!(upper.normalized_title, lower.normalized_title);
        assert_eq!(compare_best(&upper, &lower), std::cmp::Ordering::Less);
    }

    #[test]
    fn diversity_respects_small_remaining_slot_boundaries() {
        for limit in 1..=2 {
            let mut group = vec![
                best_stub(0, "Artist A"),
                best_stub(0, "Artist B"),
                best_stub(1, "Album"),
                best_stub(2, "Track"),
            ];
            group.sort_by(compare_best);
            let selected = select_diverse_group(group, limit);
            assert_eq!(selected.len(), limit);
            assert!(
                selected
                    .iter()
                    .all(|item| item.direct_relevance == 1 && item.relevance == 1)
            );
        }
    }

    #[test]
    fn ranking_uses_exact_prefix_then_literal_substring_boundaries() {
        assert_eq!(rank_text(" Needle ", "needle"), Some(MatchRank::Exact));
        assert_eq!(
            rank_text("needle", "Needle Artist"),
            Some(MatchRank::Prefix)
        );
        assert_eq!(
            rank_text("needle", "The Needle Artist"),
            Some(MatchRank::Substring)
        );
        assert_eq!(rank_text("needle", "Unrelated"), None);
        assert_eq!(rank_text(" ", "Needle"), None);
        assert_eq!(
            rank_text("100%", "100% Hits"),
            Some(MatchRank::Prefix),
            "percent is literal rather than a LIKE wildcard"
        );
        assert_eq!(rank_text("%", "100% Hits"), Some(MatchRank::Substring));
        assert_eq!(rank_text("_", "Needle"), None);
    }

    #[test]
    fn ranking_helper_does_not_claim_unicode_casefolding() {
        assert_eq!(rank_text("BJÖRK", "BJÖRK"), Some(MatchRank::Exact));
        assert_eq!(
            rank_text("björk", "BJÖRK"),
            None,
            "SQLite lower() and this helper both preserve the existing ASCII-only case rule"
        );
    }

    #[test]
    fn page_boundaries_are_normalized_clamped_and_shareable() {
        for invalid in [None, Some(""), Some("0"), Some("-2"), Some("nope")] {
            assert_eq!(page_number(invalid), 1);
        }
        assert_eq!(page_number(Some("999999999999999999999999")), 1);
        assert_eq!(page_number(Some("2")), 2);
        assert_eq!(total_pages(0), 1);
        assert_eq!(total_pages(1), 1);
        assert_eq!(total_pages(25), 1);
        assert_eq!(total_pages(26), 2);
        assert_eq!(total_pages(50), 2);
        assert_eq!(total_pages(51), 3);
        assert_eq!(clamp_page(99, 51), 3);
        assert_eq!(clamp_page(0, 51), 1);

        let raw = RawPage {
            items: vec![1],
            total: 51,
            page: 2,
        };
        let pages = Pages {
            artists: 2,
            albums: 3,
            tracks: 1,
        };
        let pagination = pagination_for(&raw, "Artist", "Artists", |page| {
            let mut changed = pages;
            changed.artists = page;
            search_url("Needle & Thread", changed)
        });
        assert_eq!(pagination.start, 26);
        assert_eq!(pagination.end, 50);
        assert_eq!(pagination.summary, "Showing 26–50 of 51 Artists.");
        assert_eq!(
            pagination.previous_url.as_deref(),
            Some("/search?q=Needle+%26+Thread&album_page=3")
        );
        assert_eq!(
            pagination.next_url.as_deref(),
            Some("/search?q=Needle+%26+Thread&artist_page=3&album_page=3")
        );
        assert_eq!(browse_url("/artists", "", 1), "/artists");
        assert_eq!(browse_url("/albums", "A B", 2), "/albums?q=A+B&page=2");
    }

    #[tokio::test]
    async fn sql_search_preserves_the_existing_ascii_only_case_rules() {
        let pool = pool().await;
        add_track(&pool, 1, "Track", "BJÖRK", "Album", true).await;
        assert_eq!(
            search(&pool, "björk", Pages::first()).await.unwrap().total,
            0
        );
        let exact = search(&pool, "BJÖRK", Pages::first()).await.unwrap();
        assert_eq!(exact.artists.pagination.total, 1);
        assert_eq!(exact.artists.items[0].name, "BJÖRK");
    }

    #[tokio::test]
    async fn production_sql_treats_like_wildcards_as_literal_characters() {
        let pool = pool().await;
        add_track(
            &pool,
            1,
            "100%_Literal",
            "Percent%Artist",
            "Under_score",
            true,
        )
        .await;
        add_track(
            &pool,
            2,
            "1000XLiteral",
            "PercentXArtist",
            "UnderXscore",
            true,
        )
        .await;

        let percent = search(&pool, "%", Pages::first()).await.unwrap();
        assert_eq!(percent.total, 3);
        assert_eq!(percent.artists.items[0].name, "Percent%Artist");
        assert_eq!(percent.albums.items[0].title, "Under_score");
        assert_eq!(percent.tracks.items[0].title, "100%_Literal");

        let underscore = search(&pool, "_", Pages::first()).await.unwrap();
        assert_eq!(underscore.total, 2);
        assert_eq!(underscore.artists.pagination.total, 0);
        assert_eq!(underscore.albums.items[0].title, "Under_score");
        assert_eq!(underscore.tracks.items[0].title, "100%_Literal");

        let browse = browse_artists(&pool, "%", 1).await.unwrap();
        assert_eq!(browse.pagination.total, 1);
        assert_eq!(browse.items[0].name, "Percent%Artist");
    }

    #[tokio::test]
    async fn artist_search_orders_exact_prefix_and_substring() {
        let pool = pool().await;
        add_track(&pool, 1, "One", "A Needle", "Album One", true).await;
        add_track(&pool, 2, "Two", "Needle Artist", "Album Two", true).await;
        add_track(&pool, 3, "Three", "Needle", "Album Three", true).await;

        let results = search(&pool, "needle", Pages::first()).await.unwrap();
        let names: Vec<_> = results
            .artists
            .items
            .iter()
            .map(|artist| artist.name.as_str())
            .collect();
        assert_eq!(names, ["Needle", "Needle Artist", "A Needle"]);
        assert_eq!(results.artists.items[0].relevance, 0);
        assert_eq!(results.artists.items[1].relevance, 1);
        assert_eq!(results.artists.items[2].relevance, 2);
    }

    #[tokio::test]
    async fn album_and_track_search_use_the_same_relevance_boundaries() {
        let album_pool = pool().await;
        add_track(&album_pool, 1, "One", "Artist", "A Needle", true).await;
        add_track(&album_pool, 2, "Two", "Artist", "Needle Deluxe", true).await;
        add_track(&album_pool, 3, "Three", "Artist", "Needle", true).await;
        let albums = search(&album_pool, "needle", Pages::first()).await.unwrap();
        let titles: Vec<_> = albums
            .albums
            .items
            .iter()
            .map(|album| album.title.as_str())
            .collect();
        assert_eq!(titles, ["Needle", "Needle Deluxe", "A Needle"]);

        let track_pool = pool().await;
        add_track(&track_pool, 1, "A Needle", "Artist", "Album One", true).await;
        add_track(&track_pool, 2, "Needle Deluxe", "Artist", "Album Two", true).await;
        add_track(&track_pool, 3, "Needle", "Artist", "Album Three", true).await;
        let tracks = search(&track_pool, "needle", Pages::first()).await.unwrap();
        let titles: Vec<_> = tracks
            .tracks
            .items
            .iter()
            .map(|track| track.title.as_str())
            .collect();
        assert_eq!(titles, ["Needle", "Needle Deluxe", "A Needle"]);
    }

    #[tokio::test]
    async fn artist_query_leads_to_available_albums_and_tracks() {
        let pool = pool().await;
        add_track(&pool, 1, "First Track", "Needle", "First Album", true).await;
        add_track(&pool, 2, "Second Track", "Needle", "First Album", true).await;
        add_track(
            &pool,
            3,
            "Hidden Track",
            "Needle Hidden",
            "Hidden Album",
            false,
        )
        .await;

        let results = search(&pool, "Needle", Pages::first()).await.unwrap();
        assert_eq!(results.artists.pagination.total, 1);
        assert_eq!(results.artists.items[0].name, "Needle");
        assert_eq!(results.albums.pagination.total, 1);
        assert_eq!(results.albums.items[0].title, "First Album");
        assert_eq!(results.tracks.pagination.total, 2);
        assert_eq!(results.best_matches[0].kind_label, "Artist");
        assert_eq!(results.best_matches[0].title, "Needle");
        assert!(
            results
                .best_matches
                .iter()
                .any(|item| item.kind_label == "Album" && item.title == "First Album")
        );
        assert!(
            results
                .best_matches
                .iter()
                .any(|item| item.kind_label == "Track" && item.title == "First Track")
        );
        assert!(!results.status.contains("Hidden"));
    }

    #[tokio::test]
    async fn direct_title_matches_survive_a_large_artist_expansion() {
        let pool = pool().await;
        for id in 1..=8 {
            add_track(
                &pool,
                id,
                &format!("Expanded {id}"),
                "Needle",
                "Expanded Album",
                true,
            )
            .await;
        }
        add_track(&pool, 20, "Needle Direct", "Other", "Direct Album", true).await;
        add_track(&pool, 21, "A Needle Direct", "Other", "Direct Album", true).await;

        let results = search(&pool, "Needle", Pages::first()).await.unwrap();
        assert_eq!(results.tracks.items[0].title, "Needle Direct");
        assert_eq!(results.tracks.items[0].direct_relevance, 1);
        assert_eq!(results.tracks.items[1].title, "A Needle Direct");
        assert_eq!(results.tracks.items[1].direct_relevance, 2);
        assert_eq!(results.tracks.items[2].direct_relevance, 3);

        let prefix = results
            .best_matches
            .iter()
            .position(|item| item.title == "Needle Direct")
            .expect("direct prefix match must survive candidate selection");
        let substring = results
            .best_matches
            .iter()
            .position(|item| item.title == "A Needle Direct")
            .expect("direct substring match must survive candidate selection");
        let expanded = results
            .best_matches
            .iter()
            .position(|item| item.title == "Expanded 1")
            .expect("the Best matches group should still include Artist expansion");
        assert!(prefix < substring && substring < expanded);
        assert!(
            results
                .best_matches
                .iter()
                .any(|item| item.title == "Expanded Album"),
            "diversity within one rank group should retain Album and Track representation"
        );
    }

    #[tokio::test]
    async fn category_pages_reach_every_match_and_clamp_out_of_range_pages() {
        let pool = pool().await;
        for id in 1..=51 {
            add_track(
                &pool,
                id,
                &format!("Track {id:02}"),
                &format!("Needle {id:02}"),
                &format!("Album {id:02}"),
                true,
            )
            .await;
        }

        let mut names = Vec::new();
        for page in 1..=3 {
            let results = search(
                &pool,
                "Needle",
                Pages {
                    artists: page,
                    ..Pages::first()
                },
            )
            .await
            .unwrap();
            assert_eq!(results.artists.pagination.page, page);
            assert_eq!(results.artists.pagination.total, 51);
            assert_eq!(
                results.artists.items.len(),
                if page < 3 { PAGE_SIZE } else { 1 }
            );
            assert_eq!(results.show_best_matches, page == 1);
            if page == 1 {
                assert_eq!(results.best_matches.len(), BEST_MATCH_LIMIT);
                assert!(
                    results
                        .best_matches
                        .iter()
                        .all(|item| { item.kind_label == "Artist" && item.direct_relevance == 1 }),
                    "Artist-expanded rows must not displace better direct Artist matches"
                );
            }
            names.extend(
                results
                    .artists
                    .items
                    .iter()
                    .map(|artist| artist.name.clone()),
            );
        }
        names.sort();
        names.dedup();
        assert_eq!(names.len(), 51, "every Artist is reachable exactly once");

        let mut album_ids = Vec::new();
        let mut track_ids = Vec::new();
        for page in 1..=3 {
            let albums = search(
                &pool,
                "Needle",
                Pages {
                    albums: page,
                    ..Pages::first()
                },
            )
            .await
            .unwrap();
            assert_eq!(albums.albums.pagination.page, page);
            assert_eq!(albums.albums.pagination.total, 51);
            assert_eq!(
                albums.albums.items.len(),
                if page < 3 { PAGE_SIZE } else { 1 }
            );
            assert_eq!(albums.show_best_matches, page == 1);
            album_ids.extend(albums.albums.items.iter().map(|album| album.id));

            let tracks = search(
                &pool,
                "Needle",
                Pages {
                    tracks: page,
                    ..Pages::first()
                },
            )
            .await
            .unwrap();
            assert_eq!(tracks.tracks.pagination.page, page);
            assert_eq!(tracks.tracks.pagination.total, 51);
            assert_eq!(
                tracks.tracks.items.len(),
                if page < 3 { PAGE_SIZE } else { 1 }
            );
            assert_eq!(tracks.show_best_matches, page == 1);
            track_ids.extend(tracks.tracks.items.iter().map(|track| track.id));
        }
        album_ids.sort_unstable();
        album_ids.dedup();
        track_ids.sort_unstable();
        track_ids.dedup();
        assert_eq!(album_ids.len(), 51, "every Album is reachable exactly once");
        assert_eq!(track_ids.len(), 51, "every Track is reachable exactly once");

        let last_albums = search(
            &pool,
            "Needle",
            Pages {
                albums: 999,
                ..Pages::first()
            },
        )
        .await
        .unwrap();
        assert_eq!(last_albums.albums.pagination.page, 3);
        assert_eq!(last_albums.albums.items.len(), 1);
        let last_tracks = search(
            &pool,
            "Needle",
            Pages {
                tracks: 999,
                ..Pages::first()
            },
        )
        .await
        .unwrap();
        assert_eq!(last_tracks.tracks.pagination.page, 3);
        assert_eq!(last_tracks.tracks.items.len(), 1);

        let last = search(
            &pool,
            "Needle",
            Pages {
                artists: 999,
                ..Pages::first()
            },
        )
        .await
        .unwrap();
        assert_eq!(last.artists.pagination.page, 3);
        assert_eq!(last.artists.items.len(), 1);
        assert_eq!(last.artists.pagination.next_url, None);

        let first = search(
            &pool,
            "Needle",
            Pages {
                artists: 0,
                ..Pages::first()
            },
        )
        .await
        .unwrap();
        assert_eq!(first.artists.pagination.page, 1);
        assert!(first.artists.pagination.previous_url.is_none());
        assert!(
            first
                .artists
                .pagination
                .next_url
                .as_deref()
                .unwrap()
                .contains("artist_page=2")
        );
    }

    #[tokio::test]
    async fn blank_no_match_and_browse_pages_are_bounded() {
        let blank = Results::blank();
        assert_eq!(blank.total, 0);
        assert!(blank.status.starts_with("Enter an Artist"));

        let pool = pool().await;
        let no_match = search(&pool, "absent", Pages::first()).await.unwrap();
        assert_eq!(no_match.total, 0);
        assert!(no_match.status.contains("absent"));
        assert!(no_match.artists.items.is_empty());
        assert!(no_match.albums.items.is_empty());
        assert!(no_match.tracks.items.is_empty());

        for id in 1..=30 {
            add_track(
                &pool,
                id,
                &format!("Track {id:02}"),
                &format!("Needle {id:02}"),
                &format!("Album {id:02}"),
                true,
            )
            .await;
        }
        let first = browse_artists(&pool, "", 1).await.unwrap();
        assert_eq!(first.items.len(), 25);
        assert_eq!(first.pagination.total, 30);
        assert_eq!(first.pagination.summary, "Showing 1–25 of 30 Artists.");
        let second = browse_artists(&pool, "", 2).await.unwrap();
        assert_eq!(second.items.len(), 5);
        assert_eq!(second.pagination.summary, "Showing 26–30 of 30 Artists.");

        let first_albums = browse_albums(&pool, "", 1).await.unwrap();
        assert_eq!(first_albums.items.len(), 25);
        assert_eq!(first_albums.pagination.total, 30);
        assert_eq!(
            first_albums.pagination.summary,
            "Showing 1–25 of 30 Albums."
        );
        let second_albums = browse_albums(&pool, "", 2).await.unwrap();
        assert_eq!(second_albums.items.len(), 5);
        assert_eq!(
            second_albums.pagination.summary,
            "Showing 26–30 of 30 Albums."
        );

        let filtered = browse_artists(&pool, "Needle 2", 1).await.unwrap();
        assert_eq!(filtered.pagination.total, 10);
        assert_eq!(filtered.items.len(), 10);
        assert!(
            filtered
                .items
                .iter()
                .all(|artist| artist.name.contains("Needle 2"))
        );
        let albums = browse_albums(&pool, "Album 2", 1).await.unwrap();
        assert_eq!(albums.pagination.total, 10);
        assert_eq!(albums.items.len(), 10);
        assert!(
            albums
                .items
                .iter()
                .all(|album| album.title.contains("Album 2"))
        );

        let artist_only = browse_albums(&pool, "Needle 01", 1).await.unwrap();
        assert_eq!(
            artist_only.pagination.total, 0,
            "Albums browse is title-only even when an Artist name matches"
        );
        assert!(artist_only.items.is_empty());
        let global_expansion = search(&pool, "Needle 01", Pages::first()).await.unwrap();
        assert_eq!(global_expansion.albums.pagination.total, 1);
        assert_eq!(global_expansion.albums.items[0].title, "Album 01");
    }
}
