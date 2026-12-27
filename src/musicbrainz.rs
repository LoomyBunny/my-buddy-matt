//! Offline-first, explicit User-initiated MusicBrainz/Picard pilot.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Datelike, SecondsFormat, Utc};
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
pub const USER_AGENT: &str = concat!(
    "MyBuddyMatt/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/LoomyBunny/my-buddy-matt)"
);

const RAW_MODIFICATION: &str =
    "None; the raw response body is retained byte-for-byte in app-owned storage.";
const SUPPLEMENTARY_MODIFICATION: &str = "None; raw response retained byte-for-byte. Supplementary fields are not extracted, displayed, or used in Mixes or recommendations.";
const DERIVED_MODIFICATION: &str = "Core fields only were normalized for exact comparison. Raw responses and local Tags, Track Identity, Full Listens, Playback Sessions, Mix Plays, saved Mixes, and Media Files are unchanged.";
const TRANSPORT_ERROR_MODIFICATION: &str = "No HTTP response was received. raw_body is empty; the locally generated error is recorded only in provenance_json.transport_error.";
const NO_RESPONSE_LICENSE_CLASS: &str = "NO-HTTP-RESPONSE";
const PARTIAL_RESPONSE_MODIFICATION: &str = "A response began but the transfer failed. Partial status, headers, and body are retained; the body may be incomplete. The local transport error is recorded in provenance_json.transport_error.";
const SEARCH_SUPPLEMENTARY_MODIFICATION: &str = "Raw search response, search-index envelope, and derived data are conservatively retained under CC BY-NC-SA 3.0. Supplementary fields are unused and undisplayed; only explicit core candidate fields are read.";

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
    pub transport_error: Option<String>,
    pub response_started: bool,
}

impl TransportResponse {
    pub fn json(status: u16, body: &str, final_url: &str) -> Self {
        Self {
            status,
            body: body.as_bytes().to_vec(),
            final_url: final_url.to_string(),
            headers: Vec::new(),
            transport_error: None,
            response_started: true,
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Production HTTPS transport. Tests always inject a mock transport or a
/// local curl fixture; no test requires a real provider.
pub struct CurlTransport {
    command: String,
}

impl Default for CurlTransport {
    fn default() -> Self {
        Self {
            command: std::env::var("MUSICBRAINZ_CURL").unwrap_or_else(|_| "curl".into()),
        }
    }
}

impl CurlTransport {
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
        }
    }
}

impl MusicBrainzTransport for CurlTransport {
    fn get(&self, request: TransportRequest) -> std::result::Result<TransportResponse, String> {
        static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "my-buddy-matt-mb-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
        let headers_path = directory.join("headers");
        let body_path = directory.join("body");
        let cleanup = |result: std::result::Result<TransportResponse, String>| {
            let _ = std::fs::remove_dir_all(&directory);
            result
        };
        let output = match Command::new(&self.command)
            .arg("--disable")
            .arg("--proto")
            .arg("=https")
            .arg("--proto-redir")
            .arg("=https")
            .arg("--silent")
            .arg("--show-error")
            .arg("--max-time")
            .arg("30")
            .arg("--user-agent")
            .arg(&request.user_agent)
            .arg("--header")
            .arg("Accept: application/json")
            .arg("--dump-header")
            .arg(&headers_path)
            .arg("--output")
            .arg(&body_path)
            .arg("--write-out")
            .arg("%{http_code}\n%{url_effective}")
            .arg(&request.url)
            .output()
        {
            Ok(output) => output,
            Err(error) => return cleanup(Err(format!("could not execute curl: {error}"))),
        };
        let mut transport_error = (!output.status.success()).then(|| {
            format!(
                "curl failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )
        });
        cleanup((|| {
            let metadata = String::from_utf8_lossy(&output.stdout);
            let mut lines = metadata.lines();
            let mut status = match lines.next() {
                Some(value) => match value.parse::<u16>() {
                    Ok(status) if status != 0 => status,
                    Ok(_) => {
                        record_transport_error(
                            &mut transport_error,
                            "curl returned invalid HTTP status metadata: status was zero".into(),
                        );
                        0
                    }
                    Err(error) => {
                        record_transport_error(
                            &mut transport_error,
                            format!("curl returned invalid HTTP status metadata: {error}"),
                        );
                        0
                    }
                },
                None => {
                    record_transport_error(
                        &mut transport_error,
                        "curl returned no HTTP status metadata".into(),
                    );
                    0
                }
            };
            let final_url = match lines.next() {
                Some(url) if !url.trim().is_empty() => url.to_string(),
                _ => {
                    record_transport_error(
                        &mut transport_error,
                        "curl returned no effective URL metadata".into(),
                    );
                    request.url.clone()
                }
            };
            let body = match std::fs::read(&body_path) {
                Ok(body) => body,
                Err(error) => {
                    record_transport_error(
                        &mut transport_error,
                        format!("could not read curl body dump: {error}"),
                    );
                    Vec::new()
                }
            };
            let raw_headers = match std::fs::read(&headers_path) {
                Ok(headers) => headers,
                Err(error) => {
                    record_transport_error(
                        &mut transport_error,
                        format!("could not read curl header dump: {error}"),
                    );
                    Vec::new()
                }
            };
            let header_status = parse_curl_status(&raw_headers);
            match (status, header_status) {
                (0, Some(recovered)) => status = recovered,
                (current, Some(recovered)) if current != recovered => {
                    record_transport_error(
                        &mut transport_error,
                        format!(
                            "curl status metadata mismatch: write-out {current}, header dump {recovered}"
                        ),
                    );
                    status = recovered;
                }
                _ => {}
            }
            let response_started = status != 0 || !raw_headers.is_empty() || !body.is_empty();
            if let Some(error) = transport_error.clone()
                && !response_started
            {
                return Err(error);
            }
            Ok(TransportResponse {
                status,
                body,
                final_url,
                headers: parse_curl_headers(&String::from_utf8_lossy(&raw_headers)),
                transport_error,
                response_started,
            })
        })())
    }
}

fn record_transport_error(slot: &mut Option<String>, message: String) {
    if let Some(existing) = slot {
        existing.push_str("; ");
        existing.push_str(&message);
    } else {
        *slot = Some(message);
    }
}

fn parse_curl_status(raw: &[u8]) -> Option<u16> {
    String::from_utf8_lossy(raw)
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let version = parts.next()?;
            if !version.starts_with("HTTP/") {
                return None;
            }
            parts
                .next()?
                .parse::<u16>()
                .ok()
                .filter(|status| *status != 0)
        })
        .next_back()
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
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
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
    retry_state: Mutex<RetryState>,
}

#[derive(Default)]
struct RetryState {
    next_attempt: Option<tokio::time::Instant>,
    initialized: bool,
}

struct RequestSerializer {
    interval: Duration,
    state: Mutex<Option<tokio::time::Instant>>,
}

impl RequestSerializer {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            state: Mutex::new(None),
        }
    }

    async fn call(
        &self,
        transport: Arc<dyn MusicBrainzTransport>,
        request: TransportRequest,
    ) -> std::result::Result<TransportResponse, String> {
        // One shared guard covers spacing and the complete transport call.
        let mut last = self.state.lock().await;
        if let Some(previous) = *last {
            let elapsed = previous.elapsed();
            if elapsed < self.interval {
                tokio::time::sleep(self.interval - elapsed).await;
            }
        }
        *last = Some(tokio::time::Instant::now());
        tokio::task::spawn_blocking(move || transport.get(request))
            .await
            .map_err(|error| format!("MusicBrainz transport task failed: {error}"))?
    }
}

impl MusicBrainzService {
    pub fn new(pool: SqlitePool, transport: Arc<dyn MusicBrainzTransport>) -> Self {
        let base_url =
            std::env::var("MUSICBRAINZ_BASE_URL").unwrap_or_else(|_| DEFAULT_BASE_URL.into());
        Self::with_options(
            pool,
            transport,
            Arc::new(SystemClock),
            base_url,
            USER_AGENT.into(),
            MIN_REQUEST_INTERVAL,
        )
    }

    pub fn production(pool: SqlitePool) -> Self {
        Self::new(pool, Arc::new(CurlTransport::default()))
    }

    #[doc(hidden)]
    pub fn with_options(
        pool: SqlitePool,
        transport: Arc<dyn MusicBrainzTransport>,
        clock: Arc<dyn Clock>,
        base_url: String,
        user_agent: String,
        interval: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(ServiceInner {
                pool,
                transport,
                clock,
                base_url: base_url.trim_end_matches('/').into(),
                user_agent,
                serializer: RequestSerializer::new(interval),
                run_lock: Mutex::new(()),
                retry_state: Mutex::new(RetryState::default()),
            }),
        }
    }

    fn now(&self) -> DateTime<Utc> {
        self.inner.clock.now()
    }
    fn pool(&self) -> &SqlitePool {
        &self.inner.pool
    }

    async fn global_retry_delay(&self) -> Result<Option<Duration>> {
        let mut state = self.inner.retry_state.lock().await;
        if !state.initialized {
            // Reconstruct the durable global delay after a process restart. The
            // latest persisted transient expiry applies across every Album/entity.
            let provider_retry = sqlx::query_scalar::<_, Option<String>>(
                "SELECT retry_after_at FROM musicbrainz_provider_retry_state WHERE provider = ?",
            )
            .bind(PROVIDER)
            .fetch_optional(self.pool())
            .await?
            .flatten();
            let response_retry = sqlx::query_scalar::<_, Option<String>>(
                "SELECT MAX(expires_at) FROM musicbrainz_raw_responses \
                 WHERE response_kind = 'transient'",
            )
            .fetch_one(self.pool())
            .await?;
            state.initialized = true;
            let latest = match (provider_retry, response_retry) {
                (Some(provider), Some(response)) => {
                    let provider = parse_timestamp(&provider)?;
                    let response = parse_timestamp(&response)?;
                    Some(provider.max(response))
                }
                (Some(provider), None) => Some(parse_timestamp(&provider)?),
                (None, Some(response)) => Some(parse_timestamp(&response)?),
                (None, None) => None,
            };
            if let Some(latest) = latest {
                let delay = (latest - self.now()).to_std().unwrap_or(Duration::ZERO);
                if !delay.is_zero() {
                    state.next_attempt = Some(tokio::time::Instant::now() + delay);
                }
            }
        }
        Ok(state.next_attempt.and_then(|next| {
            let remaining = next.saturating_duration_since(tokio::time::Instant::now());
            (!remaining.is_zero()).then_some(remaining)
        }))
    }

    async fn record_global_retry(&self, delay: Duration) -> Result<()> {
        let retry_after_at = self.now() + chrono::Duration::from_std(delay)?;
        sqlx::query(
            "INSERT INTO musicbrainz_provider_retry_state (provider, retry_after_at, updated_at) \
             VALUES (?, ?, ?) ON CONFLICT(provider) DO UPDATE SET \
               retry_after_at = excluded.retry_after_at, updated_at = excluded.updated_at \
             WHERE excluded.retry_after_at > musicbrainz_provider_retry_state.retry_after_at",
        )
        .bind(PROVIDER)
        .bind(format_timestamp(retry_after_at))
        .bind(format_timestamp(self.now()))
        .execute(self.pool())
        .await?;
        let mut state = self.inner.retry_state.lock().await;
        state.initialized = true;
        let candidate = tokio::time::Instant::now() + delay;
        if state
            .next_attempt
            .map(|current| candidate > current)
            .unwrap_or(true)
        {
            state.next_attempt = Some(candidate);
        }
        Ok(())
    }
}

#[derive(Debug)]
pub enum MusicBrainzError {
    Invalid(String),
    Conflict(String),
    NotFound(String),
    Transient {
        message: String,
        retry_after: Duration,
    },
    Internal(anyhow::Error),
}

impl MusicBrainzError {
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Transient { retry_after, .. } => Some(*retry_after),
            _ => None,
        }
    }
}

impl From<anyhow::Error> for MusicBrainzError {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal(error)
    }
}
impl From<sqlx::Error> for MusicBrainzError {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(error.into())
    }
}
impl From<serde_json::Error> for MusicBrainzError {
    fn from(error: serde_json::Error) -> Self {
        Self::Internal(error.into())
    }
}

type MbResult<T> = std::result::Result<T, MusicBrainzError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntityType {
    Release,
    Artist,
    Recording,
    ReleaseSearch,
}

impl EntityType {
    fn as_str(self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::Artist => "artist",
            Self::Recording => "recording",
            Self::ReleaseSearch => "release_search",
        }
    }
    fn path(self) -> &'static str {
        match self {
            Self::ReleaseSearch | Self::Release => "release",
            Self::Artist => "artist",
            Self::Recording => "recording",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupplementaryEntity {
    Release,
    Artist,
    Recording,
}
impl SupplementaryEntity {
    fn entity_type(self) -> EntityType {
        match self {
            Self::Release => EntityType::Release,
            Self::Artist => EntityType::Artist,
            Self::Recording => EntityType::Recording,
        }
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
enum CacheKind {
    Success,
    NotFound,
    Transient,
    Redirect,
}
impl CacheKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::NotFound => "not_found",
            Self::Transient => "transient",
            Self::Redirect => "redirect",
        }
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
            key: CacheKey {
                provider: self.provider,
                entity_type: self.entity_type,
                mbid: self.mbid,
                request_variant: self.request_variant,
                version: self.version,
            },
            kind: match self.response_kind.as_str() {
                "success" => CacheKind::Success,
                "not_found" => CacheKind::NotFound,
                "transient" => CacheKind::Transient,
                "redirect" => CacheKind::Redirect,
                other => return Err(anyhow!("unknown raw cache response kind {other}")),
            },
            status: self.http_status as u16,
            body: self.raw_body,
            source_url: self.source_url,
            final_url: self.final_url,
            fetched_at: parse_timestamp(&self.fetched_at)?,
            expires_at: self
                .expires_at
                .as_deref()
                .map(parse_timestamp)
                .transpose()?,
            retry_after_seconds: self.retry_after_seconds,
            license_class: self.license_class,
            license_url: self.license_url,
            redirected: self.redirected != 0,
            modification: self.modification,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct TransportError<'a> {
    message: &'a str,
    response_started: bool,
}

#[derive(Debug, Clone, Copy)]
struct ResponseLicense {
    class: &'static str,
    url: &'static str,
    modification: &'static str,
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
            EntityType::Release => (
                "release-core-v2",
                "inc=artist-credits+recordings+labels&fmt=json".into(),
            ),
            EntityType::Artist => ("artist-core-v1", "fmt=json".into()),
            EntityType::Recording => (
                "recording-core-v1",
                "inc=artist-credits+isrcs&fmt=json".into(),
            ),
            EntityType::ReleaseSearch => unreachable!(),
        };
        Self {
            cache_key: name.into(),
            query,
            license_class: CORE_LICENSE_CLASS,
            license_url: CORE_LICENSE_URL,
            modification: RAW_MODIFICATION,
        }
    }

    fn supplementary(entity: SupplementaryEntity) -> Self {
        let (name, query) = match entity {
            SupplementaryEntity::Release => (
                "release-supplementary-v1",
                "inc=tags+genres+annotation&fmt=json".into(),
            ),
            SupplementaryEntity::Artist => (
                "artist-supplementary-v1",
                "inc=tags+genres+ratings+annotation&fmt=json".into(),
            ),
            SupplementaryEntity::Recording => (
                "recording-supplementary-v1",
                "inc=tags+genres+ratings+annotation&fmt=json".into(),
            ),
        };
        Self {
            cache_key: name.into(),
            query,
            license_class: SUPPLEMENTARY_LICENSE_CLASS,
            license_url: SUPPLEMENTARY_LICENSE_URL,
            modification: SUPPLEMENTARY_MODIFICATION,
        }
    }

    fn search(query: &str) -> Self {
        // Lucene operators and field values are case-sensitive. Never case-fold
        // distinct searches into one raw-cache variant.
        let digest = Sha256::digest(query.as_bytes());
        Self {
            cache_key: format!("release-search-v1:{digest:x}"),
            query: format!("query={}&fmt=json", percent_encode(query)),
            license_class: CORE_LICENSE_CLASS,
            license_url: CORE_LICENSE_URL,
            modification: RAW_MODIFICATION,
        }
    }

    fn license_for_response(
        &self,
        key: &CacheKey,
        _body: &[u8],
        transport_error: Option<TransportError<'_>>,
    ) -> ResponseLicense {
        if let Some(error) = transport_error {
            return if error.response_started {
                let (class, url) = if key.entity_type == EntityType::ReleaseSearch.as_str() {
                    (SUPPLEMENTARY_LICENSE_CLASS, SUPPLEMENTARY_LICENSE_URL)
                } else {
                    (self.license_class, self.license_url)
                };
                ResponseLicense {
                    class,
                    url,
                    modification: PARTIAL_RESPONSE_MODIFICATION,
                }
            } else {
                ResponseLicense {
                    class: NO_RESPONSE_LICENSE_CLASS,
                    url: "",
                    modification: TRANSPORT_ERROR_MODIFICATION,
                }
            };
        }
        if key.entity_type == EntityType::ReleaseSearch.as_str() {
            // Search indexes, envelopes, and derived statistics are supplementary;
            // an allowlist of core-looking fields cannot make the raw response CC0.
            return ResponseLicense {
                class: SUPPLEMENTARY_LICENSE_CLASS,
                url: SUPPLEMENTARY_LICENSE_URL,
                modification: SEARCH_SUPPLEMENTARY_MODIFICATION,
            };
        }
        ResponseLicense {
            class: self.license_class,
            url: self.license_url,
            modification: self.modification,
        }
    }
}

#[derive(Debug)]
enum FetchFailure {
    Invalid(String),
    Redirect(Box<CachedResponse>),
    NotFound(Box<CachedResponse>),
    Transient {
        message: String,
        retry_after: Duration,
    },
    Internal(anyhow::Error),
}
impl From<anyhow::Error> for FetchFailure {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal(error)
    }
}
impl From<sqlx::Error> for FetchFailure {
    fn from(error: sqlx::Error) -> Self {
        Self::Internal(error.into())
    }
}

impl MusicBrainzService {
    fn logical_key(
        &self,
        entity: EntityType,
        mbid: &str,
        variant: &RequestVariant,
    ) -> std::result::Result<CacheKey, FetchFailure> {
        let mbid = if entity == EntityType::ReleaseSearch {
            String::new()
        } else {
            validate_mbid(mbid).map_err(FetchFailure::Invalid)?;
            mbid.to_ascii_lowercase()
        };
        Ok(CacheKey {
            provider: PROVIDER.into(),
            entity_type: entity.as_str().into(),
            mbid,
            request_variant: variant.cache_key.clone(),
            version: 0,
        })
    }

    fn source_url(&self, entity: EntityType, key: &CacheKey, variant: &RequestVariant) -> String {
        if entity == EntityType::ReleaseSearch {
            format!("{}/release?{}", self.inner.base_url, variant.query)
        } else {
            format!(
                "{}/{}/{}?{}",
                self.inner.base_url,
                entity.path(),
                key.mbid,
                variant.query
            )
        }
    }

    const RAW_COLUMNS: &'static str = "provider, entity_type, mbid, request_variant, version, \
        response_kind, http_status, raw_body, source_url, final_url, fetched_at, expires_at, \
        retry_after_seconds, license_class, license_url, redirected, modification";

    async fn linked_versions(&self, album_id: i64, key: &CacheKey) -> Result<Vec<CachedResponse>> {
        let sql = format!(
            "SELECT r.{} FROM musicbrainz_raw_responses r \
            JOIN musicbrainz_album_raw_responses ar ON ar.provider = r.provider \
              AND ar.entity_type = r.entity_type AND ar.mbid = r.mbid \
              AND ar.request_variant = r.request_variant AND ar.version = r.version \
            WHERE ar.album_id = ? AND r.provider = ? AND r.entity_type = ? AND r.mbid = ? \
              AND r.request_variant = ? ORDER BY r.version DESC",
            Self::RAW_COLUMNS.replace(", ", ", r.")
        );
        let rows = sqlx::query_as::<_, RawResponseRow>(&sql)
            .bind(album_id)
            .bind(&key.provider)
            .bind(&key.entity_type)
            .bind(&key.mbid)
            .bind(&key.request_variant)
            .fetch_all(self.pool())
            .await?;
        rows.into_iter().map(RawResponseRow::into_cached).collect()
    }

    async fn global_versions(&self, key: &CacheKey) -> Result<Vec<CachedResponse>> {
        let sql = format!(
            "SELECT {} FROM musicbrainz_raw_responses \
            WHERE provider = ? AND entity_type = ? AND mbid = ? AND request_variant = ? \
            ORDER BY version DESC",
            Self::RAW_COLUMNS
        );
        let rows = sqlx::query_as::<_, RawResponseRow>(&sql)
            .bind(&key.provider)
            .bind(&key.entity_type)
            .bind(&key.mbid)
            .bind(&key.request_variant)
            .fetch_all(self.pool())
            .await?;
        rows.into_iter().map(RawResponseRow::into_cached).collect()
    }

    fn usable(response: &CachedResponse, now: DateTime<Utc>) -> bool {
        match response.kind {
            CacheKind::Success | CacheKind::Redirect => true,
            CacheKind::NotFound | CacheKind::Transient => response
                .expires_at
                .map(|expires| expires > now)
                .unwrap_or(false),
        }
    }

    async fn link(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        album_id: i64,
        key: &CacheKey,
    ) -> Result<()> {
        sqlx::query("INSERT OR IGNORE INTO musicbrainz_album_raw_responses \
            (album_id, provider, entity_type, mbid, request_variant, version) VALUES (?, ?, ?, ?, ?, ?)")
            .bind(album_id).bind(&key.provider).bind(&key.entity_type)
            .bind(&key.mbid).bind(&key.request_variant).bind(key.version)
            .execute(&mut **tx).await?;
        Ok(())
    }

    async fn link_existing(&self, album_id: i64, key: &CacheKey) -> Result<()> {
        let mut tx = crate::db::begin_immediate(self.pool()).await?;
        self.link(&mut tx, album_id, key).await?;
        tx.commit().await?;
        Ok(())
    }

    fn cache_result(
        response: CachedResponse,
        now: DateTime<Utc>,
    ) -> std::result::Result<CachedResponse, FetchFailure> {
        match response.kind {
            CacheKind::Success => Ok(response),
            CacheKind::Redirect => Err(FetchFailure::Redirect(Box::new(response))),
            CacheKind::NotFound => Err(FetchFailure::NotFound(Box::new(response))),
            CacheKind::Transient => {
                let message = if response.status == 0 {
                    "MusicBrainz transport failed; wait before retrying".to_string()
                } else {
                    format!(
                        "MusicBrainz returned HTTP {}; wait before retrying",
                        response.status
                    )
                };
                let retry_after = if response.expires_at.is_some() {
                    remaining_duration(response.expires_at, now)
                } else {
                    Duration::from_secs(response.retry_after_seconds.unwrap_or(1).max(0) as u64)
                };
                Err(FetchFailure::Transient {
                    message,
                    retry_after,
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)] // Keep each provenance field explicit at the single write boundary.
    async fn store_response(
        &self,
        album_id: i64,
        user_id: i64,
        logical: &CacheKey,
        kind: CacheKind,
        status: u16,
        body: Vec<u8>,
        headers: Vec<(String, String)>,
        source_url: String,
        final_url: String,
        variant: &RequestVariant,
        retry_after: Option<Duration>,
        transport_error: Option<TransportError<'_>>,
    ) -> Result<CachedResponse> {
        let fetched_at = self.now();
        let expires_at = match kind {
            CacheKind::Success | CacheKind::Redirect => None,
            CacheKind::NotFound => {
                Some(fetched_at + chrono::Duration::from_std(NEGATIVE_CACHE_TTL)?)
            }
            CacheKind::Transient => Some(
                fetched_at
                    + chrono::Duration::from_std(retry_after.unwrap_or(Duration::from_secs(1)))?,
            ),
        };
        let mut tx = crate::db::begin_immediate(self.pool()).await?;
        let version = sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(MAX(version), 0) + 1 \
            FROM musicbrainz_raw_responses WHERE provider = ? AND entity_type = ? \
              AND mbid = ? AND request_variant = ?",
        )
        .bind(&logical.provider)
        .bind(&logical.entity_type)
        .bind(&logical.mbid)
        .bind(&logical.request_variant)
        .fetch_one(&mut *tx)
        .await?;
        let key = CacheKey {
            version,
            ..logical.clone()
        };
        let redirected = final_url != source_url;
        let license = variant.license_for_response(logical, &body, transport_error);
        let provenance = json!({
            "provider": PROVIDER, "entity_type": key.entity_type, "mbid": key.mbid,
            "request_variant": key.request_variant, "version": version,
            "source_url": source_url, "final_url": final_url, "headers": headers,
            "fetched_at": format_timestamp(fetched_at), "license_class": license.class,
            "license_url": license.url, "redirected": redirected,
            "modification": license.modification, "user_id": user_id,
            "user_agent": self.inner.user_agent,
            "transport_error": transport_error.map(|error| error.message),
            "response_started": transport_error.map(|error| error.response_started).unwrap_or(true),
            "supplementary_product_use": "unused-and-undisplayed",
        });
        sqlx::query(
            "INSERT INTO musicbrainz_raw_responses \
            (provider, entity_type, mbid, request_variant, version, response_kind, http_status, \
             raw_body, source_url, final_url, fetched_at, expires_at, retry_after_seconds, \
             license_class, license_url, redirected, modification, provenance_json) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&key.provider)
        .bind(&key.entity_type)
        .bind(&key.mbid)
        .bind(&key.request_variant)
        .bind(version)
        .bind(kind.as_str())
        .bind(status as i64)
        .bind(&body)
        .bind(&source_url)
        .bind(&final_url)
        .bind(format_timestamp(fetched_at))
        .bind(expires_at.map(format_timestamp))
        .bind(retry_after.map(|duration| retry_delay_seconds(duration) as i64))
        .bind(license.class)
        .bind(license.url)
        .bind(redirected)
        .bind(license.modification)
        .bind(provenance.to_string())
        .execute(&mut *tx)
        .await?;
        self.link(&mut tx, album_id, &key).await?;
        tx.commit().await?;
        Ok(CachedResponse {
            key,
            kind,
            status,
            body,
            source_url,
            final_url,
            fetched_at,
            expires_at,
            retry_after_seconds: retry_after.map(|duration| retry_delay_seconds(duration) as i64),
            license_class: license.class.into(),
            license_url: license.url.into(),
            redirected,
            modification: license.modification.into(),
        })
    }

    async fn fetch(
        &self,
        album_id: i64,
        user_id: i64,
        entity: EntityType,
        mbid: &str,
        variant: RequestVariant,
        refresh: bool,
    ) -> std::result::Result<CachedResponse, FetchFailure> {
        let logical = self.logical_key(entity, mbid, &variant)?;
        let source_url = self.source_url(entity, &logical, &variant);
        let now = self.now();

        let linked = self.linked_versions(album_id, &logical).await?;
        if let Some(latest) = linked.first() {
            if refresh {
                // Refresh honors the current generation's active Retry-After but
                // never falls back to an older success after that generation expires.
                if latest.kind == CacheKind::Transient && Self::usable(latest, now) {
                    return Self::cache_result(latest.clone(), now);
                }
            } else if Self::usable(latest, now) {
                // Only the current linked generation represents this Album. An
                // expired negative/transient generation must fetch, not resurrect v1.
                return Self::cache_result(latest.clone(), now);
            }
        } else if !refresh {
            // A new Album may share only the latest global generation. Every kind,
            // including transient, is linked before returning for attribution/purge.
            if let Some(latest) = self.global_versions(&logical).await?.first()
                && Self::usable(latest, now)
            {
                self.link_existing(album_id, &latest.key).await?;
                return Self::cache_result(latest.clone(), now);
            }
        }

        for attempt in 0..2 {
            if let Some(retry_after) = self.global_retry_delay().await? {
                return Err(FetchFailure::Transient {
                    message: "MusicBrainz Retry-After is active across Albums and entities".into(),
                    retry_after,
                });
            }
            let request = TransportRequest {
                url: source_url.clone(),
                user_agent: self.inner.user_agent.clone(),
            };
            match self
                .inner
                .serializer
                .call(self.inner.transport.clone(), request)
                .await
            {
                Ok(response) if response.transport_error.is_some() => {
                    let message = response.transport_error.clone().unwrap_or_default();
                    let retry_after = retry_after(&response, now);
                    self.record_global_retry(retry_after).await?;
                    self.store_response(
                        album_id,
                        user_id,
                        &logical,
                        CacheKind::Transient,
                        response.status,
                        response.body,
                        response.headers,
                        source_url.clone(),
                        response.final_url,
                        &variant,
                        Some(retry_after),
                        Some(TransportError {
                            message: &message,
                            response_started: response.response_started,
                        }),
                    )
                    .await?;
                    if attempt == 0 {
                        tokio::time::sleep(retry_after).await;
                        continue;
                    }
                    return Err(FetchFailure::Transient {
                        message,
                        retry_after,
                    });
                }
                Ok(response) if response.status == 200 => {
                    return self
                        .store_response(
                            album_id,
                            user_id,
                            &logical,
                            CacheKind::Success,
                            response.status,
                            response.body,
                            response.headers,
                            source_url,
                            response.final_url,
                            &variant,
                            None,
                            None,
                        )
                        .await
                        .map_err(FetchFailure::Internal);
                }
                Ok(response) if matches!(response.status, 301 | 302 | 303 | 307 | 308) => {
                    let Some(location) = response.header("Location") else {
                        return Err(FetchFailure::Internal(anyhow!("redirect had no Location")));
                    };
                    let final_url = redirect_location(&source_url, location);
                    let cached = self
                        .store_response(
                            album_id,
                            user_id,
                            &logical,
                            CacheKind::Redirect,
                            response.status,
                            response.body,
                            response.headers,
                            source_url,
                            final_url,
                            &variant,
                            None,
                            None,
                        )
                        .await?;
                    return Err(FetchFailure::Redirect(Box::new(cached)));
                }
                Ok(response) if response.status == 404 => {
                    let cached = self
                        .store_response(
                            album_id,
                            user_id,
                            &logical,
                            CacheKind::NotFound,
                            response.status,
                            response.body,
                            response.headers,
                            source_url,
                            response.final_url,
                            &variant,
                            None,
                            None,
                        )
                        .await?;
                    return Err(FetchFailure::NotFound(Box::new(cached)));
                }
                Ok(response) if response.status == 429 || response.status >= 500 => {
                    let retry_after = retry_after(&response, now);
                    self.record_global_retry(retry_after).await?;
                    self.store_response(
                        album_id,
                        user_id,
                        &logical,
                        CacheKind::Transient,
                        response.status,
                        response.body,
                        response.headers,
                        source_url.clone(),
                        response.final_url,
                        &variant,
                        Some(retry_after),
                        None,
                    )
                    .await?;
                    if attempt == 0 {
                        tokio::time::sleep(retry_after).await;
                        continue;
                    }
                    return Err(FetchFailure::Transient {
                        message: format!("MusicBrainz returned HTTP {}", response.status),
                        retry_after,
                    });
                }
                Ok(response) => {
                    return Err(FetchFailure::Internal(anyhow!(
                        "MusicBrainz returned HTTP {}",
                        response.status
                    )));
                }
                Err(message) => {
                    let retry_after = Duration::from_secs(1);
                    self.record_global_retry(retry_after).await?;
                    self.store_response(
                        album_id,
                        user_id,
                        &logical,
                        CacheKind::Transient,
                        0,
                        Vec::new(),
                        Vec::new(),
                        source_url.clone(),
                        source_url.clone(),
                        &variant,
                        Some(retry_after),
                        Some(TransportError {
                            message: &message,
                            response_started: false,
                        }),
                    )
                    .await?;
                    if attempt == 0 {
                        tokio::time::sleep(retry_after).await;
                        continue;
                    }
                    return Err(FetchFailure::Transient {
                        message,
                        retry_after,
                    });
                }
            }
        }
        unreachable!()
    }
}

fn parse_timestamp(value: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|value| value.with_timezone(&Utc))
        .with_context(|| format!("invalid RFC 3339 timestamp {value:?}"))
}
fn format_timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Millis, true)
}
fn remaining_duration(expires: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Duration {
    expires
        .and_then(|expires| (expires - now).to_std().ok())
        .unwrap_or(Duration::ZERO)
}
fn retry_after(response: &TransportResponse, now: DateTime<Utc>) -> Duration {
    let Some(value) = response.header("Retry-After") else {
        return Duration::from_secs(1);
    };
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Duration::from_secs(seconds);
    }
    match parse_http_date(value, now) {
        Some(date) => (date - now).to_std().unwrap_or(Duration::ZERO),
        None => Duration::from_secs(1),
    }
}

fn parse_http_date(value: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    if let Some(date) = parse_rfc850(value, now) {
        return Some(date);
    }
    if let Ok(date) = DateTime::parse_from_rfc2822(value) {
        return Some(date.with_timezone(&Utc));
    }
    if let Ok(date) = chrono::NaiveDateTime::parse_from_str(value, "%a %b %e %H:%M:%S %Y") {
        return Some(date.and_utc());
    }
    None
}

fn parse_rfc850(value: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let (weekday, rest) = value.split_once(", ")?;
    let weekday = parse_weekday(weekday)?;
    let mut parts = rest.split_whitespace();
    let date = parts.next()?;
    let time = parts.next()?;
    if parts.next() != Some("GMT") || parts.next().is_some() {
        return None;
    }
    let (day, month, short_year) = date.split_once('-').and_then(|(day, rest)| {
        let (month, year) = rest.split_once('-')?;
        Some((
            day.parse::<u32>().ok()?,
            parse_month(month)?,
            year.parse::<u32>().ok()?,
        ))
    })?;
    let time = chrono::NaiveTime::parse_from_str(time, "%H:%M:%S").ok()?;
    // RFC 9110 rolls timestamps more than 50 years in the future back 100
    // years; it does not expire valid past timestamps at a symmetric cutoff.
    let latest = now.checked_add_months(chrono::Months::new(600))?;
    let century = (now.year() / 100) * 100;
    let base_year = century + short_year as i32;
    (base_year - 100..=base_year + 100)
        .filter(|year| year.rem_euclid(100) == short_year as i32)
        .filter_map(|year| {
            let date = chrono::NaiveDate::from_ymd_opt(year, month, day)?.and_time(time);
            let date = date.and_utc();
            (date.weekday() == weekday && date <= latest).then_some(date)
        })
        .min_by_key(|date| (*date - now).num_seconds().abs())
}

fn parse_weekday(value: &str) -> Option<chrono::Weekday> {
    Some(match value {
        "Monday" => chrono::Weekday::Mon,
        "Tuesday" => chrono::Weekday::Tue,
        "Wednesday" => chrono::Weekday::Wed,
        "Thursday" => chrono::Weekday::Thu,
        "Friday" => chrono::Weekday::Fri,
        "Saturday" => chrono::Weekday::Sat,
        "Sunday" => chrono::Weekday::Sun,
        _ => return None,
    })
}

fn parse_month(value: &str) -> Option<u32> {
    Some(match value {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    })
}

pub fn retry_delay_seconds(delay: Duration) -> u64 {
    delay.as_secs_f64().ceil().max(1.0) as u64
}
fn validate_mbid(value: &str) -> std::result::Result<(), String> {
    let bytes = value.as_bytes();
    if bytes.len() == 36
        && [8, 13, 18, 23]
            .into_iter()
            .all(|index| bytes[index] == b'-')
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| [8, 13, 18, 23].contains(&index) || byte.is_ascii_hexdigit())
    {
        Ok(())
    } else {
        Err(format!(
            "malformed MusicBrainz ID {value:?}; expected a UUID"
        ))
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
    let base = source
        .rsplit_once('/')
        .map(|(base, _)| base)
        .unwrap_or(source);
    format!("{base}/{location}")
}

#[derive(Debug, Clone, Serialize)]
pub struct Baseline {
    pub album_id: i64,
    pub generated_at: String,
    pub advisory_state: &'static str,
    pub track_count: i64,
    pub media_file_count: i64,
    pub identifier_imported_file_count: i64,
    pub identifier_pending_file_count: i64,
    pub identifier_incomplete_file_count: i64,
    pub tracks_with_full_listens: i64,
    pub full_listen_count: i64,
    pub playback_session_count: i64,
    pub mix_play_count: i64,
    pub mbid_file_coverage: i64,
    pub isrc_file_coverage: i64,
    pub barcode_file_coverage: i64,
    pub acoustid_file_coverage: i64,
    pub ambiguous_track_count: i64,
    pub malformed_identifier_count: i64,
    pub conflicts: Vec<String>,
    pub diagnostics: Vec<String>,
    pub files: Vec<BaselineFile>,
    pub verification: Option<VerificationView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BaselineFile {
    pub media_file_id: i64,
    pub track_id: i64,
    pub path: String,
    pub normalized_identity_key: Option<String>,
    pub file_size: i64,
    pub modified_ns: i64,
    pub content_sha256: Option<String>,
    pub identifier_version: i64,
    pub scanned_at: Option<String>,
    pub track_full_listen_count: i64,
    pub observations: Vec<ObservationView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ObservationView {
    pub value_order: i64,
    pub tag_format: String,
    pub namespace: String,
    pub key: String,
    pub value: String,
    pub value_hex: String,
    pub identifier_kind: String,
    pub state: &'static str,
    pub is_valid: bool,
    pub validation_error: Option<String>,
    pub file_size: i64,
    pub modified_ns: i64,
    pub content_sha256: String,
    pub scanned_at: String,
    pub identifier_version: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct VerificationView {
    pub release_mbid: String,
    pub state: String,
    pub evidence: Vec<String>,
    pub core_fields: Vec<CoreFieldView>,
    pub source_url: String,
    pub fetched_at: String,
    pub license_class: String,
    pub license_url: String,
    pub modification: String,
    pub redirected: bool,
    pub tracks: Vec<TrackVerificationView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TrackVerificationView {
    pub track_id: i64,
    pub release_track_mbid: Option<String>,
    pub recording_mbid: Option<String>,
    pub state: String,
    pub evidence: Vec<String>,
    pub core_fields: Vec<CoreFieldView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CoreFieldView {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CandidateView {
    pub release_mbid: String,
    pub position: i64,
    pub state: String,
    pub title: String,
    pub artist_names: String,
    pub source_url: String,
    pub fetched_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AttributionView {
    pub entity_type: String,
    pub mbid: String,
    pub request_variant: String,
    pub version: i64,
    pub source_url: String,
    pub final_url: String,
    pub fetched_at: String,
    pub license_class: String,
    pub license_url: String,
    pub redirected: bool,
    pub modification: String,
    pub response_kind: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SupplementaryAttribution {
    pub entity_type: String,
    pub mbid: String,
    pub request_variant: String,
    pub version: i64,
    pub source_url: String,
    pub fetched_at: String,
    pub license_class: String,
    pub license_url: String,
    pub modification: String,
    pub product_use: &'static str,
}

#[derive(Debug, Clone)]
struct ObservationRow {
    media_file_id: i64,
    track_id: i64,
    value_order: i64,
    tag_format: String,
    namespace: String,
    key: String,
    value: String,
    value_hex: String,
    identifier_kind: String,
    is_valid: bool,
    validation_error: Option<String>,
    file_size: i64,
    modified_ns: i64,
    content_sha256: String,
    scanned_at: String,
    identifier_version: i64,
}

impl ObservationRow {
    fn kind(&self) -> Option<IdentifierKind> {
        IdentifierKind::from_str(&self.identifier_kind)
    }
    fn view(&self) -> ObservationView {
        ObservationView {
            value_order: self.value_order,
            tag_format: self.tag_format.clone(),
            namespace: self.namespace.clone(),
            key: self.key.clone(),
            value: self.value.clone(),
            value_hex: self.value_hex.clone(),
            identifier_kind: self.identifier_kind.clone(),
            state: if self.identifier_version != 1 {
                "quarantined"
            } else if self.kind() == Some(IdentifierKind::Unparsed)
                && crate::metadata_tags::is_supported_identifier_namespace(
                    &self.namespace,
                    &self.key,
                )
            {
                "conflict"
            } else if self.kind() == Some(IdentifierKind::Unparsed) {
                "diagnostic"
            } else {
                "declared"
            },
            is_valid: self.is_valid,
            validation_error: self.validation_error.clone(),
            file_size: self.file_size,
            modified_ns: self.modified_ns,
            content_sha256: self.content_sha256.clone(),
            scanned_at: self.scanned_at.clone(),
            identifier_version: self.identifier_version,
        }
    }
}

#[derive(Debug, sqlx::FromRow)]
struct ObservationDbRow {
    media_file_id: i64,
    track_id: i64,
    value_order: i64,
    tag_format: String,
    namespace: String,
    key: String,
    value: String,
    value_hex: String,
    identifier_kind: String,
    is_valid: i64,
    validation_error: Option<String>,
    file_size: i64,
    modified_ns: i64,
    content_sha256: String,
    scanned_at: String,
    identifier_version: i64,
}

impl From<ObservationDbRow> for ObservationRow {
    fn from(row: ObservationDbRow) -> Self {
        Self {
            media_file_id: row.media_file_id,
            track_id: row.track_id,
            value_order: row.value_order,
            tag_format: row.tag_format,
            namespace: row.namespace,
            key: row.key,
            value: row.value,
            value_hex: row.value_hex,
            identifier_kind: row.identifier_kind,
            is_valid: row.is_valid != 0,
            validation_error: row.validation_error,
            file_size: row.file_size,
            modified_ns: row.modified_ns,
            content_sha256: row.content_sha256,
            scanned_at: row.scanned_at,
            identifier_version: row.identifier_version,
        }
    }
}

#[derive(Debug, Clone)]
struct LocalTrack {
    id: i64,
    title: String,
    normalized_identity_key: Option<String>,
    disc_number: Option<i64>,
    track_number: Option<i64>,
    duration_ms: i64,
    artist_names: Vec<String>,
    observations: Vec<ObservationRow>,
}

#[derive(Debug, Clone)]
struct LocalAlbum {
    id: i64,
    title: String,
    album_artist: String,
    tracks: Vec<LocalTrack>,
    observations: Vec<ObservationRow>,
}

fn current_identifier_album(album: &LocalAlbum) -> LocalAlbum {
    let mut current = album.clone();
    current
        .observations
        .retain(|observation| observation.identifier_version == 1);
    for track in &mut current.tracks {
        track
            .observations
            .retain(|observation| observation.identifier_version == 1);
    }
    current
}

#[derive(Debug, sqlx::FromRow)]
struct LocalTrackRow {
    id: i64,
    title: String,
    normalized_identity_key: Option<String>,
    disc_number: Option<i64>,
    track_number: Option<i64>,
    duration_ms: i64,
}

impl MusicBrainzService {
    async fn load_album(
        &self,
        album_id: i64,
        include_incomplete: bool,
    ) -> Result<Option<LocalAlbum>> {
        let Some((title, album_artist)) = sqlx::query_as::<_, (String, String)>(
            "SELECT a.title, ar.name FROM albums a JOIN artists ar ON ar.id = a.album_artist_id \
             WHERE a.id = ?",
        )
        .bind(album_id)
        .fetch_optional(self.pool())
        .await?
        else {
            return Ok(None);
        };
        let rows = sqlx::query_as::<_, LocalTrackRow>(
            "SELECT id, title, normalized_identity_key, \
            disc_number, track_number, duration_ms FROM tracks WHERE album_id = ? ORDER BY id",
        )
        .bind(album_id)
        .fetch_all(self.pool())
        .await?;
        let artist_rows = sqlx::query_as::<_, (i64, String)>(
            "SELECT ta.track_id, ar.name FROM track_artists ta JOIN tracks t ON t.id = ta.track_id \
             JOIN artists ar ON ar.id = ta.artist_id WHERE t.album_id = ? \
             ORDER BY ta.track_id, ta.position, ar.id",
        )
        .bind(album_id)
        .fetch_all(self.pool())
        .await?;
        let mut artists: HashMap<i64, Vec<String>> = HashMap::new();
        for (track_id, name) in artist_rows {
            artists.entry(track_id).or_default().push(name);
        }
        let observations = self.load_observations(album_id, include_incomplete).await?;
        let mut by_track: HashMap<i64, Vec<ObservationRow>> = HashMap::new();
        for observation in &observations {
            by_track
                .entry(observation.track_id)
                .or_default()
                .push(observation.clone());
        }
        let tracks = rows
            .into_iter()
            .map(|row| LocalTrack {
                id: row.id,
                title: row.title,
                normalized_identity_key: row.normalized_identity_key,
                disc_number: row.disc_number,
                track_number: row.track_number,
                duration_ms: row.duration_ms,
                artist_names: artists.remove(&row.id).unwrap_or_default(),
                observations: by_track.remove(&row.id).unwrap_or_default(),
            })
            .collect();
        Ok(Some(LocalAlbum {
            id: album_id,
            title,
            album_artist,
            tracks,
            observations,
        }))
    }

    async fn load_observations(
        &self,
        album_id: i64,
        include_incomplete: bool,
    ) -> Result<Vec<ObservationRow>> {
        let version_filter = if include_incomplete {
            ""
        } else {
            "AND mf.identifier_version = 1"
        };
        let sql = format!(
            "SELECT o.media_file_id, mf.track_id, o.value_order, o.tag_format, o.namespace, \
                    o.key, o.value, o.value_hex, o.identifier_kind, o.is_valid, \
                    o.validation_error, o.file_size, o.modified_ns, o.content_sha256, o.scanned_at, \
                    mf.identifier_version \
             FROM media_file_identifier_observations o \
             JOIN media_files mf ON mf.id = o.media_file_id JOIN tracks t ON t.id = mf.track_id \
             WHERE t.album_id = ? {version_filter} ORDER BY mf.id, o.value_order"
        );
        let rows = sqlx::query_as::<_, ObservationDbRow>(&sql)
            .bind(album_id)
            .fetch_all(self.pool())
            .await?;
        Ok(rows.into_iter().map(ObservationRow::from).collect())
    }

    async fn identifier_import_issues(&self, album_id: i64) -> Result<Vec<String>> {
        let rows = sqlx::query_as::<_, (String, i64, Option<String>)>(
            "SELECT mf.path, mf.identifier_version, mf.identity_diagnostic \
             FROM media_files mf JOIN tracks t ON t.id = mf.track_id \
             WHERE t.album_id = ? AND mf.identifier_version <> 1 ORDER BY mf.path, mf.id",
        )
        .bind(album_id)
        .fetch_all(self.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|(path, version, diagnostic)| {
                let state = if version == 0 { "pending" } else { "incomplete" };
                let diagnostic = diagnostic
                    .filter(|message| !message.trim().is_empty())
                    .map(|message| format!(" Diagnostic: {message}"))
                    .unwrap_or_default();
                format!(
                    "Media File {path} identifier import is {state} (version {version}); observations are quarantined and a complete local rescan is required before verification.{diagnostic}"
                )
            })
            .collect())
    }

    /// Offline only. There is no transport path in this method.
    pub async fn baseline(&self, album_id: i64, user_id: i64) -> MbResult<Baseline> {
        let album = self
            .load_album(album_id, true)
            .await?
            .ok_or_else(|| MusicBrainzError::NotFound("Album not found".into()))?;
        let current_album = current_identifier_album(&album);
        let mut conflicts = declaration_conflicts(&current_album);
        conflicts.extend(self.identifier_import_issues(album_id).await?);
        let malformed_identifier_count = current_album
            .observations
            .iter()
            .filter(|o| !o.is_valid)
            .count() as i64;
        let ambiguous_track_count = current_album
            .tracks
            .iter()
            .filter(|track| {
                track.normalized_identity_key.is_none()
                    || !track_declaration_conflicts(track).is_empty()
            })
            .count() as i64;
        let full_listen_count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM track_full_listens WHERE user_id = ? AND album_id = ?",
        )
        .bind(user_id)
        .bind(album_id)
        .fetch_one(self.pool())
        .await?;
        let tracks_with_full_listens = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(DISTINCT track_id) FROM track_full_listens WHERE user_id = ? AND album_id = ?")
            .bind(user_id).bind(album_id).fetch_one(self.pool()).await?;
        // ADR-0007 stores only Sessions with a Full Listen. Count actual Session
        // rows selected for this Album or containing one of its Full Listens;
        // do not invent empty Sessions or count raw callback rows.
        let playback_session_count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM (SELECT ps.user_id, ps.id FROM playback_sessions ps \
             WHERE ps.user_id = ? AND (ps.selected_album_id = ? OR EXISTS ( \
               SELECT 1 FROM track_full_listens fl WHERE fl.user_id = ps.user_id \
                 AND fl.session_id = ps.id AND fl.album_id = ?)) \
             GROUP BY ps.user_id, ps.id)",
        )
        .bind(user_id)
        .bind(album_id)
        .bind(album_id)
        .fetch_one(self.pool())
        .await?;
        let mix_play_count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM track_full_listens fl \
             JOIN playback_sessions ps ON ps.user_id = fl.user_id AND ps.id = fl.session_id \
             JOIN mix_tracks mt ON mt.mix_id = ps.selected_mix_id AND mt.track_id = fl.track_id \
             WHERE fl.user_id = ? AND fl.album_id = ?",
        )
        .bind(user_id)
        .bind(album_id)
        .fetch_one(self.pool())
        .await?;
        let listen_counts: HashMap<i64, i64> = sqlx::query_as::<_, (i64, i64)>(
            "SELECT track_id, COUNT(*) FROM track_full_listens WHERE user_id = ? AND album_id = ? \
             GROUP BY track_id",
        )
        .bind(user_id)
        .bind(album_id)
        .fetch_all(self.pool())
        .await?
        .into_iter()
        .collect();
        let file_rows = sqlx::query_as::<
            _,
            (
                i64,
                i64,
                String,
                Option<String>,
                i64,
                i64,
                Option<String>,
                i64,
                String,
            ),
        >(
            "SELECT mf.id, mf.track_id, mf.path, t.normalized_identity_key, mf.file_size, \
                    mf.modified_ns, mf.content_sha256, mf.identifier_version, mf.updated_at \
             FROM media_files mf JOIN tracks t ON t.id = mf.track_id \
             WHERE t.album_id = ? ORDER BY mf.path, mf.id",
        )
        .bind(album_id)
        .fetch_all(self.pool())
        .await?;
        let mut files = Vec::new();
        for (
            media_file_id,
            track_id,
            path,
            normalized_identity_key,
            file_size,
            modified_ns,
            content_sha256,
            identifier_version,
            updated_at,
        ) in file_rows
        {
            let mut observations: Vec<ObservationRow> = album
                .observations
                .iter()
                .filter(|observation| observation.media_file_id == media_file_id)
                .cloned()
                .collect();
            let scanned_at = (identifier_version == 1).then(|| {
                observations
                    .first()
                    .map(|o| o.scanned_at.clone())
                    .unwrap_or(updated_at)
            });
            observations.sort_by_key(|observation| observation.value_order);
            files.push(BaselineFile {
                media_file_id,
                track_id,
                path,
                normalized_identity_key,
                file_size,
                modified_ns,
                content_sha256,
                identifier_version,
                scanned_at,
                track_full_listen_count: listen_counts.get(&track_id).copied().unwrap_or(0),
                observations: observations.iter().map(ObservationRow::view).collect(),
            });
        }
        let identifier_imported_file_count = files
            .iter()
            .filter(|file| file.identifier_version == 1)
            .count() as i64;
        let identifier_pending_file_count = files
            .iter()
            .filter(|file| file.identifier_version == 0)
            .count() as i64;
        let identifier_incomplete_file_count = files
            .iter()
            .filter(|file| file.identifier_version >= 2)
            .count() as i64;
        let diagnostics = sqlx::query_as::<_, (String,)>(
            "SELECT se.message FROM scan_errors se \
             JOIN media_files mf ON mf.path = se.path \
             JOIN tracks t ON t.id = mf.track_id \
             WHERE t.album_id = ? ORDER BY se.rowid",
        )
        .bind(album_id)
        .fetch_all(self.pool())
        .await?;
        Ok(Baseline {
            album_id: album.id,
            generated_at: format_timestamp(self.now()),
            advisory_state: "declared",
            track_count: album.tracks.len() as i64,
            media_file_count: files.len() as i64,
            identifier_imported_file_count,
            identifier_pending_file_count,
            identifier_incomplete_file_count,
            tracks_with_full_listens,
            full_listen_count,
            playback_session_count,
            mix_play_count,
            mbid_file_coverage: coverage_count(&current_album, |kind| kind.is_mbid()),
            isrc_file_coverage: coverage_count(&current_album, |kind| kind == IdentifierKind::Isrc),
            barcode_file_coverage: coverage_count(&current_album, |kind| {
                kind == IdentifierKind::Barcode
            }),
            acoustid_file_coverage: coverage_count(&current_album, |kind| {
                matches!(
                    kind,
                    IdentifierKind::AcoustId | IdentifierKind::AcoustIdFingerprint
                )
            }),
            ambiguous_track_count,
            malformed_identifier_count,
            conflicts,
            diagnostics: diagnostics.into_iter().map(|row| row.0).collect(),
            files,
            verification: self.load_verification(album_id).await?,
        })
    }

    async fn load_verification(&self, album_id: i64) -> Result<Option<VerificationView>> {
        let row = sqlx::query_as::<
            _,
            (
                String,
                String,
                String,
                String,
                String,
                String,
                String,
                String,
                i64,
            ),
        >(
            "SELECT release_mbid, state, evidence_json, source_url, fetched_at, license_class, \
                    license_url, modification, redirected FROM musicbrainz_album_verifications \
             WHERE album_id = ?",
        )
        .bind(album_id)
        .fetch_optional(self.pool())
        .await?;
        let Some((
            release_mbid,
            state,
            evidence_json,
            source_url,
            fetched_at,
            license_class,
            license_url,
            modification,
            redirected,
        )) = row
        else {
            return Ok(None);
        };
        let confirmed = state == "confirmed";
        let core_fields = if confirmed {
            parse_core_fields(&evidence_json)
        } else {
            Vec::new()
        };
        let track_rows =
            sqlx::query_as::<_, (i64, Option<String>, Option<String>, String, String)>(
                "SELECT track_id, release_track_mbid, recording_mbid, state, evidence_json \
             FROM musicbrainz_track_verifications WHERE album_id = ? ORDER BY track_id",
            )
            .bind(album_id)
            .fetch_all(self.pool())
            .await?;
        Ok(Some(VerificationView {
            release_mbid,
            state,
            evidence: parse_evidence(&evidence_json),
            core_fields,
            source_url,
            fetched_at,
            license_class,
            license_url,
            modification,
            redirected: redirected != 0,
            tracks: track_rows
                .into_iter()
                .map(
                    |(track_id, release_track_mbid, recording_mbid, state, evidence_json)| {
                        let core_fields = if confirmed && state == "confirmed" {
                            parse_core_fields(&evidence_json)
                        } else {
                            Vec::new()
                        };
                        TrackVerificationView {
                            track_id,
                            release_track_mbid,
                            recording_mbid,
                            state,
                            evidence: parse_evidence(&evidence_json),
                            core_fields,
                        }
                    },
                )
                .collect(),
        }))
    }

    async fn load_required_verification(&self, album_id: i64) -> MbResult<VerificationView> {
        self.load_verification(album_id).await?.ok_or_else(|| {
            MusicBrainzError::Internal(anyhow!("verification snapshot was not stored"))
        })
    }
}

fn parse_evidence(value: &str) -> Vec<String> {
    let parsed = serde_json::from_str::<Value>(value)
        .unwrap_or_else(|_| Value::Array(vec![Value::String(value.into())]));
    match parsed {
        Value::Array(messages) => messages
            .into_iter()
            .map(|message| match message {
                Value::String(message) => message,
                other => other.to_string(),
            })
            .collect(),
        Value::Object(envelope) => envelope
            .get("messages")
            .and_then(Value::as_array)
            .map(|messages| {
                messages
                    .iter()
                    .map(|message| match message {
                        Value::String(message) => message.clone(),
                        other => other.to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

fn parse_core_fields(value: &str) -> Vec<CoreFieldView> {
    let Ok(Value::Object(envelope)) = serde_json::from_str::<Value>(value) else {
        return Vec::new();
    };
    envelope
        .get("core")
        .and_then(Value::as_object)
        .map(|core| {
            core.iter()
                .map(|(key, value)| CoreFieldView {
                    label: key.replace('_', " "),
                    value: match value {
                        Value::String(value) => value.clone(),
                        Value::Null => "—".into(),
                        other => other.to_string(),
                    },
                })
                .collect()
        })
        .unwrap_or_default()
}

fn coverage_count(album: &LocalAlbum, predicate: impl Fn(IdentifierKind) -> bool) -> i64 {
    album
        .observations
        .iter()
        .filter(|observation| {
            observation.is_valid && observation.kind().map(&predicate).unwrap_or(false)
        })
        .map(|observation| observation.media_file_id)
        .collect::<HashSet<_>>()
        .len() as i64
}

fn observation_values(observations: &[ObservationRow], kind: IdentifierKind) -> Vec<String> {
    let mut values: Vec<String> = Vec::new();
    for observation in observations
        .iter()
        .filter(|observation| observation.is_valid && observation.kind() == Some(kind))
    {
        let duplicate = if kind.is_mbid() || kind == IdentifierKind::AcoustId {
            values
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&observation.value))
        } else if kind == IdentifierKind::Isrc {
            values
                .iter()
                .any(|existing| normalized_isrc(existing) == normalized_isrc(&observation.value))
        } else {
            values.contains(&observation.value)
        };
        if !duplicate {
            values.push(observation.value.clone())
        }
    }
    values
}

fn ordered_sequences(observations: &[ObservationRow], kind: IdentifierKind) -> Vec<Vec<String>> {
    let mut by_namespace: BTreeMap<(i64, String, String), Vec<(i64, String)>> = BTreeMap::new();
    for observation in observations
        .iter()
        .filter(|observation| observation.is_valid && observation.kind() == Some(kind))
    {
        by_namespace
            .entry((
                observation.media_file_id,
                observation.tag_format.clone(),
                observation.namespace.clone(),
            ))
            .or_default()
            .push((observation.value_order, observation.value.clone()));
    }
    by_namespace
        .into_values()
        .map(|mut values| {
            values.sort_by_key(|(order, _)| *order);
            values
                .into_iter()
                .map(|(_, value)| {
                    if kind.is_mbid() || kind == IdentifierKind::AcoustId {
                        value.to_ascii_lowercase()
                    } else {
                        value
                    }
                })
                .collect()
        })
        .collect()
}

fn track_declaration_conflicts(track: &LocalTrack) -> Vec<String> {
    let mut conflicts = Vec::new();
    for observation in track.observations.iter().filter(|observation| {
        !observation.is_valid
            && (observation.kind() != Some(IdentifierKind::Unparsed)
                || crate::metadata_tags::is_supported_identifier_namespace(
                    &observation.namespace,
                    &observation.key,
                ))
    }) {
        conflicts.push(format!(
            "Media File {} has malformed {} value {:?}: {}",
            observation.media_file_id,
            observation.identifier_kind,
            observation.value,
            observation
                .validation_error
                .as_deref()
                .unwrap_or("invalid identifier")
        ));
    }
    for kind in [
        IdentifierKind::Recording,
        IdentifierKind::ReleaseTrack,
        IdentifierKind::Release,
        IdentifierKind::ReleaseGroup,
        IdentifierKind::Work,
        IdentifierKind::Isrc,
        IdentifierKind::Barcode,
        IdentifierKind::AcoustId,
        IdentifierKind::AcoustIdFingerprint,
    ] {
        let values = observation_values(&track.observations, kind);
        if values.len() > 1 {
            conflicts.push(format!(
                "local Track {} declares conflicting {} identifiers: {}",
                track.id,
                kind.as_str(),
                values.join(", ")
            ));
        }
    }
    let sequences = ordered_sequences(&track.observations, IdentifierKind::Artist);
    if sequences.windows(2).any(|pair| pair[0] != pair[1]) {
        conflicts.push(format!(
            "local Track {} has conflicting ordered Artist ID declarations",
            track.id
        ));
    }
    conflicts
}

fn declaration_conflicts(album: &LocalAlbum) -> Vec<String> {
    let mut conflicts = Vec::new();
    let releases = observation_values(&album.observations, IdentifierKind::Release);
    if releases.len() > 1 {
        conflicts.push(format!(
            "Album declares conflicting Release MBIDs: {}",
            releases.join(", ")
        ));
    }
    for kind in [IdentifierKind::Barcode, IdentifierKind::ReleaseGroup] {
        let values = observation_values(&album.observations, kind);
        if values.len() > 1 {
            conflicts.push(format!(
                "Album declares conflicting {} identifiers: {}",
                kind.as_str(),
                values.join(", ")
            ));
        }
    }
    let artists = ordered_sequences(&album.observations, IdentifierKind::ReleaseArtist);
    if artists.windows(2).any(|pair| pair[0] != pair[1]) {
        conflicts.push("Album has conflicting ordered Release Artist ID declarations".into());
    }
    for track in &album.tracks {
        conflicts.extend(track_declaration_conflicts(track))
    }
    conflicts
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct ArtistSummary {
    id: String,
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct ArtistCredit {
    name: String,
    #[serde(default)]
    joinphrase: String,
    artist: ArtistSummary,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Recording {
    id: String,
    title: String,
    #[serde(default)]
    length: Option<i64>,
    #[serde(default)]
    isrcs: Vec<String>,
    #[serde(default)]
    artist_credit: Vec<ArtistCredit>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct ReleaseTrack {
    id: String,
    title: String,
    #[serde(default)]
    position: Option<i64>,
    #[serde(default)]
    length: Option<i64>,
    recording: Recording,
    #[serde(default)]
    artist_credit: Vec<ArtistCredit>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Medium {
    #[serde(default)]
    position: Option<i64>,
    #[serde(default)]
    tracks: Vec<ReleaseTrack>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct LabelSummary {
    id: String,
    name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct ReleaseLabel {
    #[serde(default)]
    catalog_number: Option<String>,
    #[serde(default)]
    label: Option<LabelSummary>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Release {
    id: String,
    title: String,
    #[serde(default)]
    barcode: Option<String>,
    #[serde(default)]
    labels: Vec<ReleaseLabel>,
    #[serde(default)]
    artist_credit: Vec<ArtistCredit>,
    #[serde(default)]
    media: Vec<Medium>,
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    #[serde(default)]
    releases: Vec<ReleaseSummary>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct ReleaseSummary {
    id: String,
    title: String,
    #[serde(default)]
    artist_credit: Vec<ArtistCredit>,
}

#[derive(Debug, Clone)]
struct ValidatedTrack {
    track_id: i64,
    release_track_mbid: Option<String>,
    recording_mbid: Option<String>,
    state: &'static str,
    evidence: Vec<String>,
    core_metadata: Value,
}

#[derive(Debug, Clone)]
struct ValidationResult {
    state: &'static str,
    evidence: Vec<String>,
    core_metadata: Value,
    tracks: Vec<ValidatedTrack>,
}

fn credit_names(credits: &[ArtistCredit]) -> Vec<String> {
    credits.iter().map(|credit| credit.name.clone()).collect()
}
fn credit_ids(credits: &[ArtistCredit]) -> Vec<String> {
    credits
        .iter()
        .map(|credit| credit.artist.id.to_ascii_lowercase())
        .collect()
}
fn credit_joinphrases(credits: &[ArtistCredit]) -> Vec<String> {
    credits
        .iter()
        .map(|credit| credit.joinphrase.clone())
        .collect()
}
fn credit_display(credits: &[ArtistCredit]) -> String {
    credits
        .iter()
        .map(|credit| format!("{}{}", credit.name, credit.joinphrase))
        .collect()
}
fn normalized_names_match(left: &[String], right: &[String]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| normalize_component(left) == normalize_component(right))
}
fn normalized_isrc(value: &str) -> String {
    value
        .chars()
        .filter(|character| *character != '-')
        .collect::<String>()
        .to_ascii_uppercase()
}
fn remote_tracks(release: &Release) -> Vec<(i64, &ReleaseTrack)> {
    let mut tracks = Vec::new();
    for medium in &release.media {
        for track in &medium.tracks {
            tracks.push((medium.position.unwrap_or(0), track));
        }
    }
    tracks
}

fn credit_evidence_issues(credits: &[ArtistCredit], context: &str) -> Vec<String> {
    let mut issues = Vec::new();
    for credit in credits {
        if let Err(error) = validate_mbid(&credit.artist.id) {
            issues.push(format!("{context} has invalid Artist MBID: {error}"));
        }
    }
    issues
}

fn recording_evidence_issues(recording: &Recording, context: &str) -> Vec<String> {
    let mut issues = Vec::new();
    if let Err(error) = validate_mbid(&recording.id) {
        issues.push(format!("{context} has invalid Recording MBID: {error}"));
    }
    issues.extend(credit_evidence_issues(&recording.artist_credit, context));
    for isrc in &recording.isrcs {
        if let Err(error) = crate::metadata_tags::validate_identifier(IdentifierKind::Isrc, isrc) {
            issues.push(format!("{context} has invalid ISRC: {error}"));
        }
    }
    issues
}

fn release_evidence_issues(release: &Release) -> Vec<String> {
    let mut issues = Vec::new();
    if let Err(error) = validate_mbid(&release.id) {
        issues.push(format!("Release has invalid MBID: {error}"));
    }
    issues.extend(credit_evidence_issues(&release.artist_credit, "Release"));
    if let Some(barcode) = &release.barcode
        && let Err(error) =
            crate::metadata_tags::validate_identifier(IdentifierKind::Barcode, barcode)
    {
        issues.push(format!("Release has invalid barcode: {error}"));
    }
    for label in &release.labels {
        if let Some(info) = &label.label {
            if let Err(error) = validate_mbid(&info.id) {
                issues.push(format!("Release label has invalid MBID: {error}"));
            }
            if info.name.trim().is_empty() {
                issues.push(format!("Release label {} has an empty name", info.id));
            }
        }
    }
    let mut track_ids = HashSet::new();
    let mut positions = HashSet::new();
    let mut medium_positions = HashSet::new();
    for medium in &release.media {
        let Some(disc) = medium.position else {
            issues.push("Release medium is missing position evidence".into());
            continue;
        };
        if disc <= 0 {
            issues.push(format!("Release medium position {disc} is not positive"));
            continue;
        }
        if !medium_positions.insert(disc) {
            issues.push(format!("duplicate Release medium position {disc}"));
        }
        for track in &medium.tracks {
            let context = format!("Release Track {}", track.id);
            if let Err(error) = validate_mbid(&track.id) {
                issues.push(format!("{context} has invalid MBID: {error}"));
            }
            if !track_ids.insert(track.id.to_ascii_lowercase()) {
                issues.push(format!("duplicate Release Track MBID {}", track.id));
            }
            let Some(position) = track.position else {
                issues.push(format!("{context} is missing position evidence"));
                continue;
            };
            if position <= 0 {
                issues.push(format!("{context} position {position} is not positive"));
                continue;
            }
            if !positions.insert((disc, position)) {
                issues.push(format!("duplicate Release position {disc}/{position}"));
            }
            issues.extend(recording_evidence_issues(&track.recording, &context));
            issues.extend(credit_evidence_issues(&track.artist_credit, &context));
        }
    }
    issues
}

fn validate_exact_album(
    local: &LocalAlbum,
    fetched_recordings: &HashMap<String, Recording>,
    release: &Release,
    requested_mbid: &str,
    redirected: bool,
    entity_issues: &[String],
) -> ValidationResult {
    let mut evidence = entity_issues.to_vec();
    let mut rejected = false;
    let mut conflict = !entity_issues.is_empty();
    if redirected || !release.id.eq_ignore_ascii_case(requested_mbid) {
        conflict = true;
        evidence.push(format!(
            "Release redirect/entity mismatch: requested {requested_mbid}, received {}",
            release.id
        ));
    }
    if normalize_component(&local.title) != normalize_component(&release.title) {
        rejected = true;
        evidence.push(format!(
            "Album title mismatch: {:?} versus {:?}",
            local.title, release.title
        ));
    }
    if normalize_component(&local.album_artist)
        != normalize_component(&credit_display(&release.artist_credit))
    {
        rejected = true;
        evidence.push(format!(
            "ordered Album Artist credits mismatch: {:?} versus {:?}",
            local.album_artist,
            credit_display(&release.artist_credit)
        ));
    }
    let declaration_issues = declaration_conflicts(local);
    conflict |= !declaration_issues.is_empty();
    evidence.extend(declaration_issues);
    let declared_releases = observation_values(&local.observations, IdentifierKind::Release);
    if declared_releases
        .iter()
        .any(|mbid| !mbid.eq_ignore_ascii_case(requested_mbid))
    {
        conflict = true;
        evidence.push(format!(
            "declared Release MBIDs {} do not match {requested_mbid}",
            declared_releases.join(", ")
        ));
    }
    let barcodes = observation_values(&local.observations, IdentifierKind::Barcode);
    if barcodes.len() > 1 {
        conflict = true;
        evidence.push(format!(
            "conflicting barcode declarations: {}",
            barcodes.join(", ")
        ));
    }
    if let Some(declared) = barcodes.first() {
        match release.barcode.as_deref() {
            Some(remote) if declared == remote => {}
            Some(remote) => {
                conflict = true;
                evidence.push(format!(
                    "barcode mismatch: declared {declared}, Release has {remote}"
                ));
            }
            None => {
                conflict = true;
                evidence.push(format!(
                    "barcode {declared} is declared locally but missing from the exact Release"
                ));
            }
        }
    }
    let catalog_numbers = observation_values(&local.observations, IdentifierKind::CatalogNumber);
    if !catalog_numbers.is_empty() {
        let remote: HashSet<String> = release
            .labels
            .iter()
            .filter_map(|label| label.catalog_number.clone())
            .collect();
        if remote.is_empty() {
            conflict = true;
            evidence
                .push("declared catalog numbers lack exact Release label/catalog evidence".into());
        }
        for declared in catalog_numbers {
            if !remote.contains(&declared) {
                conflict = true;
                evidence.push(format!(
                    "catalog number {declared} is absent from the exact Release label/catalog pairs"
                ));
            }
        }
    }
    for declared in ordered_sequences(&local.observations, IdentifierKind::ReleaseArtist) {
        if declared != credit_ids(&release.artist_credit) {
            conflict = true;
            evidence.push("ordered Release Artist MBIDs do not match Release credits".into());
        }
    }

    let remote = remote_tracks(release);
    let mut validated = Vec::new();
    let mut selected_by_track: HashMap<i64, Option<usize>> = HashMap::new();
    let mut local_positions = HashSet::new();
    for track in &local.tracks {
        let mut issues = track_declaration_conflicts(track);
        if track.disc_number.is_none() || track.track_number.is_none() {
            issues.push("local Track is missing disc/track position evidence".into());
        }
        if let (Some(disc), Some(position)) = (track.disc_number, track.track_number) {
            if disc <= 0 || position <= 0 {
                issues.push(format!(
                    "local Track position {disc}/{position} is not positive"
                ));
            }
            if !local_positions.insert((disc, position)) {
                issues.push(format!("duplicate local Track position {disc}/{position}"));
            }
        }
        let declared_tracks = observation_values(&track.observations, IdentifierKind::ReleaseTrack);
        let declared_recordings =
            observation_values(&track.observations, IdentifierKind::Recording);
        let mut selected = None;
        if let Some(declared) = declared_tracks.first() {
            selected = remote
                .iter()
                .position(|(_, candidate)| candidate.id.eq_ignore_ascii_case(declared));
            if selected.is_none() {
                issues.push(format!(
                    "declared Release Track {declared} does not belong to Release {}",
                    release.id
                ));
            }
        } else if let Some(declared) = declared_recordings.first() {
            let matches: Vec<usize> = remote
                .iter()
                .enumerate()
                .filter(|(_, (_, candidate))| candidate.recording.id.eq_ignore_ascii_case(declared))
                .map(|(index, _)| index)
                .collect();
            if matches.len() == 1 {
                selected = matches.first().copied();
            } else {
                // Repeated Recordings are valid only when exactly one appearance
                // has the local disc/track position, forming a one-to-one mapping.
                let disc = track.disc_number.unwrap_or(0);
                let positioned: Vec<usize> = matches
                    .iter()
                    .copied()
                    .filter(|index| {
                        let (remote_disc, candidate) = remote[*index];
                        remote_disc == disc && candidate.position == track.track_number
                    })
                    .collect();
                if positioned.len() == 1 {
                    selected = positioned.first().copied();
                } else {
                    issues.push(format!(
                        "Recording {declared} has {} appearances and {} exact position matches; Release Track is ambiguous",
                        matches.len(),
                        positioned.len()
                    ));
                }
            }
        } else {
            let disc = track.disc_number.unwrap_or(0);
            let matches: Vec<usize> = remote
                .iter()
                .enumerate()
                .filter(|(_, (remote_disc, candidate))| {
                    *remote_disc == disc && candidate.position == track.track_number
                })
                .map(|(index, _)| index)
                .collect();
            if matches.len() == 1 {
                selected = matches.first().copied();
            } else {
                issues.push(format!(
                    "position {:?}/{:?} selects {} Release Tracks",
                    track.disc_number,
                    track.track_number,
                    matches.len()
                ));
            }
        }
        selected_by_track.insert(track.id, selected);
        if let Some(index) = selected {
            let (disc, candidate) = remote[index];
            if candidate.position != track.track_number || disc != track.disc_number.unwrap_or(0) {
                issues.push(format!(
                    "position mismatch: local {:?}/{:?}, Release {}/{}",
                    track.disc_number,
                    track.track_number,
                    disc,
                    candidate.position.unwrap_or(0)
                ));
            }
            if let Some(declared) = declared_recordings.first()
                && !candidate.recording.id.eq_ignore_ascii_case(declared)
            {
                issues.push(format!(
                    "Release Track references Recording {}, not declared {declared}",
                    candidate.recording.id
                ));
            }
            if normalize_component(&track.title) != normalize_component(&candidate.title) {
                issues.push(format!(
                    "Track title mismatch: {:?} versus {:?}",
                    track.title, candidate.title
                ));
            }
            let fetched_recording =
                fetched_recordings.get(&candidate.recording.id.to_ascii_lowercase());
            let recording_duration = fetched_recording.and_then(|recording| recording.length);
            if track.duration_ms <= 0 {
                issues.push("local duration evidence is missing or not positive".into());
            }
            match candidate.length {
                None => issues.push("Release Track duration evidence is missing".into()),
                Some(duration) if duration <= 0 => {
                    issues.push("Release Track duration evidence is not positive".into());
                }
                _ => {}
            }
            match recording_duration {
                None => issues.push("fetched Recording duration evidence is missing".into()),
                Some(duration) if duration <= 0 => {
                    issues.push("fetched Recording duration evidence is not positive".into());
                }
                _ => {}
            }
            if let (Some(release_track_duration), Some(recording_duration)) =
                (candidate.length, recording_duration)
                && release_track_duration > 0
                && recording_duration > 0
            {
                if track.duration_ms > 0 {
                    if (track.duration_ms - release_track_duration).abs() > DURATION_TOLERANCE_MS {
                        issues.push(format!(
                            "Release Track duration mismatch beyond {DURATION_TOLERANCE_MS}ms: local {}, Release Track {}",
                            track.duration_ms, release_track_duration
                        ));
                    }
                    if (track.duration_ms - recording_duration).abs() > DURATION_TOLERANCE_MS {
                        issues.push(format!(
                            "fetched Recording duration mismatch beyond {DURATION_TOLERANCE_MS}ms: local {}, Recording {}",
                            track.duration_ms, recording_duration
                        ));
                    }
                }
                if (release_track_duration - recording_duration).abs() > DURATION_TOLERANCE_MS {
                    issues.push(format!(
                        "Release Track and fetched Recording duration mismatch beyond {DURATION_TOLERANCE_MS}ms: {release_track_duration} versus {recording_duration}"
                    ));
                }
            }

            let recording_credits =
                fetched_recording.map(|recording| recording.artist_credit.as_slice());
            if candidate.artist_credit.is_empty() {
                issues.push("Release Track credit evidence is missing".into());
            } else {
                if !normalized_names_match(
                    &track.artist_names,
                    &credit_names(&candidate.artist_credit),
                ) {
                    issues.push(format!(
                        "Release Track ordered Artist credits mismatch: local {:?}, Release Track {:?}",
                        track.artist_names,
                        credit_names(&candidate.artist_credit)
                    ));
                }
                for declared in ordered_sequences(&track.observations, IdentifierKind::Artist) {
                    if declared != credit_ids(&candidate.artist_credit) {
                        issues.push(
                            "ordered Artist MBIDs do not match exact Release Track credits".into(),
                        );
                    }
                }
            }
            match recording_credits {
                None => issues.push("fetched Recording credit evidence is missing".into()),
                Some([]) => {
                    issues.push("fetched Recording credit evidence is missing".into());
                }
                Some(credits) => {
                    if !normalized_names_match(&track.artist_names, &credit_names(credits)) {
                        issues.push(format!(
                            "fetched Recording ordered Artist credits mismatch: local {:?}, Recording {:?}",
                            track.artist_names,
                            credit_names(credits)
                        ));
                    }
                    for declared in ordered_sequences(&track.observations, IdentifierKind::Artist) {
                        if declared != credit_ids(credits) {
                            issues.push(
                                "ordered Artist MBIDs do not match fetched Recording credits"
                                    .into(),
                            );
                        }
                    }
                    if !candidate.artist_credit.is_empty()
                        && (credit_ids(&candidate.artist_credit) != credit_ids(credits)
                            || credit_names(&candidate.artist_credit) != credit_names(credits)
                            || credit_joinphrases(&candidate.artist_credit)
                                != credit_joinphrases(credits))
                    {
                        issues.push(
                            "Release Track and fetched Recording ordered Artist IDs, credited names, or joinphrases differ".into(),
                        );
                    }
                }
            }
            for declared in observation_values(&track.observations, IdentifierKind::Isrc) {
                let matches = fetched_recordings
                    .get(&candidate.recording.id.to_ascii_lowercase())
                    .map(|recording| {
                        recording
                            .isrcs
                            .iter()
                            .any(|remote| normalized_isrc(remote) == normalized_isrc(&declared))
                    })
                    .unwrap_or(false);
                if !matches {
                    issues.push(format!(
                        "ISRC {declared} is absent from the fetched Recording {} or its ISRC evidence is missing",
                        candidate.recording.id
                    ));
                }
            }
            let exact_isrcs = fetched_recordings
                .get(&candidate.recording.id.to_ascii_lowercase())
                .map(|recording| recording.isrcs.clone())
                .unwrap_or_else(|| candidate.recording.isrcs.clone());
            validated.push(ValidatedTrack {
                track_id: track.id,
                release_track_mbid: Some(candidate.id.clone()),
                recording_mbid: Some(candidate.recording.id.clone()),
                state: if issues.is_empty() {
                    "confirmed"
                } else {
                    "conflict"
                },
                evidence: issues,
                core_metadata: json!({
                    "entity": "release_track", "mbid": &candidate.id,
                    "recording_mbid": &candidate.recording.id, "title": &candidate.title,
                    "disc": disc, "position": candidate.position,
                    "duration_ms": candidate.length,
                    "recording_duration_ms": recording_duration,
                    "artist_credits": credit_display(&candidate.artist_credit),
                    "artist_mbids": credit_ids(&candidate.artist_credit),
                    "recording_artist_credits": recording_credits.map(credit_display),
                    "recording_artist_mbids": recording_credits.map(credit_ids),
                    "isrcs": exact_isrcs,
                }),
            });
        } else {
            validated.push(ValidatedTrack {
                track_id: track.id,
                release_track_mbid: None,
                recording_mbid: declared_recordings.first().cloned(),
                state: "conflict",
                evidence: issues,
                core_metadata: json!({}),
            });
        }
    }

    let mut selections: HashMap<usize, Vec<i64>> = HashMap::new();
    for (track_id, selected) in &selected_by_track {
        if let Some(selected) = selected {
            selections.entry(*selected).or_default().push(*track_id)
        }
    }
    for (selected, track_ids) in &selections {
        if track_ids.len() > 1 {
            let remote_id = &remote[*selected].1.id;
            for track in validated
                .iter_mut()
                .filter(|track| track_ids.contains(&track.track_id))
            {
                track.state = "conflict";
                track.evidence.push(format!(
                    "multiple local Tracks map to Release Track {remote_id}; no automatic split"
                ));
            }
        }
    }
    // Exact Album verification requires a complete one-to-one mapping. A matching
    // subset must never confirm an incomplete local Album or ignore extra Tracks.
    if remote.len() != local.tracks.len() {
        conflict = true;
        evidence.push(format!(
            "Track count mismatch: local {}, Release {}",
            local.tracks.len(),
            remote.len()
        ));
    }
    for (index, (_, candidate)) in remote.iter().enumerate() {
        if !selections.contains_key(&index) {
            conflict = true;
            evidence.push(format!(
                "Release Track {} ({}) has no one-to-one local Track mapping",
                candidate.id, candidate.title
            ));
        }
    }
    if rejected {
        for track in &mut validated {
            track.state = "rejected"
        }
    } else {
        if conflict {
            for track in validated
                .iter_mut()
                .filter(|track| track.state == "confirmed")
            {
                track.state = "conflict";
                track
                    .evidence
                    .push("Album-level exact entity evidence is conflicted".into());
            }
        }
        if validated.iter().any(|track| track.state != "confirmed") {
            conflict = true;
        }
    }
    if validated.is_empty() {
        conflict = true;
        evidence.push("Album has no local Tracks to validate".into());
    }
    let state = if rejected {
        "rejected"
    } else if conflict {
        "conflict"
    } else {
        "confirmed"
    };
    ValidationResult {
        state,
        evidence,
        core_metadata: json!({
            "entity": "release", "mbid": &release.id, "title": &release.title,
            "artist_credits": credit_display(&release.artist_credit),
            "artist_mbids": credit_ids(&release.artist_credit),
            "barcode": &release.barcode, "track_count": remote.len(),
        }),
        tracks: validated,
    }
}

fn compare_recording(embedded: &Recording, fetched: &Recording) -> Vec<String> {
    let mut issues = Vec::new();
    if normalize_component(&embedded.title) != normalize_component(&fetched.title) {
        issues.push(format!(
            "Recording title differs between lookups: {:?} versus {:?}",
            embedded.title, fetched.title
        ));
    }
    if let (Some(left), Some(right)) = (embedded.length, fetched.length)
        && left != right
    {
        issues.push(format!(
            "Recording length differs between lookups: {left} versus {right}"
        ));
    }
    match (
        embedded.artist_credit.is_empty(),
        fetched.artist_credit.is_empty(),
    ) {
        (false, true) => issues.push(format!(
            "Fetched Recording {} is missing credit evidence",
            embedded.id
        )),
        (true, true) => issues.push(format!(
            "Recording {} has no ordered credit evidence in either lookup",
            embedded.id
        )),
        (true, false) => {
            // The Release variant may omit Recording credits. The complete
            // fetched credits are supporting evidence, not a Track-level fact.
        }
        (false, false) => {
            if credit_ids(&embedded.artist_credit) != credit_ids(&fetched.artist_credit)
                || credit_names(&embedded.artist_credit) != credit_names(&fetched.artist_credit)
                || credit_joinphrases(&embedded.artist_credit)
                    != credit_joinphrases(&fetched.artist_credit)
            {
                issues.push(format!(
                    "Recording {} ordered Artist IDs, credited names, or joinphrases differ between lookups",
                    embedded.id
                ));
            }
        }
    }
    let left: BTreeSet<String> = embedded
        .isrcs
        .iter()
        .map(|value| normalized_isrc(value))
        .collect();
    let right: BTreeSet<String> = fetched
        .isrcs
        .iter()
        .map(|value| normalized_isrc(value))
        .collect();
    if !left.is_empty() && !right.is_empty() && left != right {
        issues.push(format!(
            "Recording {} ISRCs differ between lookups",
            embedded.id
        ));
    }
    issues
}

fn validation_without_release(
    album: &LocalAlbum,
    state: &'static str,
    message: String,
) -> ValidationResult {
    ValidationResult {
        state,
        evidence: vec![message],
        core_metadata: json!({}),
        tracks: album
            .tracks
            .iter()
            .map(|track| ValidatedTrack {
                track_id: track.id,
                release_track_mbid: None,
                recording_mbid: None,
                state,
                evidence: vec!["No exact Release has been confirmed".into()],
                core_metadata: json!({}),
            })
            .collect(),
    }
}

fn run_state_for_verification(state: &str) -> &str {
    match state {
        "confirmed" => "succeeded",
        "rejected" => "rejected",
        "conflict" => "conflict",
        _ => "failed",
    }
}

fn fetch_failure(error: FetchFailure) -> MusicBrainzError {
    match error {
        FetchFailure::Invalid(message) => MusicBrainzError::Invalid(message),
        FetchFailure::Redirect(response) => MusicBrainzError::Conflict(format!(
            "Entity redirects to {}; explicit exact-entity review is required",
            response.final_url
        )),
        FetchFailure::NotFound(response) => MusicBrainzError::NotFound(format!(
            "Exact entity was not found at {}",
            response.source_url
        )),
        FetchFailure::Transient {
            message,
            retry_after,
        } => MusicBrainzError::Transient {
            message,
            retry_after,
        },
        FetchFailure::Internal(error) => MusicBrainzError::Internal(error),
    }
}

impl MusicBrainzService {
    async fn start_run(
        &self,
        album_id: i64,
        user_id: i64,
        kind: &str,
        release_mbid: Option<&str>,
    ) -> MbResult<i64> {
        let exists =
            sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM albums WHERE id = ?)")
                .bind(album_id)
                .fetch_one(self.pool())
                .await?;
        if exists == 0 {
            return Err(MusicBrainzError::NotFound("Album not found".into()));
        }
        Ok(sqlx::query(
            "INSERT INTO musicbrainz_verification_runs \
            (album_id, user_id, request_kind, release_mbid, state, started_at) \
            VALUES (?, ?, ?, ?, 'running', ?)",
        )
        .bind(album_id)
        .bind(user_id)
        .bind(kind)
        .bind(release_mbid)
        .bind(format_timestamp(self.now()))
        .execute(self.pool())
        .await?
        .last_insert_rowid())
    }

    async fn finish_run(
        &self,
        run_id: i64,
        state: &str,
        error: Option<&str>,
        retry: Option<Duration>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE musicbrainz_verification_runs SET state = ?, finished_at = ?, \
            error = ?, retry_after_seconds = ? WHERE id = ?",
        )
        .bind(state)
        .bind(format_timestamp(self.now()))
        .bind(error)
        .bind(retry.map(|duration| retry_delay_seconds(duration) as i64))
        .bind(run_id)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    async fn record_error(&self, run_id: i64, error: &MusicBrainzError) {
        let (state, message, retry) = match error {
            MusicBrainzError::Transient {
                message,
                retry_after,
            } => ("retryable_error", message.clone(), Some(*retry_after)),
            MusicBrainzError::Invalid(message) => ("failed", message.clone(), None),
            MusicBrainzError::Conflict(message) => ("conflict", message.clone(), None),
            MusicBrainzError::NotFound(message) => ("rejected", message.clone(), None),
            MusicBrainzError::Internal(error) => ("failed", error.to_string(), None),
        };
        if let Err(finish_error) = self.finish_run(run_id, state, Some(&message), retry).await {
            tracing::error!(%finish_error, "failed to record MusicBrainz run error");
        }
    }

    pub async fn verify(
        &self,
        album_id: i64,
        user_id: i64,
        release_mbid: Option<&str>,
        refresh: bool,
    ) -> MbResult<VerificationView> {
        let _guard = self.inner.run_lock.lock().await;
        let kind = if refresh { "refresh" } else { "verify" };
        let run_id = self
            .start_run(album_id, user_id, kind, release_mbid)
            .await?;
        let result = self
            .verify_inner(album_id, user_id, release_mbid, refresh)
            .await;
        match &result {
            Ok(verification) => {
                self.finish_run(
                    run_id,
                    run_state_for_verification(&verification.state),
                    None,
                    None,
                )
                .await?
            }
            Err(error) => self.record_error(run_id, error).await,
        }
        result
    }

    pub async fn confirm(
        &self,
        album_id: i64,
        user_id: i64,
        release_mbid: &str,
    ) -> MbResult<VerificationView> {
        let _guard = self.inner.run_lock.lock().await;
        validate_mbid(release_mbid).map_err(MusicBrainzError::Invalid)?;
        let release_mbid = release_mbid.to_ascii_lowercase();
        // Confirmation is valid only for a candidate belonging to this Album.
        // Posting an arbitrary MBID never initiates a lookup.
        let membership = sqlx::query_scalar::<_, i64>(
            "SELECT EXISTS(SELECT 1 FROM musicbrainz_release_candidates \
             WHERE album_id = ? AND release_mbid = ?)",
        )
        .bind(album_id)
        .bind(&release_mbid)
        .fetch_one(self.pool())
        .await?;
        if membership == 0 {
            return Err(MusicBrainzError::NotFound(
                "Release candidate not found for this Album".into(),
            ));
        }
        let run_id = self
            .start_run(album_id, user_id, "confirm", Some(&release_mbid))
            .await?;
        let result = self
            .verify_inner(album_id, user_id, Some(&release_mbid), false)
            .await;
        match &result {
            Ok(verification) => {
                self.finish_run(
                    run_id,
                    run_state_for_verification(&verification.state),
                    None,
                    None,
                )
                .await?
            }
            Err(error) => self.record_error(run_id, error).await,
        }
        result
    }

    async fn verify_inner(
        &self,
        album_id: i64,
        user_id: i64,
        release_mbid: Option<&str>,
        refresh: bool,
    ) -> MbResult<VerificationView> {
        let album = self
            .load_album(album_id, false)
            .await?
            .ok_or_else(|| MusicBrainzError::NotFound("Album not found".into()))?;
        let mut local_issues = declaration_conflicts(&album);
        local_issues.extend(self.identifier_import_issues(album_id).await?);
        if !local_issues.is_empty() {
            // Malformed or conflicting local evidence remains an offline conflict;
            // never discard it and fetch a sole valid-looking survivor instead.
            let result = validation_without_release(&album, "conflict", local_issues.join("; "));
            self.store_verification(album_id, user_id, release_mbid.unwrap_or(""), &result, None)
                .await?;
            return self.load_required_verification(album_id).await;
        }
        let declared = observation_values(&album.observations, IdentifierKind::Release);
        let existing = if release_mbid.is_none() && refresh {
            self.load_verification(album_id)
                .await?
                .map(|verification| verification.release_mbid)
                .filter(|mbid| !mbid.is_empty())
        } else {
            None
        };
        let selected = match release_mbid.or(existing.as_deref()) {
            Some(value) if !value.trim().is_empty() => value.trim().to_string(),
            Some(_) => {
                return Err(MusicBrainzError::Invalid(
                    "Release MBID must not be empty".into(),
                ));
            }
            None => match declared.as_slice() {
                [single] => single.clone(),
                [] => {
                    let result = validation_without_release(&album, "conflict",
                        "No Release MBID is declared. Search and explicitly confirm a candidate; never auto-pick the first result.".into());
                    self.store_verification(album_id, user_id, "", &result, None)
                        .await?;
                    return self.load_required_verification(album_id).await;
                }
                _ => {
                    let result = validation_without_release(
                        &album,
                        "conflict",
                        format!(
                            "Conflicting declared Release MBIDs: {}. Explicitly confirm one exact Release.",
                            declared.join(", ")
                        ),
                    );
                    self.store_verification(album_id, user_id, "", &result, None)
                        .await?;
                    return self.load_required_verification(album_id).await;
                }
            },
        };
        validate_mbid(&selected).map_err(MusicBrainzError::Invalid)?;
        let selected = selected.to_ascii_lowercase();
        let release_response = match self
            .fetch(
                album_id,
                user_id,
                EntityType::Release,
                &selected,
                RequestVariant::core(EntityType::Release),
                refresh,
            )
            .await
        {
            Ok(response) => response,
            Err(FetchFailure::Redirect(response)) => {
                let result = validation_without_release(
                    &album,
                    "conflict",
                    format!(
                        "Release {selected} redirects to {}; no redirect was followed automatically",
                        response.final_url
                    ),
                );
                self.store_verification(album_id, user_id, &selected, &result, Some(&response))
                    .await?;
                return self.load_required_verification(album_id).await;
            }
            Err(FetchFailure::NotFound(response)) => {
                let result = validation_without_release(
                    &album,
                    "rejected",
                    format!(
                        "Exact Release {selected} was definitively not found; negative cache expires after 24 hours"
                    ),
                );
                self.store_verification(album_id, user_id, &selected, &result, Some(&response))
                    .await?;
                return self.load_required_verification(album_id).await;
            }
            Err(error) => return Err(fetch_failure(error)),
        };
        let release = match serde_json::from_slice::<Release>(&release_response.body) {
            Ok(release) => release,
            Err(error) => {
                let result = validation_without_release(
                    &album,
                    "conflict",
                    format!("Could not parse core Release response: {error}"),
                );
                self.store_verification(
                    album_id,
                    user_id,
                    &selected,
                    &result,
                    Some(&release_response),
                )
                .await?;
                return self.load_required_verification(album_id).await;
            }
        };

        let mut entity_issues = release_evidence_issues(&release);
        let remote = remote_tracks(&release);
        let mut recording_ids: BTreeSet<String> = remote
            .iter()
            .map(|(_, track)| track.recording.id.to_ascii_lowercase())
            .filter(|id| validate_mbid(id).is_ok())
            .collect();
        recording_ids.extend(
            observation_values(&album.observations, IdentifierKind::Recording)
                .into_iter()
                .map(|value| value.to_ascii_lowercase())
                .filter(|id| validate_mbid(id).is_ok()),
        );
        let mut fetched_recordings: HashMap<String, Recording> = HashMap::new();
        for recording_id in recording_ids {
            match self
                .fetch(
                    album_id,
                    user_id,
                    EntityType::Recording,
                    &recording_id,
                    RequestVariant::core(EntityType::Recording),
                    refresh,
                )
                .await
            {
                Ok(response) => {
                    if response.redirected {
                        entity_issues.push(format!(
                            "Recording {recording_id} redirected to {}",
                            response.final_url
                        ));
                    }
                    match serde_json::from_slice::<Recording>(&response.body) {
                        Ok(recording) => {
                            if !recording.id.eq_ignore_ascii_case(&recording_id) {
                                entity_issues.push(format!("Recording entity mismatch: requested {recording_id}, received {}", recording.id));
                            }
                            entity_issues.extend(recording_evidence_issues(
                                &recording,
                                &format!("Fetched Recording {recording_id}"),
                            ));
                            // A Recording may appear on several Release Tracks. Every
                            // appearance must agree with the exact fetched entity.
                            for (_, embedded) in remote.iter().filter(|(_, track)| {
                                track.recording.id.eq_ignore_ascii_case(&recording_id)
                            }) {
                                entity_issues
                                    .extend(compare_recording(&embedded.recording, &recording));
                            }
                            fetched_recordings.insert(recording_id, recording);
                        }
                        Err(error) => entity_issues
                            .push(format!("Could not parse Recording {recording_id}: {error}")),
                    }
                }
                Err(FetchFailure::Redirect(response)) => entity_issues.push(format!(
                    "Recording redirect to {} requires review",
                    response.final_url
                )),
                Err(FetchFailure::NotFound(response)) => entity_issues.push(format!(
                    "Recording {recording_id} was not found at {}",
                    response.source_url
                )),
                Err(error) => return Err(fetch_failure(error)),
            }
        }

        let mut artist_ids: BTreeSet<String> =
            credit_ids(&release.artist_credit).into_iter().collect();
        for (_, track) in &remote {
            artist_ids.extend(credit_ids(&track.artist_credit));
            artist_ids.extend(credit_ids(&track.recording.artist_credit));
        }
        for recording in fetched_recordings.values() {
            artist_ids.extend(credit_ids(&recording.artist_credit));
        }
        artist_ids.retain(|id| validate_mbid(id).is_ok());
        for artist_id in artist_ids {
            match self
                .fetch(
                    album_id,
                    user_id,
                    EntityType::Artist,
                    &artist_id,
                    RequestVariant::core(EntityType::Artist),
                    refresh,
                )
                .await
            {
                Ok(response) => {
                    if response.redirected {
                        entity_issues.push(format!(
                            "Artist {artist_id} redirected to {}",
                            response.final_url
                        ));
                    }
                    match serde_json::from_slice::<ArtistSummary>(&response.body) {
                        Ok(artist) => {
                            if !artist.id.eq_ignore_ascii_case(&artist_id) {
                                entity_issues.push(format!(
                                    "Artist entity mismatch: requested {artist_id}, received {}",
                                    artist.id
                                ));
                            }
                            if artist.name.trim().is_empty() {
                                entity_issues
                                    .push(format!("Artist {artist_id} has an empty core name"));
                            }
                        }
                        Err(error) => entity_issues
                            .push(format!("Could not parse Artist {artist_id}: {error}")),
                    }
                }
                Err(FetchFailure::Redirect(response)) => entity_issues.push(format!(
                    "Artist redirect to {} requires review",
                    response.final_url
                )),
                Err(FetchFailure::NotFound(response)) => entity_issues.push(format!(
                    "Artist {artist_id} was not found at {}",
                    response.source_url
                )),
                Err(error) => return Err(fetch_failure(error)),
            }
        }

        let result = validate_exact_album(
            &album,
            &fetched_recordings,
            &release,
            &selected,
            release_response.redirected,
            &entity_issues,
        );
        self.store_verification(
            album_id,
            user_id,
            &selected,
            &result,
            Some(&release_response),
        )
        .await?;
        self.load_required_verification(album_id).await
    }

    async fn store_verification(
        &self,
        album_id: i64,
        user_id: i64,
        release_mbid: &str,
        result: &ValidationResult,
        source: Option<&CachedResponse>,
    ) -> Result<()> {
        let fetched_at = source
            .map(|response| response.fetched_at)
            .unwrap_or_else(|| self.now());
        let mut evidence = result.evidence.clone();
        if let Some(source) = source {
            evidence.push(format!(
                "Raw source: {} (version {})",
                source.source_url, source.key.version
            ));
            evidence.push(format!(
                "License: {} ({})",
                source.license_class, source.license_url
            ));
            evidence.push(format!("Raw modification: {}", source.modification));
        }
        evidence.push(format!("Matcher: {MATCHER_VERSION}"));
        evidence
            .push("Supplementary tags/genres/ratings/annotations: unused and undisplayed".into());
        let mut tx = crate::db::begin_immediate(self.pool()).await?;
        sqlx::query(
            "INSERT INTO musicbrainz_album_verifications \
            (album_id, user_id, release_mbid, state, evidence_json, source_url, fetched_at, \
             license_class, license_url, modification, redirected, updated_at) \
            VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
            ON CONFLICT(album_id) DO UPDATE SET user_id = excluded.user_id, \
              release_mbid = excluded.release_mbid, state = excluded.state, \
              evidence_json = excluded.evidence_json, source_url = excluded.source_url, \
              fetched_at = excluded.fetched_at, license_class = excluded.license_class, \
              license_url = excluded.license_url, modification = excluded.modification, \
              redirected = excluded.redirected, updated_at = excluded.updated_at",
        )
        .bind(album_id)
        .bind(user_id)
        .bind(release_mbid)
        .bind(result.state)
        .bind(serde_json::to_string(
            &json!({"messages": evidence, "core": &result.core_metadata}),
        )?)
        .bind(
            source
                .map(|response| response.source_url.as_str())
                .unwrap_or(""),
        )
        .bind(format_timestamp(fetched_at))
        .bind(
            source
                .map(|response| response.license_class.as_str())
                .unwrap_or(CORE_LICENSE_CLASS),
        )
        .bind(
            source
                .map(|response| response.license_url.as_str())
                .unwrap_or(CORE_LICENSE_URL),
        )
        .bind(DERIVED_MODIFICATION)
        .bind(source.map(|response| response.redirected).unwrap_or(false))
        .bind(format_timestamp(self.now()))
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM musicbrainz_track_verifications WHERE album_id = ?")
            .bind(album_id)
            .execute(&mut *tx)
            .await?;
        for track in &result.tracks {
            sqlx::query("INSERT INTO musicbrainz_track_verifications \
                (album_id, track_id, release_track_mbid, recording_mbid, state, evidence_json, updated_at) \
                VALUES (?, ?, ?, ?, ?, ?, ?)")
                .bind(album_id).bind(track.track_id).bind(&track.release_track_mbid)
                .bind(&track.recording_mbid).bind(track.state)
                .bind(serde_json::to_string(&json!({
                    "messages": &track.evidence, "core": &track.core_metadata }))?)
                .bind(format_timestamp(self.now())).execute(&mut *tx).await?;
        }
        if !release_mbid.is_empty() {
            // At most one candidate may be confirmed for an Album. Demote the
            // previous selection in the same transaction as the new snapshot.
            sqlx::query(
                "UPDATE musicbrainz_release_candidates SET state = 'candidate', updated_at = ? \
                WHERE album_id = ? AND release_mbid <> ? AND state = 'confirmed'",
            )
            .bind(format_timestamp(self.now()))
            .bind(album_id)
            .bind(release_mbid)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE musicbrainz_release_candidates SET state = ?, updated_at = ? \
                WHERE album_id = ? AND release_mbid = ?",
            )
            .bind(result.state)
            .bind(format_timestamp(self.now()))
            .bind(album_id)
            .bind(release_mbid)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

impl MusicBrainzService {
    pub async fn candidates(&self, album_id: i64) -> MbResult<Vec<CandidateView>> {
        let rows = sqlx::query_as::<_, (String, i64, String, String, String, String, String)>(
            "SELECT release_mbid, position, state, title, artist_names, source_url, fetched_at \
             FROM musicbrainz_release_candidates WHERE album_id = ? ORDER BY position, release_mbid")
            .bind(album_id).fetch_all(self.pool()).await?;
        Ok(rows
            .into_iter()
            .map(
                |(release_mbid, position, state, title, artist_names, source_url, fetched_at)| {
                    CandidateView {
                        release_mbid,
                        position,
                        state,
                        title,
                        artist_names,
                        source_url,
                        fetched_at,
                    }
                },
            )
            .collect())
    }

    /// Name search creates candidates only; confirmation is a separate action.
    pub async fn search(
        &self,
        album_id: i64,
        user_id: i64,
        query: &str,
        refresh: bool,
    ) -> MbResult<Vec<CandidateView>> {
        let _guard = self.inner.run_lock.lock().await;
        let query = query.trim();
        if query.is_empty() || query.len() > 500 {
            return Err(MusicBrainzError::Invalid(
                "Search query must contain 1–500 characters".into(),
            ));
        }
        let run_id = self.start_run(album_id, user_id, "search", None).await?;
        let result = self.search_inner(album_id, user_id, query, refresh).await;
        match &result {
            Ok(_) => self.finish_run(run_id, "succeeded", None, None).await?,
            Err(error) => self.record_error(run_id, error).await,
        }
        result
    }

    async fn search_inner(
        &self,
        album_id: i64,
        user_id: i64,
        query: &str,
        refresh: bool,
    ) -> MbResult<Vec<CandidateView>> {
        let response = match self
            .fetch(
                album_id,
                user_id,
                EntityType::ReleaseSearch,
                "",
                RequestVariant::search(query),
                refresh,
            )
            .await
        {
            Ok(response) => response,
            Err(FetchFailure::NotFound(_)) => return Ok(Vec::new()),
            Err(error) => return Err(fetch_failure(error)),
        };
        let parsed: SearchResponse = serde_json::from_slice(&response.body)
            .context("failed to parse MusicBrainz Release search response")?;
        let mut tx = crate::db::begin_immediate(self.pool()).await?;
        sqlx::query(
            "DELETE FROM musicbrainz_release_candidates WHERE album_id = ? AND state = 'candidate'",
        )
        .bind(album_id)
        .execute(&mut *tx)
        .await?;
        for (index, candidate) in parsed.releases.iter().enumerate() {
            validate_mbid(&candidate.id).map_err(MusicBrainzError::Invalid)?;
            let evidence = json!({"matcher": "candidate-generation-v1", "auto_selected": false,
                "confirmation_required": true, "query": query});
            sqlx::query("INSERT INTO musicbrainz_release_candidates \
                (album_id, release_mbid, position, state, title, artist_names, evidence_json, \
                 source_url, fetched_at, updated_at) VALUES (?, ?, ?, 'candidate', ?, ?, ?, ?, ?, ?) \
                ON CONFLICT(album_id, release_mbid) DO UPDATE SET position = excluded.position, \
                  title = excluded.title, artist_names = excluded.artist_names, \
                  evidence_json = excluded.evidence_json, source_url = excluded.source_url, \
                  fetched_at = excluded.fetched_at, updated_at = excluded.updated_at")
                .bind(album_id).bind(candidate.id.to_ascii_lowercase()).bind(index as i64 + 1)
                .bind(&candidate.title).bind(credit_display(&candidate.artist_credit))
                .bind(evidence.to_string()).bind(&response.source_url)
                .bind(format_timestamp(response.fetched_at)).bind(format_timestamp(self.now()))
                .execute(&mut *tx).await?;
        }
        tx.commit().await?;
        self.candidates(album_id).await
    }

    pub async fn reject_candidate(
        &self,
        album_id: i64,
        user_id: i64,
        release_mbid: &str,
    ) -> MbResult<()> {
        let _guard = self.inner.run_lock.lock().await;
        validate_mbid(release_mbid).map_err(MusicBrainzError::Invalid)?;
        let release_mbid = release_mbid.to_ascii_lowercase();
        let mut tx = crate::db::begin_immediate(self.pool()).await?;
        let updated = sqlx::query(
            "UPDATE musicbrainz_release_candidates \
            SET state = 'rejected', updated_at = ? WHERE album_id = ? AND release_mbid = ?",
        )
        .bind(format_timestamp(self.now()))
        .bind(album_id)
        .bind(&release_mbid)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() == 0 {
            return Err(MusicBrainzError::NotFound(
                "Release candidate not found".into(),
            ));
        }
        let current = sqlx::query_scalar::<_, String>(
            "SELECT release_mbid FROM musicbrainz_album_verifications WHERE album_id = ?",
        )
        .bind(album_id)
        .fetch_optional(&mut *tx)
        .await?;
        // Rejecting an unselected candidate must not overwrite another Release's
        // confirmed snapshot. Only the current MBID changes Album-level state.
        if current.as_deref() == Some(release_mbid.as_str()) {
            sqlx::query("UPDATE musicbrainz_album_verifications SET user_id = ?, state = 'rejected', \
                evidence_json = ?, modification = ?, redirected = 0, updated_at = ? WHERE album_id = ?")
                .bind(user_id).bind(serde_json::to_string(&vec![
                    "User explicitly rejected the current Release candidate".to_string()])?)
                .bind(DERIVED_MODIFICATION).bind(format_timestamp(self.now())).bind(album_id)
                .execute(&mut *tx).await?;
            sqlx::query("DELETE FROM musicbrainz_track_verifications WHERE album_id = ?")
                .bind(album_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Supplementary bodies are cached but never parsed into product data.
    pub async fn cache_supplementary(
        &self,
        album_id: i64,
        user_id: i64,
        entity: SupplementaryEntity,
        mbid: &str,
        refresh: bool,
    ) -> MbResult<SupplementaryAttribution> {
        let _guard = self.inner.run_lock.lock().await;
        let run_id = self
            .start_run(album_id, user_id, "supplementary", Some(mbid))
            .await?;
        let result = self
            .cache_supplementary_inner(album_id, user_id, entity, mbid, refresh)
            .await;
        match &result {
            Ok(_) => self.finish_run(run_id, "succeeded", None, None).await?,
            Err(error) => self.record_error(run_id, error).await,
        }
        result
    }

    async fn cache_supplementary_inner(
        &self,
        album_id: i64,
        user_id: i64,
        entity: SupplementaryEntity,
        mbid: &str,
        refresh: bool,
    ) -> MbResult<SupplementaryAttribution> {
        let entity_type = entity.entity_type();
        let response = self
            .fetch(
                album_id,
                user_id,
                entity_type,
                mbid,
                RequestVariant::supplementary(entity),
                refresh,
            )
            .await
            .map_err(fetch_failure)?;
        Ok(SupplementaryAttribution {
            entity_type: entity_type.as_str().into(),
            mbid: response.key.mbid,
            request_variant: response.key.request_variant,
            version: response.key.version,
            source_url: response.source_url,
            fetched_at: format_timestamp(response.fetched_at),
            license_class: response.license_class,
            license_url: response.license_url,
            modification: response.modification,
            product_use: "unused-and-undisplayed",
        })
    }

    pub async fn attributions(&self, album_id: i64) -> MbResult<Vec<AttributionView>> {
        let rows = sqlx::query_as::<_, (String, String, String, i64, String, String, String,
                String, String, i64, String, String)>(
            "SELECT r.entity_type, r.mbid, r.request_variant, r.version, r.source_url, r.final_url, \
                    r.fetched_at, r.license_class, r.license_url, r.redirected, r.modification, r.response_kind \
             FROM musicbrainz_raw_responses r JOIN musicbrainz_album_raw_responses ar \
               ON ar.provider = r.provider AND ar.entity_type = r.entity_type AND ar.mbid = r.mbid \
              AND ar.request_variant = r.request_variant AND ar.version = r.version \
             WHERE ar.album_id = ? ORDER BY r.entity_type, r.mbid, r.request_variant, r.version")
            .bind(album_id).fetch_all(self.pool()).await?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    entity_type,
                    mbid,
                    request_variant,
                    version,
                    source_url,
                    final_url,
                    fetched_at,
                    license_class,
                    license_url,
                    redirected,
                    modification,
                    response_kind,
                )| {
                    AttributionView {
                        entity_type,
                        mbid,
                        request_variant,
                        version,
                        source_url,
                        final_url,
                        fetched_at,
                        license_class,
                        license_url,
                        redirected: redirected != 0,
                        modification,
                        response_kind,
                    }
                },
            )
            .collect())
    }

    pub async fn purge(&self, album_id: i64) -> MbResult<()> {
        let _guard = self.inner.run_lock.lock().await;
        if self.load_album(album_id, true).await?.is_none() {
            return Err(MusicBrainzError::NotFound("Album not found".into()));
        }
        let mut tx = crate::db::begin_immediate(self.pool()).await?;
        for table in [
            "musicbrainz_album_verifications",
            "musicbrainz_track_verifications",
            "musicbrainz_release_candidates",
            "musicbrainz_album_raw_responses",
        ] {
            sqlx::query(&format!("DELETE FROM {table} WHERE album_id = ?"))
                .bind(album_id)
                .execute(&mut *tx)
                .await?;
        }
        // Only orphaned versions are deleted. Another Album's exact version and
        // provenance remain untouched by this Album's purge.
        sqlx::query(
            "DELETE FROM musicbrainz_raw_responses WHERE NOT EXISTS ( \
            SELECT 1 FROM musicbrainz_album_raw_responses ar \
            WHERE ar.provider = musicbrainz_raw_responses.provider \
              AND ar.entity_type = musicbrainz_raw_responses.entity_type \
              AND ar.mbid = musicbrainz_raw_responses.mbid \
              AND ar.request_variant = musicbrainz_raw_responses.request_variant \
              AND ar.version = musicbrainz_raw_responses.version)",
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_honors_seconds_and_http_dates() {
        let now = DateTime::parse_from_rfc3339("2026-12-26T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let mut response = TransportResponse::json(503, "{}", "https://musicbrainz.test");
        response.headers.push(("Retry-After".into(), "7".into()));
        assert_eq!(retry_after(&response, now), Duration::from_secs(7));
        response.headers[0].1 = "Sat, 26 Dec 2026 12:00:02 GMT".into();
        assert_eq!(retry_after(&response, now), Duration::from_secs(2));
        response.headers[0].1 = "Saturday, 26-Dec-26 12:00:02 GMT".into();
        assert_eq!(
            retry_after(&response, now),
            Duration::from_secs(2),
            "RFC 850"
        );
        response.headers[0].1 = "Thursday, 26-Dec-75 12:00:02 GMT".into();
        let future = parse_http_date("Thursday, 26-Dec-75 12:00:02 GMT", now).unwrap();
        assert_eq!(future.year(), 2075);
        assert_eq!(
            retry_after(&response, now),
            (future - now).to_std().unwrap()
        );
        response.headers[0].1 = "Friday, 26-Dec-75 12:00:02 GMT".into();
        let past = parse_http_date("Friday, 26-Dec-75 12:00:02 GMT", now).unwrap();
        assert_eq!(past.year(), 1975);
        assert_eq!(
            retry_after(&response, now),
            Duration::ZERO,
            "valid past RFC 850 dates are not expired by a symmetric cutoff"
        );
        response.headers[0].1 = "Friday, 26-Dec-25 12:00:02 GMT".into();
        assert_eq!(
            retry_after(&response, now),
            Duration::ZERO,
            "valid past dates retry immediately"
        );
        response.headers[0].1 = "Thursday, 26-Dec-25 12:00:02 GMT".into();
        assert_eq!(
            retry_after(&response, now),
            Duration::from_secs(1),
            "weekday mismatch is rejected"
        );
        response.headers[0].1 = "Saturday, 26-Dec-76 12:00:00 GMT".into();
        let boundary = parse_http_date("Saturday, 26-Dec-76 12:00:00 GMT", now).unwrap();
        assert_eq!(boundary.year(), 2076);
        assert_eq!(
            retry_after(&response, now),
            (boundary - now).to_std().unwrap()
        );
        response.headers[0].1 = "Saturday, 26-Dec-76 12:00:02 GMT".into();
        assert_eq!(
            retry_after(&response, now),
            Duration::from_secs(1),
            "two seconds beyond the moving cutoff is rejected"
        );
        response.headers[0].1 = "Sat Dec 26 12:00:02 2026".into();
        assert_eq!(
            retry_after(&response, now),
            Duration::from_secs(2),
            "asctime"
        );
        assert_eq!(retry_delay_seconds(Duration::from_millis(1900)), 2);
        assert_eq!(retry_delay_seconds(Duration::ZERO), 1);
    }

    #[test]
    fn partial_response_license_follows_request_variant() {
        let key = |entity_type: &str| CacheKey {
            provider: PROVIDER.into(),
            entity_type: entity_type.into(),
            mbid: "11111111-1111-4111-8111-111111111111".into(),
            request_variant: "test".into(),
            version: 1,
        };
        let error = Some(TransportError {
            message: "partial",
            response_started: true,
        });
        let core = RequestVariant::core(EntityType::Release).license_for_response(
            &key(EntityType::Release.as_str()),
            b"{}",
            error,
        );
        assert_eq!(core.class, CORE_LICENSE_CLASS);
        assert_eq!(core.url, CORE_LICENSE_URL);
        assert!(core.modification.contains("response began"));

        let search = RequestVariant::search("Album").license_for_response(
            &key(EntityType::ReleaseSearch.as_str()),
            b"{}",
            error,
        );
        assert_eq!(search.class, SUPPLEMENTARY_LICENSE_CLASS);
        assert_eq!(search.url, SUPPLEMENTARY_LICENSE_URL);
    }

    #[test]
    fn production_contract_is_one_call_per_second() {
        assert_eq!(MIN_REQUEST_INTERVAL, Duration::from_secs(1));
        assert!(USER_AGENT.starts_with("MyBuddyMatt/"));
        assert!(USER_AGENT.ends_with("(https://github.com/LoomyBunny/my-buddy-matt)"));
    }

    fn artist_observation(namespace: &str, order: i64, value: &str) -> ObservationRow {
        ObservationRow {
            media_file_id: 1,
            track_id: 1,
            value_order: order,
            tag_format: namespace.into(),
            namespace: namespace.into(),
            key: "MUSICBRAINZ_ARTISTID".into(),
            value: value.into(),
            value_hex: String::new(),
            identifier_kind: "artist".into(),
            is_valid: true,
            validation_error: None,
            file_size: 1,
            modified_ns: 1,
            content_sha256: "hash".into(),
            scanned_at: "2026-12-26T12:00:00.000Z".into(),
            identifier_version: 1,
        }
    }

    #[test]
    fn artist_sequences_are_independent_per_namespace() {
        const A: &str = "44444444-4444-4444-8444-444444444444";
        const B: &str = "55555555-5555-4555-8555-555555555555";
        let observations = vec![
            artist_observation("ID3v2", 0, A),
            artist_observation("ID3v2", 1, B),
            artist_observation("VorbisComments", 0, A),
            artist_observation("VorbisComments", 1, B),
        ];
        let sequences = ordered_sequences(&observations, IdentifierKind::Artist);
        assert_eq!(sequences.len(), 2);
        assert!(sequences.iter().all(|sequence| sequence.len() == 2));
        let track = LocalTrack {
            id: 1,
            title: "Song".into(),
            normalized_identity_key: Some("identity".into()),
            disc_number: Some(1),
            track_number: Some(1),
            duration_ms: 1000,
            artist_names: vec![A.into(), B.into()],
            observations: observations.clone(),
        };
        assert!(track_declaration_conflicts(&track).is_empty());
        let mut reordered = observations;
        reordered[2].value = B.into();
        reordered[3].value = A.into();
        let conflicting = LocalTrack {
            observations: reordered,
            ..track
        };
        assert!(!track_declaration_conflicts(&conflicting).is_empty());
    }
}
