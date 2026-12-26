//! Offline-first, explicit User-initiated MusicBrainz/Picard pilot.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Sqlite, SqlitePool, Transaction};
use tokio::sync::Mutex;

use crate::library::normalize_component;
use crate::metadata_tags::IdentifierKind;

pub const PROVIDER: &str = "musicbrainz";
pub const DEFAULT_BASE_URL: &str = "https://musicbrainz.org/ws/2";
pub const CORE_LICENSE_CLASS: &str = "CC0-1.0";
pub const CORE_LICENSE_URL: &str = "https://creativecommons.org/publicdomain/zero/1.0/";
pub const SUPPLEMENTARY_LICENSE_CLASS: &str = "CC-BY-NC-SA-3.0";
pub const SUPPLEMENTARY_LICENSE_URL: &str = "https://creativecommons.org/licenses/by-nc-sa/3.0/";
pub const MATCHER_VERSION: &str = "musicbrainz-exact-v1";
pub const DURATION_TOLERANCE_MS: i64 = 2_000;
pub const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
pub const MIN_REQUEST_INTERVAL: Duration = Duration::from_secs(1);
pub const USER_AGENT: &str = concat!("MyBuddyMatt/", env!("CARGO_PKG_VERSION"),
    " (https://github.com/LoomyBunny/my-buddy-matt)");

const RAW_MODIFICATION: &str = "None; the raw response body is retained byte-for-byte in app-owned storage.";
const SUPPLEMENTARY_MODIFICATION: &str = "None; raw response retained byte-for-byte. Supplementary fields are not extracted, displayed, or used in Mixes or recommendations.";
const DERIVED_MODIFICATION: &str = "Core fields only were normalized for exact comparison. Raw responses and local Tags, Track Identity, Full Listens, Playback Sessions, Mix Plays, saved Mixes, and Media Files are unchanged.";

pub trait MusicBrainzTransport: Send + Sync + 'static {
    fn get(&self, request: TransportRequest) -> std::result::Result<TransportResponse, String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportRequest {
    pub url: String,
    pub user_agent: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportResponse {
    pub status: u16,
    pub body: Vec<u8>,
    pub final_url: String,
    pub headers: Vec<(String, String)>,
}

impl TransportResponse {
    pub fn json(status: u16, body: &str, final_url: &str) -> Self {
        Self { status, body: body.as_bytes().to_vec(), final_url: final_url.to_string(), headers: Vec::new() }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
    }
}

/// Production HTTPS transport. Tests always inject a mock transport.
pub struct CurlTransport;

impl MusicBrainzTransport for CurlTransport {
    fn get(&self, request: TransportRequest) -> std::result::Result<TransportResponse, String> {
        static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!("my-buddy-matt-mb-{}-{}",
            std::process::id(), NEXT_TEMP.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        let headers_path = directory.join("headers");
        let body_path = directory.join("body");
        let cleanup = |result: std::result::Result<TransportResponse, String>| {
            let _ = std::fs::remove_dir_all(&directory);
            result
        };
        let output = match Command::new(std::env::var("MUSICBRAINZ_CURL").unwrap_or_else(|_| "curl".into()))
            .arg("--disable").arg("--proto").arg("=https").arg("--proto-redir").arg("=https")
            .arg("--silent").arg("--show-error").arg("--max-time").arg("30")
            .arg("--user-agent").arg(&request.user_agent)
            .arg("--header").arg("Accept: application/json")
            .arg("--dump-header").arg(&headers_path).arg("--output").arg(&body_path)
            .arg("--write-out").arg("%{http_code}\n%{url_effective}").arg(&request.url)
            .output() {
            Ok(output) => output,
            Err(error) => return cleanup(Err(format!("could not execute curl: {error}"))),
        };
        if !output.status.success() {
            return cleanup(Err(format!("curl failed: {}", String::from_utf8_lossy(&output.stderr).trim())));
        }
        cleanup((|| {
            let metadata = String::from_utf8_lossy(&output.stdout);
            let mut lines = metadata.lines();
            let status = lines.next().and_then(|value| value.parse::<u16>().ok())
                .ok_or_else(|| "curl returned invalid HTTP metadata".to_string())?;
            let final_url = lines.next().unwrap_or(&request.url).to_string();
            let body = std::fs::read(&body_path).map_err(|error| error.to_string())?;
            let raw_headers = std::fs::read(&headers_path).map_err(|error| error.to_string())?;
            Ok(TransportResponse { status, body, final_url,
                headers: parse_curl_headers(&String::from_utf8_lossy(&raw_headers)) })
        })())
    }
}

fn parse_curl_headers(raw: &str) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    for line in raw.lines() {
        if line.starts_with("HTTP/") {
            headers.clear();
        } else if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }
    headers
}

pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> DateTime<Utc>;
}

pub struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> { Utc::now() }
}

#[derive(Clone)]
pub struct MusicBrainzService {
    inner: Arc<ServiceInner>,
}

struct ServiceInner {
    pool: SqlitePool,
    transport: Arc<dyn MusicBrainzTransport>,
    clock: Arc<dyn Clock>,
    base_url: String,
    user_agent: String,
    serializer: RequestSerializer,
    run_lock: Mutex<()>,
}

struct RequestSerializer {
    interval: Duration,
    state: Mutex<Option<tokio::time::Instant>>,
}

impl RequestSerializer {
    fn new(interval: Duration) -> Self {
        Self { interval, state: Mutex::new(None) }
    }

    async fn call(&self, transport: Arc<dyn MusicBrainzTransport>, request: TransportRequest)
        -> std::result::Result<TransportResponse, String> {
        // One shared guard covers spacing and the complete transport call.
        let mut last = self.state.lock().await;
        if let Some(previous) = *last {
            let elapsed = previous.elapsed();
            if elapsed < self.interval {
                tokio::time::sleep(self.interval - elapsed).await;
            }
        }
        *last = Some(tokio::time::Instant::now());
        tokio::task::spawn_blocking(move || transport.get(request)).await
            .map_err(|error| format!("MusicBrainz transport task failed: {error}"))?
    }
}

impl MusicBrainzService {
    pub fn new(pool: SqlitePool, transport: Arc<dyn MusicBrainzTransport>) -> Self {
        let base_url = std::env::var("MUSICBRAINZ_BASE_URL").unwrap_or_else(|_| DEFAULT_BASE_URL.into());
        Self::with_options(pool, transport, Arc::new(SystemClock), base_url,
            USER_AGENT.into(), MIN_REQUEST_INTERVAL)
    }

    pub fn production(pool: SqlitePool) -> Self {
        Self::new(pool, Arc::new(CurlTransport))
    }

    #[doc(hidden)]
    pub fn with_options(pool: SqlitePool, transport: Arc<dyn MusicBrainzTransport>,
        clock: Arc<dyn Clock>, base_url: String, user_agent: String, interval: Duration) -> Self {
        Self { inner: Arc::new(ServiceInner {
            pool, transport, clock, base_url: base_url.trim_end_matches('/').into(), user_agent,
            serializer: RequestSerializer::new(interval), run_lock: Mutex::new(()),
        }) }
    }

    fn now(&self) -> DateTime<Utc> { self.inner.clock.now() }
    fn pool(&self) -> &SqlitePool { &self.inner.pool }
}

#[derive(Debug)]
pub enum MusicBrainzError {
    Invalid(String),
    Conflict(String),
    NotFound(String),
    Transient { message: String, retry_after: Duration },
    Internal(anyhow::Error),
}

impl MusicBrainzError {
    pub fn retry_after(&self) -> Option<Duration> {
        match self { Self::Transient { retry_after, .. } => Some(*retry_after), _ => None }
    }
}

impl From<anyhow::Error> for MusicBrainzError {
    fn from(error: anyhow::Error) -> Self { Self::Internal(error) }
}
impl From<sqlx::Error> for MusicBrainzError {
    fn from(error: sqlx::Error) -> Self { Self::Internal(error.into()) }
}
impl From<serde_json::Error> for MusicBrainzError {
    fn from(error: serde_json::Error) -> Self { Self::Internal(error.into()) }
}

type MbResult<T> = std::result::Result<T, MusicBrainzError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntityType { Release, Artist, Recording, ReleaseSearch }

impl EntityType {
    fn as_str(self) -> &'static str {
        match self { Self::Release => "release", Self::Artist => "artist",
            Self::Recording => "recording", Self::ReleaseSearch => "release_search" }
    }
    fn path(self) -> &'static str {
        match self { Self::ReleaseSearch | Self::Release => "release",
            Self::Artist => "artist", Self::Recording => "recording" }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupplementaryEntity { Release, Artist, Recording }
impl SupplementaryEntity {
    fn entity_type(self) -> EntityType {
        match self { Self::Release => EntityType::Release,
            Self::Artist => EntityType::Artist, Self::Recording => EntityType::Recording }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    provider: String,
    entity_type: String,
    mbid: String,
    request_variant: String,
    version: i64,
}

#[derive(Debug, Clone)]
struct CachedResponse {
    key: CacheKey,
    kind: CacheKind,
    status: u16,
    body: Vec<u8>,
    source_url: String,
    final_url: String,
    fetched_at: DateTime<Utc>,
    expires_at: Option<DateTime<Utc>>,
    retry_after_seconds: Option<i64>,
    license_class: String,
    license_url: String,
    redirected: bool,
    modification: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheKind { Success, NotFound, Transient, Redirect }
impl CacheKind {
    fn as_str(self) -> &'static str {
        match self { Self::Success => "success", Self::NotFound => "not_found",
            Self::Transient => "transient", Self::Redirect => "redirect" }
    }
}

#[derive(Debug, sqlx::FromRow)]
struct RawResponseRow {
    provider: String,
    entity_type: String,
    mbid: String,
    request_variant: String,
    version: i64,
    response_kind: String,
    http_status: i64,
    raw_body: Vec<u8>,
    source_url: String,
    final_url: String,
    fetched_at: String,
    expires_at: Option<String>,
    retry_after_seconds: Option<i64>,
    license_class: String,
    license_url: String,
    redirected: i64,
    modification: String,
}

impl RawResponseRow {
    fn into_cached(self) -> Result<CachedResponse> {
        Ok(CachedResponse {
            key: CacheKey { provider: self.provider, entity_type: self.entity_type,
                mbid: self.mbid, request_variant: self.request_variant, version: self.version },
            kind: match self.response_kind.as_str() {
                "success" => CacheKind::Success, "not_found" => CacheKind::NotFound,
                "transient" => CacheKind::Transient, "redirect" => CacheKind::Redirect,
                other => bail("unknown raw cache response kind", other)?,
            },
            status: self.http_status as u16, body: self.raw_body, source_url: self.source_url,
            final_url: self.final_url, fetched_at: parse_timestamp(&self.fetched_at)?,
            expires_at: self.expires_at.as_deref().map(parse_timestamp).transpose()?,
            retry_after_seconds: self.retry_after_seconds, license_class: self.license_class,
            license_url: self.license_url, redirected: self.redirected != 0,
            modification: self.modification,
        })
    }
}

fn bail(context: &str, value: &str) -> anyhow::Error {
    anyhow!("{context}: {value}")
}

#[derive(Debug, Clone)]
struct RequestVariant {
    cache_key: String,
    query: String,
    license_class: &'static str,
    license_url: &'static str,
    modification: &'static str,
}

impl RequestVariant {
    fn core(entity: EntityType) -> Self {
        let (name, query) = match entity {
            EntityType::Release => ("release-core-v1", "inc=artist-credits+recordings&fmt=json".into()),
            EntityType::Artist => ("artist-core-v1", "fmt=json".into()),
            EntityType::Recording => ("recording-core-v1", "inc=artist-credits+isrcs&fmt=json".into()),
            EntityType::ReleaseSearch => unreachable!(),
        };
        Self { cache_key: name.into(), query, license_class: CORE_LICENSE_CLASS,
            license_url: CORE_LICENSE_URL, modification: RAW_MODIFICATION }
    }

    fn supplementary(entity: SupplementaryEntity) -> Self {
        let (name, query) = match entity {
            SupplementaryEntity::Release => ("release-supplementary-v1", "inc=tags+genres+annotation&fmt=json".into()),
            SupplementaryEntity::Artist => ("artist-supplementary-v1", "inc=tags+genres+ratings+annotation&fmt=json".into()),
            SupplementaryEntity::Recording => ("recording-supplementary-v1", "inc=tags+genres+ratings+annotation&fmt=json".into()),
        };
        Self { cache_key: name.into(), query, license_class: SUPPLEMENTARY_LICENSE_CLASS,
            license_url: SUPPLEMENTARY_LICENSE_URL, modification: SUPPLEMENTARY_MODIFICATION }
    }

    fn search(query: &str) -> Self {
        let digest = Sha256::digest(normalize_component(query).as_bytes());
        Self { cache_key: format!("release-search-v1:{digest:x}"),
            query: format!("query={}&fmt=json", percent_encode(query)),
            license_class: CORE_LICENSE_CLASS, license_url: CORE_LICENSE_URL,
            modification: RAW_MODIFICATION }
    }
}

#[derive(Debug)]
enum FetchFailure {
    Invalid(String),
    Redirect(CachedResponse),
    NotFound(CachedResponse),
    Transient { message: String, retry_after: Duration },
    Internal(anyhow::Error),
}
impl From<anyhow::Error> for FetchFailure {
    fn from(error: anyhow::Error) -> Self { Self::Internal(error) }
}
impl From<sqlx::Error> for FetchFailure {
    fn from(error: sqlx::Error) -> Self { Self::Internal(error.into()) }
}

impl MusicBrainzService {
    fn logical_key(&self, entity: EntityType, mbid: &str, variant: &RequestVariant)
        -> std::result::Result<CacheKey, FetchFailure> {
        let mbid = if entity == EntityType::ReleaseSearch {
            String::new()
        } else {
            validate_mbid(mbid).map_err(FetchFailure::Invalid)?;
            mbid.to_ascii_lowercase()
        };
        Ok(CacheKey { provider: PROVIDER.into(), entity_type: entity.as_str().into(),
            mbid, request_variant: variant.cache_key.clone(), version: 0 })
    }

    fn source_url(&self, entity: EntityType, key: &CacheKey, variant: &RequestVariant) -> String {
        if entity == EntityType::ReleaseSearch {
            format!("{}/release?{}", self.inner.base_url, variant.query)
        } else {
            format!("{}/{}/{}?{}", self.inner.base_url, entity.path(), key.mbid, variant.query)
        }
    }

    const RAW_COLUMNS: &'static str = "provider, entity_type, mbid, request_variant, version, \
        response_kind, http_status, raw_body, source_url, final_url, fetched_at, expires_at, \
        retry_after_seconds, license_class, license_url, redirected, modification";

    async fn linked_versions(&self, album_id: i64, key: &CacheKey) -> Result<Vec<CachedResponse>> {
        let sql = format!("SELECT r.{} FROM musicbrainz_raw_responses r \
            JOIN musicbrainz_album_raw_responses ar ON ar.provider = r.provider \
              AND ar.entity_type = r.entity_type AND ar.mbid = r.mbid \
              AND ar.request_variant = r.request_variant AND ar.version = r.version \
            WHERE ar.album_id = ? AND r.provider = ? AND r.entity_type = ? AND r.mbid = ? \
              AND r.request_variant = ? ORDER BY r.version DESC",
            Self::RAW_COLUMNS.replace(", ", ", r."));
        let rows = sqlx::query_as::<_, RawResponseRow>(&sql)
            .bind(album_id).bind(&key.provider).bind(&key.entity_type)
            .bind(&key.mbid).bind(&key.request_variant)
            .fetch_all(self.pool()).await?;
        rows.into_iter().map(RawResponseRow::into_cached).collect()
    }

    async fn global_versions(&self, key: &CacheKey) -> Result<Vec<CachedResponse>> {
        let sql = format!("SELECT {} FROM musicbrainz_raw_responses \
            WHERE provider = ? AND entity_type = ? AND mbid = ? AND request_variant = ? \
            ORDER BY version DESC", Self::RAW_COLUMNS);
        let rows = sqlx::query_as::<_, RawResponseRow>(&sql)
            .bind(&key.provider).bind(&key.entity_type).bind(&key.mbid)
            .bind(&key.request_variant).fetch_all(self.pool()).await?;
        rows.into_iter().map(RawResponseRow::into_cached).collect()
    }

    fn usable(response: &CachedResponse, now: DateTime<Utc>) -> bool {
        match response.kind {
            CacheKind::Success | CacheKind::Redirect => true,
            CacheKind::NotFound | CacheKind::Transient =>
                response.expires_at.map(|expires| expires > now).unwrap_or(false),
        }
    }

    async fn link(&self, tx: &mut Transaction<'_, Sqlite>, album_id: i64, key: &CacheKey) -> Result<()> {
        sqlx::query("INSERT OR IGNORE INTO musicbrainz_album_raw_responses \
            (album_id, provider, entity_type, mbid, request_variant, version) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(album_id).bind(&key.provider).bind(&key.entity_type)
            .bind(&key.mbid).bind(&key.request_variant).bind(key.version)
            .execute(&mut **tx).await?;
        Ok(())
    }

    async fn link_existing(&self, album_id: i64, key: &CacheKey) -> Result<()> {
        let mut tx = self.pool().begin().await?;
        self.link(&mut tx, album_id, key).await?;
        tx.commit().await?;
        Ok(())
    }

    fn cache_result(response: CachedResponse, now: DateTime<Utc>)
        -> std::result::Result<CachedResponse, FetchFailure> {
        match response.kind {
            CacheKind::Success => Ok(response),
            CacheKind::Redirect => Err(FetchFailure::Redirect(response)),
            CacheKind::NotFound => Err(FetchFailure::NotFound(response)),
            CacheKind::Transient => Err(FetchFailure::Transient {
                message: "MusicBrainz asked us to wait before retrying".into(),
                retry_after: remaining_duration(response.expires_at, now),
            }),
        }
    }

    async fn store_response(&self, album_id: i64, user_id: i64, logical: &CacheKey,
        kind: CacheKind, status: u16, body: Vec<u8>, source_url: String, final_url: String,
        variant: &RequestVariant, retry_after: Option<Duration>, transport_error: Option<&str>)
        -> Result<CachedResponse> {
        let fetched_at = self.now();
        let expires_at = match kind {
            CacheKind::Success | CacheKind::Redirect => None,
            CacheKind::NotFound => Some(fetched_at + chrono::Duration::from_std(NEGATIVE_CACHE_TTL)?),
            CacheKind::Transient => Some(fetched_at + chrono::Duration::from_std(
                retry_after.unwrap_or(Duration::from_secs(1)))?),
        };
        let mut tx = self.pool().begin().await?;
        let version = sqlx::query_scalar::<_, i64>("SELECT COALESCE(MAX(version), 0) + 1 \
            FROM musicbrainz_raw_responses WHERE provider = ? AND entity_type = ? \
              AND mbid = ? AND request_variant = ?")
            .bind(&logical.provider).bind(&logical.entity_type)
            .bind(&logical.mbid).bind(&logical.request_variant)
            .fetch_one(&mut *tx).await?;
        let key = CacheKey { version, ..logical.clone() };
        let redirected = final_url != source_url;
        let provenance = json!({
            "provider": PROVIDER, "entity_type": key.entity_type, "mbid": key.mbid,
            "request_variant": key.request_variant, "version": version,
            "source_url": source_url, "final_url": final_url,
            "fetched_at": format_timestamp(fetched_at), "license_class": variant.license_class,
            "license_url": variant.license_url, "redirected": redirected,
            "modification": variant.modification, "user_id": user_id,
            "user_agent": self.inner.user_agent, "transport_error": transport_error,
            "supplementary_product_use": "unused-and-undisplayed",
        });
        sqlx::query("INSERT INTO musicbrainz_raw_responses \
            (provider, entity_type, mbid, request_variant, version, response_kind, http_status, \
             raw_body, source_url, final_url, fetched_at, expires_at, retry_after_seconds, \
             license_class, license_url, redirected, modification, provenance_json) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)")
            .bind(&key.provider).bind(&key.entity_type).bind(&key.mbid)
            .bind(&key.request_variant).bind(version).bind(kind.as_str()).bind(status as i64)
            .bind(&body).bind(&source_url).bind(&final_url).bind(format_timestamp(fetched_at))
            .bind(expires_at.map(format_timestamp))
            .bind(retry_after.map(|duration| duration.as_secs() as i64))
            .bind(variant.license_class).bind(variant.license_url).bind(redirected)
            .bind(variant.modification).bind(provenance.to_string())
            .execute(&mut *tx).await?;
        self.link(&mut tx, album_id, &key).await?;
        tx.commit().await?;
        Ok(CachedResponse { key, kind, status, body, source_url, final_url, fetched_at,
            expires_at, retry_after_seconds: retry_after.map(|duration| duration.as_secs() as i64),
            license_class: variant.license_class.into(), license_url: variant.license_url.into(),
            redirected, modification: variant.modification.into() })
    }

    async fn fetch(&self, album_id: i64, user_id: i64, entity: EntityType, mbid: &str,
        variant: RequestVariant, refresh: bool) -> std::result::Result<CachedResponse, FetchFailure> {
        let logical = self.logical_key(entity, mbid, &variant)?;
        let source_url = self.source_url(entity, &logical, &variant);
        let now = self.now();

        if refresh {
            // Honor an active Retry-After even on explicit refresh. Other kinds
            // are bypassed by creating a new version only for this Album.
            if let Some(latest) = self.linked_versions(album_id, &logical).await?.first()
                && latest.kind == CacheKind::Transient && Self::usable(latest, now) {
                return Self::cache_result(latest.clone(), now);
            }
        } else {
            // A linked version always wins over newer global versions, preserving
            // this Album's offline result when another Album refreshes.
            if let Some(cached) = self.linked_versions(album_id, &logical).await?
                .into_iter().find(|response| Self::usable(response, now)) {
                return Self::cache_result(cached, now);
            }
            // New Albums may share a usable global version. Every kind, including
            // transient, is linked before returning so attribution/purge is complete.
            if let Some(cached) = self.global_versions(&logical).await?
                .into_iter().find(|response| Self::usable(response, now)) {
                self.link_existing(album_id, &cached.key).await?;
                return Self::cache_result(cached, now);
            }
        }

        for attempt in 0..2 {
            let request = TransportRequest { url: source_url.clone(), user_agent: self.inner.user_agent.clone() };
            match self.inner.serializer.call(self.inner.transport.clone(), request).await {
                Ok(response) if response.status == 200 => {
                    return self.store_response(album_id, user_id, &logical, CacheKind::Success,
                        response.status, response.body, source_url, response.final_url,
                        &variant, None, None).await.map_err(FetchFailure::Internal);
                }
                Ok(response) if matches!(response.status, 301 | 302 | 303 | 307 | 308) => {
                    let Some(location) = response.header("Location") else {
                        return Err(FetchFailure::Internal(anyhow!("redirect had no Location")));
                    };
                    let final_url = redirect_location(&source_url, location);
                    let cached = self.store_response(album_id, user_id, &logical, CacheKind::Redirect,
                        response.status, response.body, source_url, final_url, &variant, None, None).await?;
                    return Err(FetchFailure::Redirect(cached));
                }
                Ok(response) if response.status == 404 => {
                    let cached = self.store_response(album_id, user_id, &logical, CacheKind::NotFound,
                        response.status, response.body, source_url, response.final_url,
                        &variant, None, None).await?;
                    return Err(FetchFailure::NotFound(cached));
                }
                Ok(response) if response.status == 429 || response.status >= 500 => {
                    let retry_after = retry_after(&response, now);
                    self.store_response(album_id, user_id, &logical, CacheKind::Transient,
                        response.status, response.body, source_url.clone(), response.final_url,
                        &variant, Some(retry_after), None).await?;
                    if attempt == 0 {
                        tokio::time::sleep(retry_after).await;
                        continue;
                    }
                    return Err(FetchFailure::Transient {
                        message: format!("MusicBrainz returned HTTP {}", response.status), retry_after });
                }
                Ok(response) => {
                    return Err(FetchFailure::Internal(anyhow!("MusicBrainz returned HTTP {}", response.status)));
                }
                Err(message) => {
                    let retry_after = Duration::from_secs(1);
                    self.store_response(album_id, user_id, &logical, CacheKind::Transient, 0,
                        message.as_bytes().to_vec(), source_url.clone(), source_url.clone(),
                        &variant, Some(retry_after), Some(&message)).await?;
                    if attempt == 0 {
                        tokio::time::sleep(retry_after).await;
                        continue;
                    }
                    return Err(FetchFailure::Transient { message, retry_after });
                }
            }
        }
        unreachable!()
    }
}

fn parse_timestamp(value: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value).map(|value| value.with_timezone(&Utc))
        .with_context(|| format!("invalid RFC 3339 timestamp {value:?}"))
}
fn format_timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Millis, true)
}
fn remaining_duration(expires: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Duration {
    expires.and_then(|expires| (expires - now).to_std().ok()).unwrap_or(Duration::ZERO)
}
fn retry_after(response: &TransportResponse, now: DateTime<Utc>) -> Duration {
    let Some(value) = response.header("Retry-After") else { return Duration::from_secs(1) };
    if let Ok(seconds) = value.trim().parse::<u64>() {
        return Duration::from_secs(seconds);
    }
    DateTime::parse_from_rfc2822(value.trim()).ok()
        .and_then(|date| (date.with_timezone(&Utc) - now).to_std().ok())
        .unwrap_or(Duration::from_secs(1))
}
fn validate_mbid(value: &str) -> std::result::Result<(), String> {
    let bytes = value.as_bytes();
    if bytes.len() == 36 && [8, 13, 18, 23].into_iter().all(|index| bytes[index] == b'-')
        && bytes.iter().enumerate().all(|(index, byte)|
            [8, 13, 18, 23].contains(&index) || byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(format!("malformed MusicBrainz ID {value:?}; expected a UUID"))
    }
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
fn redirect_location(source: &str, location: &str) -> String {
    let location = location.trim();
    if location.starts_with("https://") || location.starts_with("http://") {
        return location.into();
    }
    if let Some(path) = location.strip_prefix('/') {
        let mut parts = source.splitn(4, '/');
        let scheme = parts.next().unwrap_or("https:");
        let _ = parts.next();
        let host = parts.next().unwrap_or("musicbrainz.org");
        return format!("{scheme}//{host}/{path}");
    }
    let base = source.rsplit_once('/').map(|(base, _)| base).unwrap_or(source);
    format!("{base}/{location}")
}

// Views, offline baseline, exact validation, and explicit workflows follow.
