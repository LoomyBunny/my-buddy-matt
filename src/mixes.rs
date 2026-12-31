use std::collections::{HashMap, HashSet};
use std::fmt::{Display, Formatter};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use chrono::{DateTime, Duration, Local, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Sqlite, SqliteConnection, SqlitePool, Transaction};

use crate::feedback::{self, FeedbackProfile, MAX_RANKING_INPUT_ATTEMPTS};
use crate::library::normalize_component;
use crate::metadata_coverage::corrections::{self, CORRECTED_METADATA_POLICY_VERSION};

const DEFAULT_MIX_SIZE: usize = 25;
const MEAN_EMBEDDING_DIMENSIONS: usize = 1280;
const MEAN_EMBEDDING_BYTES: usize = MEAN_EMBEDDING_DIMENSIONS * std::mem::size_of::<f32>();

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum MixKind {
    Popular30,
    Popular90,
    DeepCuts,
    Discovery,
}

impl MixKind {
    pub const ALL: [MixKind; 4] = [
        MixKind::Popular30,
        MixKind::Popular90,
        MixKind::DeepCuts,
        MixKind::Discovery,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Popular30 => "popular_30",
            Self::Popular90 => "popular_90",
            Self::DeepCuts => "deep_cuts",
            Self::Discovery => "discovery",
        }
    }

    /// Stable HTML anchor shared by collection links and playback deep links.
    pub fn anchor_id(self) -> String {
        format!("mix-candidate-{}", self.as_str())
    }

    #[allow(clippy::should_implement_trait)] // Preserve the existing Option-returning public API.
    pub fn from_str(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Popular30 => "Popular · last 30 days",
            Self::Popular90 => "Popular · last 90 days",
            Self::DeepCuts => "Deep Cuts · unheard for 90+ days",
            Self::Discovery => "Discovery · no Full Listen yet",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Popular30 => "Tracks with a local Full Listen in the last 30 days.",
            Self::Popular90 => "Tracks with a local Full Listen in the last 90 days.",
            Self::DeepCuts => "Previously heard Tracks with no Full Listen in the last 90 days.",
            Self::Discovery => {
                "Available Tracks with no qualifying Full Listen yet; short starts and skips remain eligible."
            }
        }
    }

    pub fn eligibility(self) -> &'static str {
        match self {
            Self::Popular30 => "full_listen_count_30 > 0",
            Self::Popular90 => "full_listen_count_90 > 0",
            Self::DeepCuts => "full_listen_count_all > 0 AND full_listen_count_90 = 0",
            Self::Discovery => "full_listen_count_all = 0",
        }
    }

    fn order(self) -> usize {
        match self {
            Self::Popular30 => 0,
            Self::Popular90 => 1,
            Self::DeepCuts => 2,
            Self::Discovery => 3,
        }
    }
}

fn weight_is_zero(value: &f64) -> bool {
    *value == 0.0
}

/// Interpretable summary-feature sub-signal weights. All default to 0.0 so
/// the feature is fully opt-in. The overall `MixWeights::summary` gates
/// whether any summary data is loaded; these control the mix within it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SummaryWeights {
    #[serde(default, skip_serializing_if = "weight_is_zero")]
    pub mfcc: f64,
    #[serde(default, skip_serializing_if = "weight_is_zero")]
    pub chroma: f64,
    #[serde(default, skip_serializing_if = "weight_is_zero")]
    pub spectral: f64,
    #[serde(default, skip_serializing_if = "weight_is_zero")]
    pub rhythm: f64,
}

impl Default for SummaryWeights {
    fn default() -> Self {
        Self {
            mfcc: 0.25,
            chroma: 0.25,
            spectral: 0.25,
            rhythm: 0.25,
        }
    }
}

impl SummaryWeights {
    pub fn from_env() -> Self {
        let defaults = Self::default();
        Self {
            mfcc: env_weight("MIX_SUMMARY_MFCC_WEIGHT", defaults.mfcc),
            chroma: env_weight("MIX_SUMMARY_CHROMA_WEIGHT", defaults.chroma),
            spectral: env_weight("MIX_SUMMARY_SPECTRAL_WEIGHT", defaults.spectral),
            rhythm: env_weight("MIX_SUMMARY_RHYTHM_WEIGHT", defaults.rhythm),
        }
    }

    fn total(&self) -> f64 {
        self.mfcc + self.chroma + self.spectral + self.rhythm
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MixWeights {
    pub genre: f64,
    pub history: f64,
    pub sonic: f64,
    #[serde(default, skip_serializing_if = "weight_is_zero")]
    pub embedding: f64,
    #[serde(default, skip_serializing_if = "weight_is_zero")]
    pub summary: f64,
    #[serde(default, skip_serializing_if = "SummaryWeights::is_default")]
    pub summary_weights: SummaryWeights,
    pub diversity: f64,
}

impl SummaryWeights {
    fn is_default(&self) -> bool {
        self.mfcc == 0.25 && self.chroma == 0.25 && self.spectral == 0.25 && self.rhythm == 0.25
    }
}

impl Default for MixWeights {
    fn default() -> Self {
        Self {
            genre: 0.45,
            history: 0.35,
            sonic: 0.15,
            embedding: 0.0,
            summary: 0.0,
            summary_weights: SummaryWeights::default(),
            diversity: 0.05,
        }
    }
}

impl MixWeights {
    pub fn from_env() -> Self {
        let defaults = Self::default();
        Self {
            genre: env_weight("MIX_GENRE_WEIGHT", defaults.genre),
            history: env_weight("MIX_HISTORY_WEIGHT", defaults.history),
            sonic: env_weight("MIX_SONIC_WEIGHT", defaults.sonic),
            embedding: env_weight("MIX_EMBEDDING_WEIGHT", defaults.embedding),
            summary: env_weight("MIX_SUMMARY_WEIGHT", defaults.summary),
            summary_weights: SummaryWeights::from_env(),
            diversity: env_weight("MIX_DIVERSITY_WEIGHT", defaults.diversity),
        }
    }
}

fn env_weight(name: &str, default: f64) -> f64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
        .unwrap_or(default)
}

fn mix_size() -> usize {
    std::env::var("MIX_SIZE")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_MIX_SIZE)
}

/// Parsed MusicExtractor summary features used for interpretable similarity.
/// All fields are optional; missing data receives a neutral score.
#[derive(Clone, Debug, Default)]
pub(crate) struct SummaryFeatures {
    pub mfcc_mean: Option<Vec<f64>>,
    pub hpcp_mean: Option<Vec<f64>>,
    pub spectral_centroid_mean: Option<f64>,
    pub spectral_rolloff_mean: Option<f64>,
    pub bpm: Option<f64>,
    pub danceability: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct MixTrack {
    pub id: i64,
    pub title: String,
    pub artist_names: String,
    pub album_id: i64,
    pub album_title: String,
    pub duration_ms: i64,
    pub duration_display: String,
    pub genres_display: String,
    pub bpm_display: String,
    pub key_display: String,
    pub energy_display: String,
    pub lufs_display: String,
    pub score: f64,
    pub score_display: String,
    pub track_url: String,
    pub(crate) artist_ids: Vec<i64>,
    pub(crate) genres: Vec<String>,
    pub(crate) genre_scores: HashMap<String, f64>,
    pub(crate) bpm: Option<f64>,
    pub(crate) musical_key: Option<String>,
    pub(crate) energy: Option<f64>,
    pub(crate) lufs: Option<f64>,
    pub(crate) mean_embedding: Option<Vec<f32>>,
    pub(crate) embedding_model_sha256: Option<String>,
    pub(crate) summary_features: SummaryFeatures,
    pub(crate) all_full_listens: i64,
    pub(crate) full_listens_30: i64,
    pub(crate) full_listens_90: i64,
    pub(crate) last_full_listen: Option<String>,
    pub(crate) base_score: f64,
}

impl MixTrack {
    /// Server-rendered artwork for the persistent player. Keeping this as a
    /// method avoids a second JavaScript placeholder implementation whose
    /// Unicode case conversion could drift from Rust.
    pub fn album_placeholder_svg(&self) -> String {
        crate::placeholder::Placeholder::from_name(&self.album_title).svg()
    }

    /// Primary credited Artist for server-rendered feedback controls. Saved
    /// Mixes intentionally return None because their immutable snapshots do
    /// not retain live Artist IDs; the feedback handler can resolve the source
    /// Track instead.
    pub fn primary_artist_id(&self) -> Option<i64> {
        self.artist_ids.first().copied()
    }
}

#[derive(Clone, Debug)]
pub struct MixCandidate {
    pub generation_key: String,
    pub kind: MixKind,
    pub kind_label: String,
    pub description: String,
    pub theme: String,
    pub day: String,
    pub tracks: Vec<MixTrack>,
    pub selection_inputs_json: String,
    pub weights_json: String,
    pub saved_mix_id: Option<i64>,
    pub saved_url: String,
}

#[derive(Clone, Debug)]
pub struct SavedMix {
    pub id: i64,
    pub generation_key: String,
    pub kind_label: String,
    pub theme: String,
    pub created_at: String,
    pub selection_inputs_json: String,
    pub weights_json: String,
    pub mix_play_count: i64,
    pub tracks: Vec<MixTrack>,
}

impl MixCandidate {
    pub fn anchor_id(&self) -> String {
        self.kind.anchor_id()
    }

    pub fn placeholder_svg(&self) -> String {
        crate::placeholder::Placeholder::from_name(&self.kind_label).svg()
    }

    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }

    pub fn first_track(&self) -> Option<&MixTrack> {
        self.tracks.first()
    }

    pub fn generation_json(&self) -> String {
        json!({ "generation_key": &self.generation_key }).to_string()
    }
}

impl SavedMix {
    pub fn track_count(&self) -> usize {
        self.tracks.len()
    }

    pub fn generation_json(&self) -> String {
        json!({ "generation_key": &self.generation_key }).to_string()
    }
}

#[derive(Debug)]
pub enum MixError {
    Invalid(String),
    NotFound(String),
    Internal(anyhow::Error),
}

impl Display for MixError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::NotFound(message) => formatter.write_str(message),
            Self::Internal(error) => write!(formatter, "{error:#}"),
        }
    }
}

impl std::error::Error for MixError {}

fn invalid(message: impl Into<String>) -> MixError {
    MixError::Invalid(message.into())
}

fn internal<E>(error: E, context: &'static str) -> MixError
where
    E: std::error::Error + Send + Sync + 'static,
{
    MixError::Internal(anyhow::Error::new(error).context(context))
}

fn internal_anyhow(error: anyhow::Error, context: &'static str) -> MixError {
    MixError::Internal(error.context(context))
}

const MAX_INPUT_ATTEMPTS: usize = MAX_RANKING_INPUT_ATTEMPTS;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScanGeneration {
    state: String,
    scanner_generation: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CorrectionCacheKey {
    fingerprint: String,
    policy_version: String,
    input_revision: i64,
    scan: ScanGeneration,
}

fn scan_retry_error(state: &str) -> MixError {
    MixError::Internal(anyhow::anyhow!(
        "Library scan or Up Next preparation is {state}; retry Mixes after they finish"
    ))
}

async fn load_scan_generation(pool: &SqlitePool) -> Result<ScanGeneration, MixError> {
    let (state, scanner_generation) = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT s.scan_state, r.scanner_generation \
         FROM up_next_state s \
         LEFT JOIN up_next_runs r ON r.id = s.current_run_id \
         WHERE s.id = 1",
    )
    .fetch_one(pool)
    .await
    .map_err(|error| internal(error, "failed to load Library scan generation"))?;
    Ok(ScanGeneration {
        state,
        scanner_generation,
    })
}

async fn load_scan_generation_tx(
    tx: &mut Transaction<'_, Sqlite>,
) -> Result<ScanGeneration, MixError> {
    let (state, scanner_generation) = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT s.scan_state, r.scanner_generation \
         FROM up_next_state s \
         LEFT JOIN up_next_runs r ON r.id = s.current_run_id \
         WHERE s.id = 1",
    )
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| internal(error, "failed to load Library scan generation for Mix save"))?;
    Ok(ScanGeneration {
        state,
        scanner_generation,
    })
}

fn ensure_scan_idle(scan: &ScanGeneration) -> Result<(), MixError> {
    if scan.state == "idle" {
        Ok(())
    } else {
        Err(scan_retry_error(&scan.state))
    }
}

fn inputs_changed() -> MixError {
    MixError::Internal(anyhow::anyhow!(
        "ranking inputs changed repeatedly; retry the request"
    ))
}

async fn ranking_revision(pool: &SqlitePool) -> Result<i64, MixError> {
    sqlx::query_scalar::<_, i64>("SELECT input_revision FROM up_next_state WHERE id = 1")
        .fetch_one(pool)
        .await
        .map_err(|error| internal(error, "failed to load ranking input revision"))
}

async fn ranking_revision_tx(tx: &mut Transaction<'_, Sqlite>) -> Result<i64, MixError> {
    sqlx::query_scalar::<_, i64>("SELECT input_revision FROM up_next_state WHERE id = 1")
        .fetch_one(&mut **tx)
        .await
        .map_err(|error| internal(error, "failed to load ranking input revision for Mix save"))
}

async fn load_correction_cache_key(
    pool: &SqlitePool,
    user_id: i64,
) -> Result<CorrectionCacheKey, MixError> {
    // Pair correction content, revision, and scan generation from one stable
    // interval. Give short scans and Up Next preparation a bounded chance to
    // finish; persistent non-idle ranking inputs still fail visibly instead of
    // serving stale candidates.
    let mut last_scan_error = None;
    for attempt in 0..MAX_INPUT_ATTEMPTS {
        let scan_before = load_scan_generation(pool).await?;
        if let Err(error) = ensure_scan_idle(&scan_before) {
            last_scan_error = Some(error);
            if attempt + 1 < MAX_INPUT_ATTEMPTS {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            continue;
        }
        let before = ranking_revision(pool).await?;
        let fingerprint = corrections::correction_fingerprint(pool, user_id)
            .await
            .map_err(|error| internal_anyhow(error, "failed to fingerprint corrected Metadata"))?;
        let after = ranking_revision(pool).await?;
        let scan_after = load_scan_generation(pool).await?;
        if let Err(error) = ensure_scan_idle(&scan_after) {
            last_scan_error = Some(error);
            if attempt + 1 < MAX_INPUT_ATTEMPTS {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            continue;
        }
        if before == after && scan_before == scan_after {
            return Ok(CorrectionCacheKey {
                fingerprint,
                policy_version: CORRECTED_METADATA_POLICY_VERSION.to_string(),
                input_revision: before,
                scan: scan_after,
            });
        }
    }
    Err(last_scan_error.unwrap_or_else(inputs_changed))
}

#[cfg(test)]
tokio::task_local! {
    static DAILY_GENERATION_HOOK: std::sync::Arc<dyn Fn() + Send + Sync>;
}

#[cfg(test)]
fn run_daily_generation_hook() {
    let _ = DAILY_GENERATION_HOOK.try_with(|hook| hook());
}

#[derive(Debug, Default)]
struct CacheInner {
    users: HashMap<i64, UserCache>,
}

#[derive(Debug)]
struct UserCache {
    day: String,
    genre_enabled: bool,
    weights_key: String,
    feedback_fingerprint: String,
    correction: CorrectionCacheKey,
    candidates: HashMap<String, MixCandidate>,
}

#[derive(Debug)]
pub struct MixCache {
    inner: Mutex<CacheInner>,
    generation_locks: Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>,
    next_id: AtomicU64,
}

impl MixCache {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(CacheInner::default()),
            generation_locks: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(0),
        }
    }

    async fn generation_guard(&self, user_id: i64) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self
            .generation_locks
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        locks
            .entry(user_id)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    // Revision and scan generation fence new work and unsaved saves; they do
    // not reshuffle an existing Daily page after Listens or a Library rescan.
    fn valid(
        &self,
        day: &str,
        user_id: i64,
        genre_enabled: bool,
        weights_key: &str,
        feedback_fingerprint: &str,
        correction: &CorrectionCacheKey,
    ) -> Option<Vec<MixCandidate>> {
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let cache = inner.users.get(&user_id)?;
        if cache.day != day
            || cache.genre_enabled != genre_enabled
            || cache.weights_key != weights_key
            || cache.feedback_fingerprint != feedback_fingerprint
            || cache.correction.fingerprint != correction.fingerprint
            || cache.correction.policy_version != correction.policy_version
            || cache.candidates.is_empty()
        {
            return None;
        }
        let mut candidates = cache.candidates.values().cloned().collect::<Vec<_>>();
        candidates.sort_by_key(|candidate| candidate.kind.order());
        Some(candidates)
    }

    #[allow(clippy::too_many_arguments)]
    fn replace(
        &self,
        day: String,
        user_id: i64,
        genre_enabled: bool,
        weights_key: String,
        feedback_fingerprint: String,
        correction: CorrectionCacheKey,
        candidates: &[MixCandidate],
    ) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        // An older generator must not overwrite a newer generation installed
        // by a concurrent request. The caller retries with the newer inputs.
        if inner
            .users
            .get(&user_id)
            .is_some_and(|cache| cache.correction.input_revision > correction.input_revision)
        {
            return false;
        }
        inner.users.insert(
            user_id,
            UserCache {
                day,
                genre_enabled,
                weights_key,
                feedback_fingerprint,
                correction,
                candidates: candidates
                    .iter()
                    .cloned()
                    .map(|candidate| (candidate.generation_key.clone(), candidate))
                    .collect(),
            },
        );
        true
    }

    fn get(
        &self,
        generation_key: &str,
        user_id: i64,
        feedback_fingerprint: &str,
        correction: &CorrectionCacheKey,
    ) -> Option<MixCandidate> {
        let inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        let cache = inner.users.get(&user_id)?;
        if cache.feedback_fingerprint != feedback_fingerprint || cache.correction != *correction {
            return None;
        }
        cache.candidates.get(generation_key).cloned()
    }

    pub(crate) fn invalidate_user(&self, user_id: i64) {
        self.inner
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .users
            .remove(&user_id);
    }

    fn invalidate_if_correction(&self, user_id: i64, correction: &CorrectionCacheKey) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if inner
            .users
            .get(&user_id)
            .is_some_and(|cache| cache.correction == *correction)
        {
            inner.users.remove(&user_id);
        }
    }

    pub(crate) fn mark_saved(&self, generation_key: &str, user_id: i64, mix_id: i64) {
        let mut inner = self.inner.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(candidate) = inner
            .users
            .get_mut(&user_id)
            .and_then(|cache| cache.candidates.get_mut(generation_key))
        {
            candidate.saved_mix_id = Some(mix_id);
            candidate.saved_url = format!("/mixes/{mix_id}");
        }
    }

    fn next_generation_key(
        &self,
        day: &str,
        kind: MixKind,
        correction: &CorrectionCacheKey,
    ) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let counter = self.next_id.fetch_add(1, Ordering::Relaxed);
        let scanner_prefix = correction
            .scan
            .scanner_generation
            .as_deref()
            .unwrap_or("")
            .chars()
            .take(16)
            .collect::<String>();
        format!(
            "{day}:{}:{nanos}:{counter}:{}:{}:{}:{}:{}",
            kind.as_str(),
            std::process::id(),
            correction.policy_version,
            correction.input_revision,
            correction.fingerprint,
            scanner_prefix
        )
    }
}

impl Default for MixCache {
    fn default() -> Self {
        Self::new()
    }
}

fn weights_cache_key(weights: &MixWeights) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}:{}:{}:{}:{}",
        weights.genre.to_bits(),
        weights.history.to_bits(),
        weights.sonic.to_bits(),
        weights.embedding.to_bits(),
        weights.summary.to_bits(),
        weights.summary_weights.mfcc.to_bits(),
        weights.summary_weights.chroma.to_bits(),
        weights.summary_weights.spectral.to_bits(),
        weights.summary_weights.rhythm.to_bits(),
        weights.diversity.to_bits()
    )
}

#[derive(Clone, Debug, sqlx::FromRow)]
struct CandidateRow {
    id: i64,
    title: String,
    duration_ms: i64,
    album_id: i64,
    album_title: String,
    album_artist_id: i64,
    album_artist_name: String,
    legacy_genre: Option<String>,
    bpm: Option<f64>,
    musical_key: Option<String>,
    energy: Option<f64>,
    lufs: Option<f64>,
    genre_scores_json: Option<String>,
    mean_embedding: Option<Vec<u8>>,
    embedding_model_sha256: Option<String>,
    music_extractor_summary_json: Option<String>,
    all_full_listens: i64,
    full_listens_30: i64,
    full_listens_90: i64,
    last_full_listen: Option<String>,
    saved_score: Option<f64>,
}

#[derive(Default, Clone)]
struct Relations {
    artist_names: Vec<String>,
    artist_ids: Vec<i64>,
    genres: Vec<String>,
}

#[derive(Clone)]
struct GenreProfile {
    theme: String,
    weights: HashMap<String, f64>,
}

#[derive(Clone)]
struct ScoredTrack {
    track: MixTrack,
    base: f64,
}

#[derive(Clone, Debug)]
pub struct DailyGenerationTime {
    pub day: String,
    pub now: DateTime<Utc>,
}

pub async fn daily_candidates(
    pool: &SqlitePool,
    cache: &MixCache,
    user_id: i64,
    weights: &MixWeights,
    genre_enabled: bool,
    refresh: bool,
) -> Result<Vec<MixCandidate>, MixError> {
    let generation = DailyGenerationTime {
        day: Local::now().date_naive().to_string(),
        now: Utc::now(),
    };
    daily_candidates_at(
        pool,
        cache,
        user_id,
        weights,
        genre_enabled,
        refresh,
        &generation,
    )
    .await
}

/// Evaluate one daily generation at an explicit day and timestamp so callers
/// can compare identical inputs without wall-clock drift between candidates.
pub async fn daily_candidates_at(
    pool: &SqlitePool,
    cache: &MixCache,
    user_id: i64,
    weights: &MixWeights,
    genre_enabled: bool,
    refresh: bool,
    generation: &DailyGenerationTime,
) -> Result<Vec<MixCandidate>, MixError> {
    let day = generation.day.as_str();
    let now = &generation.now;
    // Serialize generators per User so an older same-revision attempt cannot
    // overwrite a newer one. Other Users retain independent generation lanes.
    let generation_guard = cache.generation_guard(user_id).await;
    let _generation_guard = generation_guard.lock().await;
    let weights_key = weights_cache_key(weights);

    // A correction, Full Listen, feedback change, or Enrichment import advances
    // the same revision. Never install a generation whose inputs changed while
    // it was being built; a small deterministic bound prevents retry storms.
    for _ in 0..MAX_INPUT_ATTEMPTS {
        let before_revision = ranking_revision(pool).await?;
        let correction = load_correction_cache_key(pool, user_id).await?;
        if correction.input_revision != before_revision {
            continue;
        }
        let feedback = feedback::load_profile(pool, user_id)
            .await
            .map_err(|error| internal(error, "failed to load Mix feedback"))?;
        let feedback_fingerprint = feedback.fingerprint();

        if !refresh
            && let Some(candidates) = cache.valid(
                day,
                user_id,
                genre_enabled,
                &weights_key,
                &feedback_fingerprint,
                &correction,
            )
        {
            let final_correction = load_correction_cache_key(pool, user_id).await?;
            if final_correction == correction {
                return Ok(candidates);
            }
            continue;
        }

        let mut candidates = Vec::with_capacity(MixKind::ALL.len());
        for kind in MixKind::ALL {
            let candidate = generate_candidate(
                pool,
                cache,
                user_id,
                weights,
                genre_enabled,
                day,
                now,
                kind,
                &correction,
                &feedback,
            )
            .await?;
            candidates.push(candidate);
        }
        #[cfg(test)]
        run_daily_generation_hook();

        let final_correction = load_correction_cache_key(pool, user_id).await?;
        if final_correction != correction {
            continue;
        }
        if cache.replace(
            day.to_string(),
            user_id,
            genre_enabled,
            weights_key.clone(),
            feedback_fingerprint,
            correction.clone(),
            &candidates,
        ) {
            // Close the installation race as well: if an input commits between
            // the pre-install check and this post-install check, remove only
            // this generation and retry. A newer generator's entry is retained.
            let final_correction = load_correction_cache_key(pool, user_id).await?;
            if final_correction == correction {
                // Return this generation directly. Re-reading a shared cache
                // slot could turn a concurrent replacement into an empty page.
                return Ok(candidates);
            }
            cache.invalidate_if_correction(user_id, &correction);
        }
    }
    Err(inputs_changed())
}

#[allow(clippy::too_many_arguments)]
async fn generate_candidate(
    pool: &SqlitePool,
    cache: &MixCache,
    user_id: i64,
    weights: &MixWeights,
    genre_enabled: bool,
    day: &str,
    now: &DateTime<Utc>,
    kind: MixKind,
    correction: &CorrectionCacheKey,
    feedback: &FeedbackProfile,
) -> Result<MixCandidate, MixError> {
    let now = now.to_owned();
    let cutoff_30 = (now - Duration::days(30)).to_rfc3339_opts(SecondsFormat::Millis, true);
    let cutoff_90 = (now - Duration::days(90)).to_rfc3339_opts(SecondsFormat::Millis, true);

    // Load all available tracks, filter by eligibility in Rust so the
    // combined ranking score can influence pool membership.
    let all_rows = load_candidate_rows(
        pool,
        user_id,
        &cutoff_30,
        &cutoff_90,
        weights.embedding > 0.0,
        weights.summary > 0.0,
    )
    .await?;
    let eligible_rows = all_rows
        .into_iter()
        .filter(|row| is_eligible(row, kind))
        .collect::<Vec<_>>();
    let eligible_tracks = tracks_from_rows(pool, user_id, eligible_rows)
        .await?
        .into_iter()
        .filter(|track| feedback.allows(track.id, &track.artist_ids))
        .collect::<Vec<_>>();
    let candidate_pool_size = eligible_tracks.len();
    let profile = load_genre_profile(
        pool,
        user_id,
        kind,
        &cutoff_30,
        &cutoff_90,
        &eligible_tracks,
    )
    .await?;

    // Fill remaining slots with any available Tracks not already selected.
    // Positive feedback or opt-in embedding similarity ranks eligible and fill
    // Tracks together. With neither, preserve the original rank-then-fill path.
    let target_size = mix_size();
    let mut fill_tracks = Vec::new();
    if eligible_tracks.len() < target_size {
        let exclude_ids = eligible_tracks
            .iter()
            .map(|track| track.id)
            .collect::<Vec<_>>();
        let fill_count = target_size - eligible_tracks.len();
        let fill_rows = load_fill_rows(
            pool,
            user_id,
            &cutoff_30,
            &cutoff_90,
            &exclude_ids,
            fill_count,
            weights.embedding > 0.0,
            weights.summary > 0.0,
        )
        .await?;
        fill_tracks = tracks_from_rows(pool, user_id, fill_rows)
            .await?
            .into_iter()
            .filter(|track| feedback.allows(track.id, &track.artist_ids))
            .collect();
    }
    let tracks = if feedback.has_positive() || weights.embedding != 0.0 || weights.summary != 0.0 {
        let mut combined = eligible_tracks;
        combined.extend(fill_tracks);
        rank_tracks(
            combined,
            &profile,
            kind,
            weights,
            genre_enabled,
            now,
            feedback,
        )
    } else {
        let mut tracks = rank_tracks(
            eligible_tracks,
            &profile,
            kind,
            weights,
            genre_enabled,
            now,
            feedback,
        );
        tracks.extend(fill_tracks);
        tracks
    };

    let generation_key = cache.next_generation_key(day, kind, correction);
    let analyzer_versions = load_analyzer_versions(pool).await?;
    let mut selection_inputs = json!({
        "day": day,
        "kind": kind.as_str(),
        "theme": profile.theme,
        "eligibility": kind.eligibility(),
        "candidate_pool_size": candidate_pool_size,
        "genre_enabled": genre_enabled,
        "genre_profile": profile.weights,
        "weights": weights,
        "sonic": {
            "fields": ["bpm", "musical_key", "energy", "lufs"],
            "missing_value_policy": "neutral (0.5), never exclusionary",
            "ordering": "greedy adjacent transition score with Artist/Album penalties",
            "analyzer_versions": analyzer_versions,
        },
        "generated_at": now.to_rfc3339_opts(SecondsFormat::Millis, true),
        "corrected_metadata": {
            "policy_version": correction.policy_version.as_str(),
            "fingerprint": correction.fingerprint.as_str(),
            "input_revision": correction.input_revision,
            "scan_state": correction.scan.state.as_str(),
            "scanner_generation": correction.scan.scanner_generation.as_deref(),
        },
    });
    if weights.embedding != 0.0 {
        let embedding_models = load_embedding_models(pool).await?;
        selection_inputs["embedding"] = json!({
            "field": "mean_embedding",
            "dimensions": MEAN_EMBEDDING_DIMENSIONS,
            "similarity": "cosine scaled from [-1, 1] to [0, 1]",
            "missing_value_policy": "neutral (0.5), never exclusionary",
            "model_compatibility": "exact models.embedding.sha256 match; unknown or mismatched identities are neutral",
            "models": embedding_models,
        });
    }
    if weights.summary != 0.0 {
        selection_inputs["summary"] = json!({
            "field": "music_extractor_summary_json",
            "sub_signals": {
                "mfcc": "normalized Euclidean distance on lowlevel.mfcc.mean",
                "chroma": "cosine similarity on tonal.hpcp.mean scaled to [0, 1]",
                "spectral": "normalized difference on spectral_centroid/rolloff means",
                "rhythm": "BPM and danceability difference",
            },
            "sub_weights": {
                "mfcc": weights.summary_weights.mfcc,
                "chroma": weights.summary_weights.chroma,
                "spectral": weights.summary_weights.spectral,
                "rhythm": weights.summary_weights.rhythm,
            },
            "missing_value_policy": "neutral (0.5) per sub-signal, never exclusionary",
        });
    }
    if !feedback.is_empty() {
        selection_inputs["feedback"] = json!({
            "schema_version": feedback::FEEDBACK_SCHEMA_VERSION,
            "ranker_version": feedback::FEEDBACK_RANKER_VERSION,
            "fingerprint": feedback.fingerprint(),
            "direct_like_boost": feedback::DIRECT_LIKE_BOOST,
            "artist_boost_per_liked_track": feedback::ARTIST_LIKE_BOOST_PER_TRACK,
            "artist_boost_cap": feedback::ARTIST_LIKE_BOOST_CAP,
            "genre_boost_per_liked_track": feedback::GENRE_LIKE_BOOST_PER_TRACK,
            "genre_boost_cap": feedback::GENRE_LIKE_BOOST_CAP,
            "negative_track_ids": feedback.negative_track_ids,
            "excluded_artist_ids": feedback.excluded_artist_ids,
        });
    }
    let selection_inputs_json = serde_json::to_string(&selection_inputs)
        .map_err(|error| internal(error, "failed to serialize Mix selection inputs"))?;
    let weights_json = serde_json::to_string(weights)
        .map_err(|error| internal(error, "failed to serialize Mix weights"))?;

    Ok(MixCandidate {
        generation_key,
        kind,
        kind_label: kind.label().to_string(),
        description: kind.description().to_string(),
        theme: profile.theme,
        day: day.to_string(),
        tracks,
        selection_inputs_json,
        weights_json,
        saved_mix_id: None,
        saved_url: String::new(),
    })
}

/// Load all available Tracks with their play stats, without eligibility
/// filtering or LIMIT. Eligibility, ranking, pool truncation, and fill
/// behaviour are all applied in Rust so the combined score can influence
/// pool membership and genre-on/off comparisons see the same track pool.
async fn load_candidate_rows(
    pool: &SqlitePool,
    user_id: i64,
    cutoff_30: &str,
    cutoff_90: &str,
    include_embeddings: bool,
    include_summary: bool,
) -> Result<Vec<CandidateRow>, MixError> {
    let embedding_columns = if include_embeddings {
        "e.mean_embedding AS mean_embedding, json_extract(e.provenance_json, '$.models.embedding.sha256') AS embedding_model_sha256"
    } else {
        "NULL AS mean_embedding, NULL AS embedding_model_sha256"
    };
    let summary_column = if include_summary {
        "e.music_extractor_summary_json AS music_extractor_summary_json"
    } else {
        "NULL AS music_extractor_summary_json"
    };
    let sql = format!(
        "WITH play_stats AS (\
           SELECT track_id, \
             COUNT(*) AS all_full_listens, \
             SUM(CASE WHEN crossed_at >= ? THEN 1 ELSE 0 END) AS full_listens_30, \
             SUM(CASE WHEN crossed_at >= ? THEN 1 ELSE 0 END) AS full_listens_90, \
             MAX(crossed_at) AS last_full_listen \
           FROM track_full_listens \
           WHERE user_id = ? \
           GROUP BY track_id\
         ) \
         SELECT t.id, t.title, t.duration_ms, t.album_id, a.title AS album_title, \
           ar.id AS album_artist_id, ar.name AS album_artist_name, t.genre AS legacy_genre, \
           e.bpm, e.musical_key, e.energy, e.lufs, e.genre_scores_json, \
           {embedding_columns}, \
           {summary_column}, \
           COALESCE(ps.all_full_listens, 0) AS all_full_listens, \
           COALESCE(ps.full_listens_30, 0) AS full_listens_30, \
           COALESCE(ps.full_listens_90, 0) AS full_listens_90, \
           ps.last_full_listen, NULL AS saved_score \
         FROM tracks t \
         JOIN albums a ON a.id = t.album_id \
         JOIN artists ar ON ar.id = a.album_artist_id \
         JOIN media_files preferred ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id \
         LEFT JOIN play_stats ps ON ps.track_id = t.id \
         LEFT JOIN track_enrichment e ON e.track_id = t.id \
           AND e.source_media_file_id = t.preferred_media_file_id \
         ORDER BY t.id"
    );
    sqlx::query_as::<_, CandidateRow>(&sql)
        .bind(cutoff_30)
        .bind(cutoff_90)
        .bind(user_id)
        .fetch_all(pool)
        .await
        .map_err(|error| internal(error, "failed to load Mix candidates"))
}

/// Check whether a track meets the eligibility rule for a Mix kind.
/// Operates on the raw play-stat counts from CandidateRow.
fn is_eligible(row: &CandidateRow, kind: MixKind) -> bool {
    match kind {
        MixKind::Popular30 => row.full_listens_30 > 0,
        MixKind::Popular90 => row.full_listens_90 > 0,
        MixKind::DeepCuts => row.all_full_listens > 0 && row.full_listens_90 == 0,
        MixKind::Discovery => row.all_full_listens == 0,
    }
}

/// Load additional available tracks to fill a Mix when eligible tracks
/// don't cover MIX_SIZE. Excludes already-selected track IDs. Ordered
/// deterministically by track ID so genre-on/off comparisons are stable.
#[allow(clippy::too_many_arguments)]
async fn load_fill_rows(
    pool: &SqlitePool,
    user_id: i64,
    cutoff_30: &str,
    cutoff_90: &str,
    exclude_ids: &[i64],
    limit: usize,
    include_embeddings: bool,
    include_summary: bool,
) -> Result<Vec<CandidateRow>, MixError> {
    let embedding_columns = if include_embeddings {
        "e.mean_embedding AS mean_embedding, json_extract(e.provenance_json, '$.models.embedding.sha256') AS embedding_model_sha256"
    } else {
        "NULL AS mean_embedding, NULL AS embedding_model_sha256"
    };
    let summary_column = if include_summary {
        "e.music_extractor_summary_json AS music_extractor_summary_json"
    } else {
        "NULL AS music_extractor_summary_json"
    };
    if exclude_ids.is_empty() || limit == 0 {
        // No Track ID exclusions means every feedback-eligible Track can fill.
        let sql = format!(
            "WITH play_stats AS (\
           SELECT track_id, \
             COUNT(*) AS all_full_listens, \
             SUM(CASE WHEN crossed_at >= ? THEN 1 ELSE 0 END) AS full_listens_30, \
             SUM(CASE WHEN crossed_at >= ? THEN 1 ELSE 0 END) AS full_listens_90, \
             MAX(crossed_at) AS last_full_listen \
           FROM track_full_listens \
           WHERE user_id = ? \
           GROUP BY track_id\
         ) \
         SELECT t.id, t.title, t.duration_ms, t.album_id, a.title AS album_title, \
           ar.id AS album_artist_id, ar.name AS album_artist_name, t.genre AS legacy_genre, \
           e.bpm, e.musical_key, e.energy, e.lufs, e.genre_scores_json, \
           {embedding_columns}, \
           {summary_column}, \
           COALESCE(ps.all_full_listens, 0) AS all_full_listens, \
           COALESCE(ps.full_listens_30, 0) AS full_listens_30, \
           COALESCE(ps.full_listens_90, 0) AS full_listens_90, \
           ps.last_full_listen, NULL AS saved_score \
         FROM tracks t \
         JOIN albums a ON a.id = t.album_id \
         JOIN artists ar ON ar.id = a.album_artist_id \
         JOIN media_files preferred ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id \
         LEFT JOIN play_stats ps ON ps.track_id = t.id \
         LEFT JOIN track_enrichment e ON e.track_id = t.id \
           AND e.source_media_file_id = t.preferred_media_file_id \
         WHERE {} \
         ORDER BY t.id \
         LIMIT ?",
            feedback::ELIGIBLE_TRACK_SQL
        );
        return sqlx::query_as::<_, CandidateRow>(&sql)
            .bind(cutoff_30)
            .bind(cutoff_90)
            .bind(user_id)
            .bind(user_id)
            .bind(limit as i64)
            .fetch_all(pool)
            .await
            .map_err(|error| internal(error, "failed to load fill tracks"));
    }

    let placeholders = vec!["?"; exclude_ids.len()].join(",");
    let sql = format!(
        "WITH play_stats AS (\
           SELECT track_id, \
             COUNT(*) AS all_full_listens, \
             SUM(CASE WHEN crossed_at >= ? THEN 1 ELSE 0 END) AS full_listens_30, \
             SUM(CASE WHEN crossed_at >= ? THEN 1 ELSE 0 END) AS full_listens_90, \
             MAX(crossed_at) AS last_full_listen \
           FROM track_full_listens \
           WHERE user_id = ? \
           GROUP BY track_id\
         ) \
         SELECT t.id, t.title, t.duration_ms, t.album_id, a.title AS album_title, \
           ar.id AS album_artist_id, ar.name AS album_artist_name, t.genre AS legacy_genre, \
           e.bpm, e.musical_key, e.energy, e.lufs, e.genre_scores_json, \
           {embedding_columns}, \
           {summary_column}, \
           COALESCE(ps.all_full_listens, 0) AS all_full_listens, \
           COALESCE(ps.full_listens_30, 0) AS full_listens_30, \
           COALESCE(ps.full_listens_90, 0) AS full_listens_90, \
           ps.last_full_listen, NULL AS saved_score \
         FROM tracks t \
         JOIN albums a ON a.id = t.album_id \
         JOIN artists ar ON ar.id = a.album_artist_id \
         JOIN media_files preferred ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id \
         LEFT JOIN play_stats ps ON ps.track_id = t.id \
         LEFT JOIN track_enrichment e ON e.track_id = t.id \
           AND e.source_media_file_id = t.preferred_media_file_id \
         WHERE t.id NOT IN ({placeholders}) AND {} \
         ORDER BY t.id \
         LIMIT ?",
        feedback::ELIGIBLE_TRACK_SQL
    );
    let mut query = sqlx::query_as::<_, CandidateRow>(&sql)
        .bind(cutoff_30)
        .bind(cutoff_90)
        .bind(user_id);
    for id in exclude_ids {
        query = query.bind(id);
    }
    query
        .bind(user_id)
        .bind(limit as i64)
        .fetch_all(pool)
        .await
        .map_err(|error| internal(error, "failed to load fill tracks"))
}

async fn tracks_from_rows(
    pool: &SqlitePool,
    user_id: i64,
    rows: Vec<CandidateRow>,
) -> Result<Vec<MixTrack>, MixError> {
    let ids = rows.iter().map(|row| row.id).collect::<Vec<_>>();
    let relations = load_relations(pool, &ids).await?;
    let mut tracks = rows
        .into_iter()
        .map(|row| row_into_track(row, &relations))
        .collect::<Vec<_>>();
    corrections::apply_to_recommendation_tracks(pool, user_id, &mut tracks)
        .await
        .map_err(|error| internal_anyhow(error, "failed to apply corrected Metadata policy"))?;
    Ok(tracks)
}

fn decode_mean_embedding(bytes: Option<&[u8]>) -> Option<Vec<f32>> {
    let bytes = bytes?;
    if bytes.len() != MEAN_EMBEDDING_BYTES {
        return None;
    }
    let (chunks, []) = bytes.as_chunks::<{ std::mem::size_of::<f32>() }>() else {
        return None;
    };
    let embedding = chunks
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect::<Vec<_>>();
    embedding
        .iter()
        .all(|value| value.is_finite())
        .then_some(embedding)
}

/// Parse the MusicExtractor summary JSON into the subset of features used
/// for interpretable similarity. Missing or malformed data yields `None`
/// fields, which receive a neutral score during comparison.
fn parse_summary_features(json: Option<&str>) -> SummaryFeatures {
    let Some(json) = json else {
        return SummaryFeatures::default();
    };
    let Ok(value) = serde_json::from_str::<Value>(json) else {
        return SummaryFeatures::default();
    };

    let get_path = |path: &[&str]| -> Option<&Value> {
        let mut current = &value;
        for segment in path {
            current = current.get(*segment)?;
        }
        Some(current)
    };

    let get_f64 =
        |path: &[&str]| -> Option<f64> { get_path(path)?.as_f64().filter(|v| v.is_finite()) };

    let get_f64_vec = |path: &[&str]| -> Option<Vec<f64>> {
        let arr = get_path(path)?.as_array()?;
        let values = arr
            .iter()
            .map(|v| v.as_f64().filter(|n| n.is_finite()))
            .collect::<Option<Vec<_>>>()?;
        (!values.is_empty()).then_some(values)
    };

    SummaryFeatures {
        mfcc_mean: get_f64_vec(&["lowlevel", "mfcc", "mean"]),
        hpcp_mean: get_f64_vec(&["tonal", "hpcp", "mean"]),
        spectral_centroid_mean: get_f64(&["lowlevel", "spectral_centroid", "mean"]),
        spectral_rolloff_mean: get_f64(&["lowlevel", "spectral_rolloff", "mean"]),
        bpm: get_f64(&["rhythm", "bpm"]),
        danceability: get_f64(&["rhythm", "danceability"]),
    }
}

fn row_into_track(row: CandidateRow, relations: &HashMap<i64, Relations>) -> MixTrack {
    let empty = Relations::default();
    let relations = relations.get(&row.id).unwrap_or(&empty);
    let artist_names = if relations.artist_names.is_empty() {
        row.album_artist_name.clone()
    } else {
        relations.artist_names.join(", ")
    };
    let artist_ids = if relations.artist_ids.is_empty() {
        vec![row.album_artist_id]
    } else {
        relations.artist_ids.clone()
    };
    let mut genres = relations.genres.clone();
    if genres.is_empty()
        && let Some(legacy_genre) = row.legacy_genre.as_deref()
    {
        let normalized = normalize_component(legacy_genre);
        if !normalized.is_empty() {
            genres.push(normalized);
        }
    }
    genres.sort();
    genres.dedup();
    let genre_scores = row
        .genre_scores_json
        .as_deref()
        .and_then(|json| serde_json::from_str::<HashMap<String, f64>>(json).ok())
        .unwrap_or_default();
    let genres_display = if genres.is_empty() {
        "Unknown".to_string()
    } else {
        genres.join(", ")
    };
    let score = row.saved_score.unwrap_or(0.0);
    let mean_embedding = decode_mean_embedding(row.mean_embedding.as_deref());
    let summary_features = parse_summary_features(row.music_extractor_summary_json.as_deref());
    MixTrack {
        id: row.id,
        title: row.title,
        artist_names,
        album_id: row.album_id,
        album_title: row.album_title,
        duration_ms: row.duration_ms,
        duration_display: format_duration(row.duration_ms),
        genres_display,
        bpm_display: row
            .bpm
            .map(|value| format!("{value:.1} BPM"))
            .unwrap_or_else(|| "Unknown".to_string()),
        key_display: row
            .musical_key
            .clone()
            .unwrap_or_else(|| "Unknown".to_string()),
        energy_display: row
            .energy
            .map(|value| format!("{value:.3}"))
            .unwrap_or_else(|| "Unknown".to_string()),
        lufs_display: row
            .lufs
            .map(|value| format!("{value:.1} LUFS"))
            .unwrap_or_else(|| "Unknown".to_string()),
        score,
        score_display: format!("{score:.3}"),
        track_url: format!("/tracks/{}/audio", row.id),
        artist_ids,
        genres,
        genre_scores,
        bpm: row.bpm,
        musical_key: row.musical_key,
        energy: row.energy,
        lufs: row.lufs,
        mean_embedding,
        embedding_model_sha256: row.embedding_model_sha256,
        summary_features,
        all_full_listens: row.all_full_listens,
        full_listens_30: row.full_listens_30,
        full_listens_90: row.full_listens_90,
        last_full_listen: row.last_full_listen,
        base_score: 0.0,
    }
}

async fn load_relations(
    pool: &SqlitePool,
    ids: &[i64],
) -> Result<HashMap<i64, Relations>, MixError> {
    let mut relations: HashMap<i64, Relations> = HashMap::new();
    for chunk in ids.chunks(200) {
        if chunk.is_empty() {
            continue;
        }
        let placeholders = vec!["?"; chunk.len()].join(",");
        let artist_sql = format!(
            "SELECT ta.track_id, ta.artist_id, ar.name, ta.position \
             FROM track_artists ta JOIN artists ar ON ar.id = ta.artist_id \
             WHERE ta.track_id IN ({placeholders}) \
             ORDER BY ta.track_id, ta.position, ar.name"
        );
        let mut artist_query = sqlx::query_as::<_, (i64, i64, String, i64)>(&artist_sql);
        for id in chunk {
            artist_query = artist_query.bind(id);
        }
        let artist_rows = artist_query
            .fetch_all(pool)
            .await
            .map_err(|error| internal(error, "failed to load Mix Artists"))?;
        for (track_id, artist_id, name, _) in artist_rows {
            let entry = relations.entry(track_id).or_default();
            entry.artist_ids.push(artist_id);
            entry.artist_names.push(name);
        }

        let genre_sql = format!(
            "SELECT track_id, normalized_value \
             FROM track_genres \
             WHERE track_id IN ({placeholders}) AND normalized_value <> 'unknown' \
             ORDER BY track_id, normalized_value"
        );
        let mut genre_query = sqlx::query_as::<_, (i64, String)>(&genre_sql);
        for id in chunk {
            genre_query = genre_query.bind(id);
        }
        let genre_rows = genre_query
            .fetch_all(pool)
            .await
            .map_err(|error| internal(error, "failed to load Mix genres"))?;
        for (track_id, genre) in genre_rows {
            relations.entry(track_id).or_default().genres.push(genre);
        }
    }
    Ok(relations)
}

async fn load_genre_profile(
    pool: &SqlitePool,
    user_id: i64,
    kind: MixKind,
    cutoff_30: &str,
    cutoff_90: &str,
    rows: &[MixTrack],
) -> Result<GenreProfile, MixError> {
    let cutoff = match kind {
        MixKind::Popular30 => Some(cutoff_30),
        MixKind::Popular90 => Some(cutoff_90),
        MixKind::DeepCuts | MixKind::Discovery => None,
    };
    let profile_rows = corrections::effective_listen_genre_counts(pool, user_id, cutoff)
        .await
        .map_err(|error| internal_anyhow(error, "failed to load corrected genre profile"))?;

    let mut counts = HashMap::<String, i64>::new();
    if profile_rows.is_empty() {
        for track in rows {
            for genre in &track.genres {
                *counts.entry(genre.clone()).or_default() += 1;
            }
        }
    } else {
        for (genre, weight) in profile_rows {
            counts.insert(genre, weight);
        }
    }
    let max_weight = counts.values().copied().max().unwrap_or(1).max(1) as f64;
    let mut weights = counts
        .into_iter()
        .map(|(genre, weight)| (genre, weight as f64 / max_weight))
        .collect::<HashMap<_, _>>();
    let theme = weights
        .iter()
        .max_by(|(left_genre, left_weight), (right_genre, right_weight)| {
            left_weight
                .total_cmp(right_weight)
                .then_with(|| right_genre.cmp(left_genre))
        })
        .map(|(genre, _)| genre.clone())
        .unwrap_or_else(|| "mixed".to_string());
    if weights.is_empty() {
        weights.insert("unknown".to_string(), 0.0);
    }
    Ok(GenreProfile { theme, weights })
}

async fn load_analyzer_versions(pool: &SqlitePool) -> Result<Value, MixError> {
    let rows = sqlx::query_as::<_, (String, String, i64)>(
        "SELECT analyzer_name, analyzer_version, COUNT(*) AS track_count \
         FROM track_enrichment GROUP BY analyzer_name, analyzer_version \
         ORDER BY analyzer_name, analyzer_version",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| internal(error, "failed to load analyzer versions"))?;
    Ok(Value::Array(
        rows.into_iter()
            .map(|(name, version, track_count)| {
                json!({"name": name, "version": version, "track_count": track_count})
            })
            .collect(),
    ))
}

async fn load_embedding_models(pool: &SqlitePool) -> Result<Value, MixError> {
    let rows = sqlx::query_as::<_, (Option<String>, i64)>(
        "SELECT json_extract(provenance_json, '$.models.embedding.sha256') AS model_sha256, \
            COUNT(*) AS track_count \
         FROM track_enrichment WHERE mean_embedding IS NOT NULL \
         GROUP BY model_sha256 ORDER BY model_sha256",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| internal(error, "failed to load embedding model provenance"))?;
    Ok(Value::Array(
        rows.into_iter()
            .map(|(sha256, track_count)| json!({"sha256": sha256, "track_count": track_count}))
            .collect(),
    ))
}

#[derive(Clone, Copy)]
enum RankingKind {
    Mix(MixKind),
    LocalRecommendation,
}

#[allow(clippy::too_many_arguments)]
fn rank_tracks(
    rows: Vec<MixTrack>,
    profile: &GenreProfile,
    kind: MixKind,
    weights: &MixWeights,
    genre_enabled: bool,
    now: DateTime<Utc>,
    feedback: &FeedbackProfile,
) -> Vec<MixTrack> {
    rank_tracks_inner(
        rows,
        profile,
        RankingKind::Mix(kind),
        weights,
        genre_enabled,
        now,
        Some(mix_size()),
        None,
        feedback,
    )
}

fn rank_local_tracks(
    rows: Vec<MixTrack>,
    profile: &GenreProfile,
    weights: &MixWeights,
    now: DateTime<Utc>,
    anchor: &MixTrack,
    feedback: &FeedbackProfile,
) -> Vec<MixTrack> {
    rank_tracks_inner(
        rows,
        profile,
        RankingKind::LocalRecommendation,
        weights,
        true,
        now,
        None,
        Some(anchor),
        feedback,
    )
}

fn ranking_base_score(
    track: &MixTrack,
    profile: &GenreProfile,
    kind: RankingKind,
    weights: &MixWeights,
    genre_enabled: bool,
    now: DateTime<Utc>,
    feedback: &FeedbackProfile,
) -> f64 {
    let genre = if genre_enabled {
        genre_affinity(track, profile)
    } else {
        0.5
    };
    let history = match kind {
        RankingKind::Mix(kind) => history_score(track, kind, now),
        RankingKind::LocalRecommendation => local_history_score(track, now),
    };
    let base = if genre_enabled {
        weights.genre * genre + weights.history * history
    } else {
        weights.history * history
    };
    let boost = feedback.affinity_boost(track.id, &track.artist_ids, &track.genres);
    if boost == 0.0 { base } else { base + boost }
}

#[allow(clippy::too_many_arguments)]
fn rank_tracks_inner(
    rows: Vec<MixTrack>,
    profile: &GenreProfile,
    kind: RankingKind,
    weights: &MixWeights,
    genre_enabled: bool,
    now: DateTime<Utc>,
    limit_before_ordering: Option<usize>,
    anchor: Option<&MixTrack>,
    feedback: &FeedbackProfile,
) -> Vec<MixTrack> {
    let mut scored = rows
        .into_iter()
        .filter(|track| feedback.allows(track.id, &track.artist_ids))
        .map(|mut track| {
            let base =
                ranking_base_score(&track, profile, kind, weights, genre_enabled, now, feedback);
            track.base_score = base;
            ScoredTrack { track, base }
        })
        .collect::<Vec<_>>();
    scored.sort_by(|left, right| {
        right
            .base
            .total_cmp(&left.base)
            .then_with(|| left.track.id.cmp(&right.track.id))
    });
    if let Some(limit) = limit_before_ordering {
        scored.truncate(limit);
    }
    if scored.is_empty() {
        return Vec::new();
    }

    let mut remaining = scored;
    let mut ordered = Vec::with_capacity(remaining.len());
    if anchor.is_none() {
        let first = remaining.remove(0);
        ordered.push(first.track);
        ordered[0].score = ordered[0].base_score;
        ordered[0].score_display = format!("{:.3}", ordered[0].score);
    }

    while !remaining.is_empty() {
        let previous = ordered.last().unwrap_or_else(|| {
            anchor.expect("an anchored ranking starts without an ordered Track")
        });
        let mut best_index = 0;
        let mut best_score = f64::NEG_INFINITY;
        for (index, candidate) in remaining.iter().enumerate() {
            let score =
                anchored_ordering_score(previous, &candidate.track, candidate.base, weights);
            if score > best_score
                || (score == best_score && candidate.track.id < remaining[best_index].track.id)
            {
                best_score = score;
                best_index = index;
            }
        }
        let mut selected = remaining.remove(best_index);
        selected.track.score = best_score;
        selected.track.score_display = format!("{best_score:.3}");
        ordered.push(selected.track);
    }
    ordered
}

fn genre_affinity(track: &MixTrack, profile: &GenreProfile) -> f64 {
    if profile.weights.is_empty() || profile.weights.contains_key("unknown") {
        return 0.5;
    }
    let mut affinity: Option<f64> = None;
    for genre in &track.genres {
        if let Some(weight) = profile.weights.get(genre) {
            affinity = Some(affinity.map_or(*weight, |current: f64| current.max(*weight)));
        }
    }
    for (genre, score) in &track.genre_scores {
        if let Some(weight) = profile.weights.get(genre) {
            let value = score * weight;
            affinity = Some(affinity.map_or(value, |current| current.max(value)));
        }
    }
    match affinity {
        Some(value) => value.clamp(0.0, 1.0),
        None if track.genres.is_empty() && track.genre_scores.is_empty() => 0.5,
        None => 0.0,
    }
}

fn history_score(track: &MixTrack, kind: MixKind, now: DateTime<Utc>) -> f64 {
    let count = match kind {
        MixKind::Popular30 => track.full_listens_30,
        MixKind::Popular90 => track.full_listens_90,
        MixKind::DeepCuts | MixKind::Discovery => track.all_full_listens,
    };
    let count_score = (count as f64 / 5.0).clamp(0.0, 1.0);
    let days = track
        .last_full_listen
        .as_deref()
        .and_then(parse_timestamp)
        .map(|timestamp| {
            now.signed_duration_since(timestamp).num_seconds().max(0) as f64 / 86_400.0
        })
        .unwrap_or(0.0);
    match kind {
        MixKind::Popular30 | MixKind::Popular90 => 0.7 * count_score + 0.3 * (1.0 / (1.0 + days)),
        MixKind::DeepCuts => 0.7 * (days / 365.0).clamp(0.0, 1.0) + 0.3 * count_score,
        MixKind::Discovery => 0.5,
    }
}

fn local_history_score(track: &MixTrack, now: DateTime<Utc>) -> f64 {
    // An unplayed Track has no Full Listen, so it earns neither a count nor a
    // recency component. Without this guard a missing last_full_listen would
    // default to zero days and award the maximum recency boost for a listen
    // that never happened (#31).
    if track.all_full_listens == 0 {
        return 0.0;
    }
    let count_score = (track.all_full_listens as f64 / 5.0).clamp(0.0, 1.0);
    let days = track
        .last_full_listen
        .as_deref()
        .and_then(parse_timestamp)
        .map(|timestamp| {
            now.signed_duration_since(timestamp).num_seconds().max(0) as f64 / 86_400.0
        })
        .unwrap_or(0.0);
    0.7 * count_score + 0.3 * (1.0 / (1.0 + days))
}

fn parse_timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|timestamp| timestamp.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.fZ")
                .ok()
                .map(|timestamp| timestamp.and_utc())
        })
}

fn transition_score(previous: &MixTrack, candidate: &MixTrack) -> f64 {
    let bpm = match (previous.bpm, candidate.bpm) {
        (Some(left), Some(right)) => 1.0 - (left - right).abs() / 40.0,
        _ => 0.5,
    }
    .clamp(0.0, 1.0);
    let key = match (&previous.musical_key, &candidate.musical_key) {
        (Some(left), Some(right)) => key_compatibility(left, right),
        _ => 0.5,
    };
    let energy = match (previous.energy, candidate.energy) {
        (Some(left), Some(right)) => 1.0 - (left - right).abs(),
        _ => 0.5,
    }
    .clamp(0.0, 1.0);
    let loudness = match (previous.lufs, candidate.lufs) {
        (Some(left), Some(right)) => 1.0 - (left - right).abs() / 12.0,
        _ => 0.5,
    }
    .clamp(0.0, 1.0);
    (bpm + key + energy + loudness) / 4.0
}

fn cosine_similarity(left: &[f32], right: &[f32]) -> Option<f64> {
    if left.is_empty()
        || left.len() != right.len()
        || left
            .iter()
            .chain(right.iter())
            .any(|value| !value.is_finite())
    {
        return None;
    }

    let mut dot = 0.0;
    let mut dot_correction = 0.0;
    let mut left_squared_norm = 0.0;
    let mut right_squared_norm = 0.0;
    for (left, right) in left.iter().zip(right) {
        let left = f64::from(*left);
        let right = f64::from(*right);
        let product = left * right;
        // Neumaier compensation retains small products that would otherwise
        // be rounded away before a large canceling product arrives.
        let next_dot = dot + product;
        if dot.abs() >= product.abs() {
            dot_correction += (dot - next_dot) + product;
        } else {
            dot_correction += (product - next_dot) + dot;
        }
        dot = next_dot;
        left_squared_norm += left * left;
        right_squared_norm += right * right;
    }
    let dot = dot + dot_correction;
    if left_squared_norm == 0.0 || right_squared_norm == 0.0 {
        return None;
    }
    // Avoid floating-point drift for the two mathematically exact extremes.
    if left == right {
        return Some(1.0);
    }
    if left.iter().zip(right).all(|(left, right)| *left == -*right) {
        return Some(-1.0);
    }

    let similarity = dot / (left_squared_norm.sqrt() * right_squared_norm.sqrt());
    if similarity.is_finite() {
        Some(similarity.clamp(-1.0, 1.0))
    } else {
        None
    }
}

fn embedding_similarity_score(previous: &MixTrack, candidate: &MixTrack) -> f64 {
    match (&previous.mean_embedding, &candidate.mean_embedding) {
        (Some(left), Some(right)) => {
            match (
                &previous.embedding_model_sha256,
                &candidate.embedding_model_sha256,
            ) {
                (Some(left_model), Some(right_model))
                    if !left_model.is_empty() && left_model == right_model =>
                {
                    cosine_similarity(left, right).map_or(0.5, |cosine| (cosine + 1.0) / 2.0)
                }
                _ => 0.5,
            }
        }
        _ => 0.5,
    }
}

/// MFCC timbre similarity: normalized Euclidean distance between mean MFCC
/// vectors. Returns 1.0 for identical vectors, approaching 0.0 as distance
/// grows. Missing data yields a neutral 0.5.
fn mfcc_similarity(left: Option<&[f64]>, right: Option<&[f64]>) -> f64 {
    match (left, right) {
        (Some(left), Some(right)) if left.len() == right.len() && !left.is_empty() => {
            let distance = left
                .iter()
                .zip(right.iter())
                .map(|(a, b)| (a - b).powi(2))
                .sum::<f64>()
                .sqrt();
            // Normalize by vector magnitude to get a scale-independent score.
            // A typical MFCC mean magnitude is ~100-1000; use a soft saturation.
            let scale = 500.0;
            (1.0 - distance / scale).clamp(0.0, 1.0)
        }
        _ => 0.5,
    }
}

/// Chroma/HPCP harmonic similarity: cosine similarity between mean HPCP
/// vectors, scaled from [-1, 1] to [0, 1]. Missing data yields 0.5.
fn chroma_similarity(left: Option<&[f64]>, right: Option<&[f64]>) -> f64 {
    match (left, right) {
        (Some(left), Some(right)) if left.len() == right.len() && !left.is_empty() => {
            let left_f32 = left.iter().map(|v| *v as f32).collect::<Vec<_>>();
            let right_f32 = right.iter().map(|v| *v as f32).collect::<Vec<_>>();
            cosine_similarity(&left_f32, &right_f32).map_or(0.5, |cosine| (cosine + 1.0) / 2.0)
        }
        _ => 0.5,
    }
}

/// Spectral brightness similarity: normalized difference in spectral
/// centroid and rolloff means. Missing data yields 0.5.
fn spectral_similarity(left: &SummaryFeatures, right: &SummaryFeatures) -> f64 {
    let centroid = match (left.spectral_centroid_mean, right.spectral_centroid_mean) {
        (Some(a), Some(b)) => {
            // Normalize by a typical centroid range (~5000 Hz).
            1.0 - (a - b).abs() / 5000.0
        }
        _ => 0.5,
    }
    .clamp(0.0, 1.0);
    let rolloff = match (left.spectral_rolloff_mean, right.spectral_rolloff_mean) {
        (Some(a), Some(b)) => {
            // Normalize by a typical rolloff range (~8000 Hz).
            1.0 - (a - b).abs() / 8000.0
        }
        _ => 0.5,
    }
    .clamp(0.0, 1.0);
    (centroid + rolloff) / 2.0
}

/// Rhythm similarity: BPM difference and danceability difference.
/// Missing data yields 0.5 for each sub-signal.
fn rhythm_similarity(left: &SummaryFeatures, right: &SummaryFeatures) -> f64 {
    let bpm = match (left.bpm, right.bpm) {
        (Some(a), Some(b)) => 1.0 - (a - b).abs() / 40.0,
        _ => 0.5,
    }
    .clamp(0.0, 1.0);
    let danceability = match (left.danceability, right.danceability) {
        (Some(a), Some(b)) => 1.0 - (a - b).abs() / 3.0,
        _ => 0.5,
    }
    .clamp(0.0, 1.0);
    (bpm + danceability) / 2.0
}

/// Combined summary-feature similarity score. Each sub-signal is weighted
/// by its configured weight; the result is normalized by the total weight.
/// When all sub-signal weights are zero, returns a neutral 0.5.
fn summary_similarity_score(
    previous: &MixTrack,
    candidate: &MixTrack,
    weights: &SummaryWeights,
) -> f64 {
    let total = weights.total();
    if total == 0.0 {
        return 0.5;
    }

    let left = &previous.summary_features;
    let right = &candidate.summary_features;

    let mut score = 0.0;
    if weights.mfcc > 0.0 {
        score +=
            weights.mfcc * mfcc_similarity(left.mfcc_mean.as_deref(), right.mfcc_mean.as_deref());
    }
    if weights.chroma > 0.0 {
        score += weights.chroma
            * chroma_similarity(left.hpcp_mean.as_deref(), right.hpcp_mean.as_deref());
    }
    if weights.spectral > 0.0 {
        score += weights.spectral * spectral_similarity(left, right);
    }
    if weights.rhythm > 0.0 {
        score += weights.rhythm * rhythm_similarity(left, right);
    }

    score / total
}

fn key_compatibility(left: &str, right: &str) -> f64 {
    let left = left.trim().to_lowercase();
    let right = right.trim().to_lowercase();
    if left == right {
        return 1.0;
    }
    let relative = [
        ("c major", "a minor"),
        ("g major", "e minor"),
        ("d major", "b minor"),
        ("a major", "f# minor"),
        ("e major", "c# minor"),
        ("b major", "g# minor"),
        ("f# major", "d# minor"),
        ("c# major", "a# minor"),
        ("f major", "d minor"),
        ("bb major", "g minor"),
        ("eb major", "c minor"),
        ("ab major", "f minor"),
        ("db major", "bb minor"),
        ("gb major", "eb minor"),
    ];
    if relative.iter().any(|(major, minor)| {
        (left == *major && right == *minor) || (left == *minor && right == *major)
    }) {
        0.8
    } else {
        0.25
    }
}

fn diversity_penalty(previous: &MixTrack, candidate: &MixTrack) -> f64 {
    if previous.album_id == candidate.album_id {
        return 1.0;
    }
    if previous
        .artist_ids
        .iter()
        .any(|artist| candidate.artist_ids.contains(artist))
    {
        0.5
    } else {
        0.0
    }
}

fn anchored_ordering_score(
    previous: &MixTrack,
    candidate: &MixTrack,
    base_score: f64,
    weights: &MixWeights,
) -> f64 {
    let existing_score = base_score + weights.sonic * transition_score(previous, candidate)
        - weights.diversity * diversity_penalty(previous, candidate);
    let with_embedding = if weights.embedding == 0.0 {
        // Preserve the original expression bit-for-bit when the opt-in signal is off.
        existing_score
    } else {
        existing_score + weights.embedding * embedding_similarity_score(previous, candidate)
    };
    if weights.summary == 0.0 {
        with_embedding
    } else {
        with_embedding
            + weights.summary
                * summary_similarity_score(previous, candidate, &weights.summary_weights)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecommendationSelection {
    Track(i64),
    Album(i64),
    Mix(i64),
}

#[derive(Clone, Debug, Serialize)]
pub struct PlayableTrack {
    pub id: i64,
    pub title: String,
    pub artist_names: String,
    pub album_id: i64,
    pub album_title: String,
    pub duration_ms: i64,
    pub url: String,
    pub audio_url: String,
    pub album_placeholder_svg: String,
    pub score: f64,
    pub score_display: String,
}

impl PlayableTrack {
    fn from_mix_track(track: MixTrack) -> Self {
        let album_placeholder_svg = track.album_placeholder_svg();
        Self {
            id: track.id,
            title: track.title,
            artist_names: track.artist_names,
            album_id: track.album_id,
            album_title: track.album_title,
            duration_ms: track.duration_ms,
            url: format!("/tracks/{}", track.id),
            audio_url: format!("/tracks/{}/audio", track.id),
            album_placeholder_svg,
            score: track.score,
            score_display: track.score_display,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct LocalRankingProfile {
    pub name: &'static str,
    pub theme: String,
    pub history_window: &'static str,
    pub ranking_date: String,
    pub anchor_track_id: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct LocalRecommendationResponse {
    pub tracks: Vec<PlayableTrack>,
    pub returned_count: usize,
    pub total_matching: usize,
    pub exhausted: bool,
    pub ranking_profile: LocalRankingProfile,
}

#[derive(Clone, Debug)]
pub(crate) struct LocalBaseProfile {
    pub weights: HashMap<String, f64>,
}

/// Load the all-time Discovery genre profile without materializing the Library.
pub(crate) async fn load_local_base_profile(
    pool: &SqlitePool,
    user_id: i64,
) -> Result<LocalBaseProfile, MixError> {
    let history_rows = corrections::effective_listen_genre_counts(pool, user_id, None)
        .await
        .map_err(|error| {
            internal_anyhow(error, "failed to load corrected local base genre profile")
        })?;

    let counts = if history_rows.is_empty() {
        corrections::effective_library_genre_counts(pool, user_id)
            .await
            .map_err(|error| {
                internal_anyhow(error, "failed to load corrected local base genre fallback")
            })?
    } else {
        history_rows
    };

    let max_weight = counts
        .iter()
        .map(|(_, weight)| *weight)
        .max()
        .unwrap_or(1)
        .max(1) as f64;
    let mut weights = counts
        .into_iter()
        .map(|(genre, weight)| (genre, weight as f64 / max_weight))
        .collect::<HashMap<_, _>>();
    if weights.is_empty() {
        weights.insert("unknown".to_string(), 0.0);
    }
    Ok(LocalBaseProfile { weights })
}

/// Load one keyset batch of playable Tracks and only that batch's play stats
/// and relations. Base scoring and ranking are deliberately separate.
pub(crate) async fn load_local_base_batch(
    pool: &SqlitePool,
    user_id: i64,
    after_track_id: i64,
    limit: usize,
    now: DateTime<Utc>,
) -> Result<Vec<MixTrack>, MixError> {
    let cutoff_30 = (now - Duration::days(30)).to_rfc3339_opts(SecondsFormat::Millis, true);
    let cutoff_90 = (now - Duration::days(90)).to_rfc3339_opts(SecondsFormat::Millis, true);
    // Prepared Up Next stores base scores only; do not read embedding BLOBs for
    // request-specific anchored signals that this batch never evaluates.
    let sql = "WITH batch AS (\
         SELECT t.id \
         FROM tracks t \
         JOIN media_files preferred \
           ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id \
         WHERE t.id > ? \
         ORDER BY t.id \
         LIMIT ?\
       ), \
       play_stats AS (\
         SELECT fl.track_id, \
           COUNT(*) AS all_full_listens, \
           SUM(CASE WHEN fl.crossed_at >= ? THEN 1 ELSE 0 END) AS full_listens_30, \
           SUM(CASE WHEN fl.crossed_at >= ? THEN 1 ELSE 0 END) AS full_listens_90, \
           MAX(fl.crossed_at) AS last_full_listen \
         FROM track_full_listens fl \
         JOIN batch b ON b.id = fl.track_id \
         WHERE fl.user_id = ? \
         GROUP BY fl.track_id\
       ) \
       SELECT t.id, t.title, t.duration_ms, t.album_id, a.title AS album_title, \
         ar.id AS album_artist_id, ar.name AS album_artist_name, t.genre AS legacy_genre, \
         e.bpm, e.musical_key, e.energy, e.lufs, e.genre_scores_json, \
         NULL AS mean_embedding, NULL AS embedding_model_sha256, \
         NULL AS music_extractor_summary_json, \
         COALESCE(ps.all_full_listens, 0) AS all_full_listens, \
         COALESCE(ps.full_listens_30, 0) AS full_listens_30, \
         COALESCE(ps.full_listens_90, 0) AS full_listens_90, \
         ps.last_full_listen, NULL AS saved_score \
       FROM batch b \
       JOIN tracks t ON t.id = b.id \
       JOIN albums a ON a.id = t.album_id \
       JOIN artists ar ON ar.id = a.album_artist_id \
       LEFT JOIN play_stats ps ON ps.track_id = t.id \
       LEFT JOIN track_enrichment e ON e.track_id = t.id \
         AND e.source_media_file_id = t.preferred_media_file_id \
       ORDER BY t.id";
    let rows = sqlx::query_as::<_, CandidateRow>(sql)
        .bind(after_track_id)
        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
        .bind(cutoff_30)
        .bind(cutoff_90)
        .bind(user_id)
        .fetch_all(pool)
        .await
        .map_err(|error| internal(error, "failed to load local base batch"))?;
    tracks_from_rows(pool, user_id, rows).await
}

pub(crate) fn score_local_base_batch(
    tracks: &mut [MixTrack],
    profile: &LocalBaseProfile,
    weights: &MixWeights,
    now: DateTime<Utc>,
    feedback: &FeedbackProfile,
) {
    let profile = GenreProfile {
        theme: String::new(),
        weights: profile.weights.clone(),
    };
    for track in tracks {
        track.base_score = ranking_base_score(
            track,
            &profile,
            RankingKind::LocalRecommendation,
            weights,
            true,
            now,
            feedback,
        );
    }
}

/// Rank every playable Track outside the manual context and explicit
/// exclusions, then apply the optional limit to that fixed ordering. A missing
/// or null limit returns the complete post-context ordering in one response.
/// This function only reads local SQLite state and never persists a Queue.
pub async fn local_recommendations(
    pool: &SqlitePool,
    user_id: i64,
    weights: &MixWeights,
    selection: RecommendationSelection,
    current_track_id: i64,
    excluded_track_ids: &[i64],
    limit: Option<i64>,
) -> Result<LocalRecommendationResponse, MixError> {
    let selection_id = match selection {
        RecommendationSelection::Track(id)
        | RecommendationSelection::Album(id)
        | RecommendationSelection::Mix(id) => id,
    };
    if current_track_id <= 0 || selection_id <= 0 {
        return Err(invalid(
            "selection and current_track_id must be positive integers",
        ));
    }
    if excluded_track_ids.iter().any(|id| *id <= 0) {
        return Err(invalid(
            "exclude_track_ids must contain only positive integers",
        ));
    }
    if limit.is_some_and(|value| value <= 0) {
        return Err(invalid("limit must be a positive integer or null"));
    }

    // Recency is evaluated at UTC day granularity so identical requests on the
    // same day return byte-for-byte deterministic DTOs and scores.
    let ranking_date = Utc::now().date_naive();
    let now = ranking_date
        .and_hms_opt(0, 0, 0)
        .expect("midnight is a valid time")
        .and_utc();
    let cutoff_30 = (now - Duration::days(30)).to_rfc3339_opts(SecondsFormat::Millis, true);
    let cutoff_90 = (now - Duration::days(90)).to_rfc3339_opts(SecondsFormat::Millis, true);
    let feedback = feedback::load_profile(pool, user_id)
        .await
        .map_err(|error| internal(error, "failed to load local recommendation feedback"))?;
    let all_rows = load_candidate_rows(
        pool,
        user_id,
        &cutoff_30,
        &cutoff_90,
        weights.embedding > 0.0,
        weights.summary > 0.0,
    )
    .await?;
    let current_row = all_rows
        .iter()
        .find(|row| row.id == current_track_id)
        .cloned()
        .ok_or_else(|| {
            MixError::NotFound("current Track not found or has no preferred Media File".to_string())
        })?;

    let mut excluded = excluded_track_ids.iter().copied().collect::<HashSet<_>>();
    excluded.insert(current_track_id);
    match selection {
        RecommendationSelection::Track(track_id) => {
            if track_id != current_track_id {
                return Err(invalid(
                    "a Track recommendation's selected Track must be its current Track",
                ));
            }
            excluded.insert(track_id);
        }
        RecommendationSelection::Album(album_id) => {
            let exists =
                sqlx::query_scalar::<_, i64>("SELECT EXISTS(SELECT 1 FROM albums WHERE id = ?)")
                    .bind(album_id)
                    .fetch_one(pool)
                    .await
                    .map_err(|error| internal(error, "failed to load recommendation Album"))?;
            if exists != 1 {
                return Err(MixError::NotFound("selected Album not found".to_string()));
            }
            if current_row.album_id != album_id {
                return Err(invalid(
                    "the current Track does not belong to the selected Album",
                ));
            }
            let context_ids =
                sqlx::query_scalar::<_, i64>("SELECT id FROM tracks WHERE album_id = ?")
                    .bind(album_id)
                    .fetch_all(pool)
                    .await
                    .map_err(|error| {
                        internal(error, "failed to load Album recommendation exclusions")
                    })?;
            excluded.extend(context_ids);
        }
        RecommendationSelection::Mix(mix_id) => {
            let exists = sqlx::query_scalar::<_, i64>(
                "SELECT EXISTS(SELECT 1 FROM mixes WHERE id = ? AND user_id = ?)",
            )
            .bind(mix_id)
            .bind(user_id)
            .fetch_one(pool)
            .await
            .map_err(|error| internal(error, "failed to load recommendation Mix"))?;
            if exists != 1 {
                return Err(MixError::NotFound("selected Mix not found".to_string()));
            }
            let member = sqlx::query_scalar::<_, i64>(
                "SELECT EXISTS(SELECT 1 FROM mix_tracks WHERE mix_id = ? AND track_id = ?)",
            )
            .bind(mix_id)
            .bind(current_track_id)
            .fetch_one(pool)
            .await
            .map_err(|error| internal(error, "failed to validate recommendation Mix Track"))?;
            if member != 1 {
                return Err(invalid(
                    "the current Track does not belong to the selected Mix",
                ));
            }
            let context_ids =
                sqlx::query_scalar::<_, i64>("SELECT track_id FROM mix_tracks WHERE mix_id = ?")
                    .bind(mix_id)
                    .fetch_all(pool)
                    .await
                    .map_err(|error| {
                        internal(error, "failed to load Mix recommendation exclusions")
                    })?;
            excluded.extend(context_ids);
        }
    }

    let candidate_rows = all_rows
        .into_iter()
        .filter(|row| !excluded.contains(&row.id))
        .collect::<Vec<_>>();
    let candidate_tracks = tracks_from_rows(pool, user_id, candidate_rows)
        .await?
        .into_iter()
        .filter(|track| feedback.allows(track.id, &track.artist_ids))
        .collect::<Vec<_>>();
    let current_track = tracks_from_rows(pool, user_id, vec![current_row])
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| MixError::NotFound("current Track not found".to_string()))?;
    // Discovery selects the all-time Full Listen genre profile. Recommendation
    // history additionally uses all-time count and recency, not Discovery's
    // eligibility rule; every non-excluded playable Track remains rankable.
    let profile = load_genre_profile(
        pool,
        user_id,
        MixKind::Discovery,
        &cutoff_30,
        &cutoff_90,
        &candidate_tracks,
    )
    .await?;
    let ranked = rank_local_tracks(
        candidate_tracks,
        &profile,
        weights,
        now,
        &current_track,
        &feedback,
    );
    let total_matching = ranked.len();
    let take = limit
        .map(|value| usize::try_from(value).unwrap_or(usize::MAX))
        .unwrap_or(total_matching);
    let exhausted = take >= total_matching;
    let tracks = ranked
        .into_iter()
        .take(take)
        .map(PlayableTrack::from_mix_track)
        .collect::<Vec<_>>();
    let returned_count = tracks.len();
    Ok(LocalRecommendationResponse {
        tracks,
        returned_count,
        total_matching,
        exhausted,
        ranking_profile: LocalRankingProfile {
            name: "local-mix-v1",
            theme: profile.theme,
            history_window: "all_time",
            ranking_date: ranking_date.to_string(),
            anchor_track_id: current_track_id,
        },
    })
}

fn format_duration(duration_ms: i64) -> String {
    let total_seconds = duration_ms.max(0) / 1000;
    format!("{}:{:02}", total_seconds / 60, total_seconds % 60)
}

static MIX_SAVE_WRITE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub struct SaveMixCandidateOutcome {
    pub mix_id: i64,
    pub created: bool,
}

async fn existing_save_outcome_conn(
    connection: &mut SqliteConnection,
    user_id: i64,
    generation_key: &str,
    track_id: i64,
) -> Result<Option<SaveMixCandidateOutcome>, MixError> {
    let existing =
        sqlx::query_as::<_, (i64, i64)>("SELECT id, user_id FROM mixes WHERE generation_key = ?")
            .bind(generation_key)
            .fetch_optional(&mut *connection)
            .await
            .map_err(|error| internal(error, "failed to look up saved Mix"))?;
    let Some((mix_id, owner_id)) = existing else {
        return Ok(None);
    };
    if owner_id != user_id {
        return Err(invalid("Mix generation key belongs to another User"));
    }
    let member = sqlx::query_scalar::<_, i64>(
        "SELECT EXISTS(SELECT 1 FROM mix_tracks WHERE mix_id = ? AND track_id = ?)",
    )
    .bind(mix_id)
    .bind(track_id)
    .fetch_one(connection)
    .await
    .map_err(|error| internal(error, "failed to validate saved Mix Track"))?;
    if member != 1 {
        return Err(invalid("saved Mix does not contain this Track"));
    }
    Ok(Some(SaveMixCandidateOutcome {
        mix_id,
        created: false,
    }))
}

/// Save an ephemeral Candidate when its first Track is played. This operation
/// is independent of Full Listen submission and never creates a Playback
/// Session or any raw playback callback row.
pub async fn save_candidate_for_playback(
    pool: &SqlitePool,
    cache: &MixCache,
    user_id: i64,
    generation_key: &str,
    track_id: i64,
) -> Result<SaveMixCandidateOutcome, MixError> {
    if generation_key.is_empty() || generation_key.len() > 256 || track_id <= 0 {
        return Err(invalid(
            "generation_key must be non-empty and track_id must be positive",
        ));
    }

    let _write_guard = MIX_SAVE_WRITE_LOCK.lock().await;
    // Saved rows are immutable, so their idempotent retry path does not depend
    // on the current scan or correction inputs. Taking the save lock first also
    // lets a concurrent retry observe the committed row before input fencing.
    let mut connection = pool
        .acquire()
        .await
        .map_err(|error| internal(error, "failed to acquire saved Mix read connection"))?;
    if let Some(outcome) =
        existing_save_outcome_conn(&mut connection, user_id, generation_key, track_id).await?
    {
        cache.mark_saved(generation_key, user_id, outcome.mix_id);
        return Ok(outcome);
    }
    drop(connection);

    // Capture corrected-Metadata provenance before beginning the write
    // transaction, then check the revision again inside that transaction.
    let correction = load_correction_cache_key(pool, user_id).await?;
    let mut transaction = crate::db::begin_immediate(pool).await.map_err(|error| {
        MixError::Internal(error.context("failed to begin Mix save transaction"))
    })?;
    if let Some(outcome) =
        existing_save_outcome_conn(&mut transaction, user_id, generation_key, track_id).await?
    {
        let mix_id = outcome.mix_id;
        transaction
            .commit()
            .await
            .map_err(|error| internal(error, "failed to finish idempotent Mix save"))?;
        cache.mark_saved(generation_key, user_id, mix_id);
        return Ok(outcome);
    }

    let scan = load_scan_generation_tx(&mut transaction).await?;
    if scan != correction.scan
        || ranking_revision_tx(&mut transaction).await? != correction.input_revision
    {
        transaction
            .rollback()
            .await
            .map_err(|error| internal(error, "failed to roll back stale Mix save"))?;
        return Err(invalid(
            "Mix ranking inputs or Library scan changed; refresh Mixes",
        ));
    }

    let feedback = feedback::load_profile(pool, user_id)
        .await
        .map_err(|error| internal(error, "failed to validate Mix candidate feedback"))?;
    let candidate = cache
        .get(
            generation_key,
            user_id,
            &feedback.fingerprint(),
            &correction,
        )
        .ok_or_else(|| invalid("Mix candidate is no longer available; refresh Mixes"))?;
    if !candidate.tracks.iter().any(|track| track.id == track_id) {
        return Err(invalid("Mix candidate does not contain this Track"));
    }
    let mix_id = save_candidate_tx(&mut transaction, &candidate, user_id).await?;
    transaction
        .commit()
        .await
        .map_err(|error| internal(error, "failed to commit saved Mix"))?;
    cache.mark_saved(generation_key, user_id, mix_id);
    Ok(SaveMixCandidateOutcome {
        mix_id,
        created: true,
    })
}

async fn save_candidate_tx(
    transaction: &mut Transaction<'_, Sqlite>,
    candidate: &MixCandidate,
    user_id: i64,
) -> Result<i64, MixError> {
    sqlx::query(
        "INSERT INTO mixes (\
           user_id, mix_type, theme, generation_key, selection_inputs_json, weights_json\
         ) VALUES (?, ?, ?, ?, ?, ?) \
         ON CONFLICT(generation_key) DO NOTHING",
    )
    .bind(user_id)
    .bind(candidate.kind.as_str())
    .bind(&candidate.theme)
    .bind(&candidate.generation_key)
    .bind(&candidate.selection_inputs_json)
    .bind(&candidate.weights_json)
    .execute(&mut **transaction)
    .await
    .map_err(|error| internal(error, "failed to save Mix"))?;
    let mix_id = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM mixes WHERE generation_key = ? AND user_id = ?",
    )
    .bind(&candidate.generation_key)
    .bind(user_id)
    .fetch_one(&mut **transaction)
    .await
    .map_err(|error| internal(error, "failed to load saved Mix ID"))?;

    for (position, track) in candidate.tracks.iter().enumerate() {
        sqlx::query(
            "INSERT OR IGNORE INTO mix_tracks (\
               mix_id, position, track_id, score, \
               snapshot_title, snapshot_artist_names, snapshot_album_title, \
               snapshot_genres_display, snapshot_bpm, snapshot_musical_key, \
               snapshot_energy, snapshot_lufs, snapshot_duration_ms\
             ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(mix_id)
        .bind(position as i64)
        .bind(track.id)
        .bind(track.score)
        .bind(&track.title)
        .bind(&track.artist_names)
        .bind(&track.album_title)
        .bind(&track.genres_display)
        .bind(track.bpm)
        .bind(&track.musical_key)
        .bind(track.energy)
        .bind(track.lufs)
        .bind(track.duration_ms)
        .execute(&mut **transaction)
        .await
        .map_err(|error| internal(error, "failed to save Mix Track"))?;
    }
    Ok(mix_id)
}

#[derive(sqlx::FromRow)]
struct SavedMixRow {
    id: i64,
    generation_key: String,
    mix_type: String,
    theme: String,
    selection_inputs_json: String,
    weights_json: String,
    created_at: String,
}

#[derive(sqlx::FromRow)]
struct SavedMixTrackRow {
    track_id: i64,
    score: f64,
    snapshot_title: String,
    snapshot_artist_names: String,
    snapshot_album_title: String,
    snapshot_genres_display: String,
    snapshot_bpm: Option<f64>,
    snapshot_musical_key: Option<String>,
    snapshot_energy: Option<f64>,
    snapshot_lufs: Option<f64>,
    snapshot_duration_ms: i64,
}

pub async fn load_saved_mix(
    pool: &SqlitePool,
    mix_id: i64,
    user_id: i64,
) -> Result<Option<SavedMix>, MixError> {
    let row = sqlx::query_as::<_, SavedMixRow>(
        "SELECT id, generation_key, mix_type, theme, selection_inputs_json, weights_json, created_at \
         FROM mixes WHERE id = ? AND user_id = ?",
    )
    .bind(mix_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| internal(error, "failed to load saved Mix"))?;
    let Some(row) = row else {
        return Ok(None);
    };
    let kind = MixKind::from_str(&row.mix_type)
        .ok_or_else(|| invalid("saved Mix has an unknown Mix type"))?;

    // Read entirely from snapshot columns — no live joins. The saved Mix is
    // a true immutable snapshot independent of later library changes.
    let track_rows = sqlx::query_as::<_, SavedMixTrackRow>(
        "SELECT track_id, score, \
           snapshot_title, snapshot_artist_names, snapshot_album_title, \
           snapshot_genres_display, snapshot_bpm, snapshot_musical_key, \
           snapshot_energy, snapshot_lufs, snapshot_duration_ms \
         FROM mix_tracks \
         WHERE mix_id = ? ORDER BY position",
    )
    .bind(mix_id)
    .fetch_all(pool)
    .await
    .map_err(|error| internal(error, "failed to load saved Mix Tracks"))?;

    let tracks = track_rows
        .into_iter()
        .map(|row| {
            let key_display = row
                .snapshot_musical_key
                .clone()
                .unwrap_or_else(|| "Unknown".to_string());
            MixTrack {
                id: row.track_id,
                title: row.snapshot_title,
                artist_names: row.snapshot_artist_names,
                album_id: 0,
                album_title: row.snapshot_album_title,
                duration_ms: row.snapshot_duration_ms,
                duration_display: format_duration(row.snapshot_duration_ms),
                genres_display: row.snapshot_genres_display,
                bpm_display: row
                    .snapshot_bpm
                    .map(|v| format!("{v:.1} BPM"))
                    .unwrap_or_else(|| "Unknown".to_string()),
                key_display,
                energy_display: row
                    .snapshot_energy
                    .map(|v| format!("{v:.3}"))
                    .unwrap_or_else(|| "Unknown".to_string()),
                lufs_display: row
                    .snapshot_lufs
                    .map(|v| format!("{v:.1} LUFS"))
                    .unwrap_or_else(|| "Unknown".to_string()),
                score: row.score,
                score_display: format!("{:.3}", row.score),
                track_url: format!("/tracks/{}/audio", row.track_id),
                artist_ids: Vec::new(),
                genres: Vec::new(),
                genre_scores: HashMap::new(),
                bpm: row.snapshot_bpm,
                musical_key: row.snapshot_musical_key,
                energy: row.snapshot_energy,
                lufs: row.snapshot_lufs,
                mean_embedding: None,
                embedding_model_sha256: None,
                summary_features: SummaryFeatures::default(),
                all_full_listens: 0,
                full_listens_30: 0,
                full_listens_90: 0,
                last_full_listen: None,
                base_score: 0.0,
            }
        })
        .collect();

    let mix_play_count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM track_full_listens fl \
         JOIN playback_sessions ps ON ps.user_id = fl.user_id AND ps.id = fl.session_id \
         JOIN mix_tracks mt ON mt.mix_id = ps.selected_mix_id AND mt.track_id = fl.track_id \
         WHERE fl.user_id = ? AND ps.selection_kind = 'mix' AND ps.selected_mix_id = ?",
    )
    .bind(user_id)
    .bind(mix_id)
    .fetch_one(pool)
    .await
    .map_err(|error| internal(error, "failed to derive saved Mix Plays"))?;

    Ok(Some(SavedMix {
        id: row.id,
        generation_key: row.generation_key,
        kind_label: kind.label().to_string(),
        theme: row.theme,
        created_at: row.created_at,
        selection_inputs_json: row.selection_inputs_json,
        weights_json: row.weights_json,
        mix_play_count,
        tracks,
    }))
}

#[cfg(test)]
mod tests {
    use super::{
        GenreProfile, MEAN_EMBEDDING_DIMENSIONS, MixKind, MixTrack, MixWeights, SummaryFeatures,
        SummaryWeights, anchored_ordering_score, chroma_similarity, cosine_similarity,
        decode_mean_embedding, diversity_penalty, embedding_similarity_score, key_compatibility,
        local_history_score, mfcc_similarity, parse_summary_features, rank_local_tracks,
        rhythm_similarity, spectral_similarity, summary_similarity_score, transition_score,
        weights_cache_key,
    };
    use std::collections::HashMap;

    use crate::feedback::FeedbackProfile;

    fn track(id: i64, album_id: i64, artist_ids: Vec<i64>) -> MixTrack {
        MixTrack {
            id,
            title: format!("Track {id}"),
            artist_names: "Artist".to_string(),
            album_id,
            album_title: "Album".to_string(),
            duration_ms: 1000,
            duration_display: "0:01".to_string(),
            genres_display: "rock".to_string(),
            bpm_display: "120 BPM".to_string(),
            key_display: "C major".to_string(),
            energy_display: "0.5".to_string(),
            lufs_display: "-14 LUFS".to_string(),
            score: 0.0,
            score_display: "0.000".to_string(),
            track_url: format!("/tracks/{id}/audio"),
            artist_ids,
            genres: vec!["rock".to_string()],
            genre_scores: HashMap::new(),
            bpm: Some(120.0),
            musical_key: Some("C major".to_string()),
            energy: Some(0.5),
            lufs: Some(-14.0),
            mean_embedding: None,
            embedding_model_sha256: Some("test-model".to_string()),
            summary_features: SummaryFeatures::default(),
            all_full_listens: 0,
            full_listens_30: 0,
            full_listens_90: 0,
            last_full_listen: None,
            base_score: 0.0,
        }
    }

    #[test]
    fn missing_sonic_values_are_neutral() {
        let mut left = track(1, 1, vec![1]);
        let mut right = track(2, 2, vec![2]);
        left.bpm = None;
        left.musical_key = None;
        left.energy = None;
        left.lufs = None;
        right.bpm = None;
        right.musical_key = None;
        right.energy = None;
        right.lufs = None;
        assert_eq!(transition_score(&left, &right), 0.5);
    }

    #[test]
    fn cosine_similarity_has_exact_extremes_and_rejects_undefined_vectors() {
        let vector = [1.0, 2.0, 3.0];
        let opposite = [-1.0, -2.0, -3.0];
        assert_eq!(cosine_similarity(&vector, &vector), Some(1.0));
        assert_eq!(cosine_similarity(&vector, &opposite), Some(-1.0));
        assert_eq!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]), Some(0.0));
        let large = 2_f32.powi(30);
        let small = 2_f32.powi(-30);
        assert_eq!(
            cosine_similarity(&[large, small, large, small], &[1.0, 1.0, -1.0, -1.0],),
            Some(0.0),
            "compensated summation preserves canceling products of very different scales"
        );
        assert_eq!(cosine_similarity(&[0.0, 0.0], &[0.0, 0.0]), None);
        assert_eq!(cosine_similarity(&[1.0], &[1.0, 2.0]), None);
        assert_eq!(cosine_similarity(&[f32::NAN], &[1.0]), None);
    }

    #[test]
    fn mean_embedding_blob_decoding_is_little_endian_and_validated() {
        let values = (0..MEAN_EMBEDDING_DIMENSIONS)
            .map(|index| index as f32 - 640.0)
            .collect::<Vec<_>>();
        let bytes = values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect::<Vec<_>>();
        assert_eq!(decode_mean_embedding(Some(&bytes)), Some(values));

        assert_eq!(decode_mean_embedding(Some(&bytes[..bytes.len() - 1])), None);
        let mut non_finite = bytes;
        non_finite[..4].copy_from_slice(&f32::NAN.to_le_bytes());
        assert_eq!(decode_mean_embedding(Some(&non_finite)), None);
        assert_eq!(decode_mean_embedding(None), None);
    }

    #[test]
    fn missing_zero_mismatched_embeddings_and_models_are_neutral() {
        let mut previous = track(1, 1, vec![1]);
        let mut candidate = track(2, 2, vec![2]);
        assert_eq!(embedding_similarity_score(&previous, &candidate), 0.5);

        previous.mean_embedding = Some(vec![1.0, 0.0]);
        assert_eq!(embedding_similarity_score(&previous, &candidate), 0.5);
        candidate.mean_embedding = Some(vec![0.0, 0.0]);
        assert_eq!(embedding_similarity_score(&previous, &candidate), 0.5);
        candidate.mean_embedding = Some(vec![1.0]);
        assert_eq!(embedding_similarity_score(&previous, &candidate), 0.5);

        candidate.mean_embedding = Some(vec![1.0, 0.0]);
        assert_eq!(embedding_similarity_score(&previous, &candidate), 1.0);
        candidate.mean_embedding = Some(vec![-1.0, 0.0]);
        assert_eq!(embedding_similarity_score(&previous, &candidate), 0.0);
        candidate.embedding_model_sha256 = Some("other-model".to_string());
        assert_eq!(embedding_similarity_score(&previous, &candidate), 0.5);
        candidate.embedding_model_sha256 = None;
        assert_eq!(embedding_similarity_score(&previous, &candidate), 0.5);
        previous.embedding_model_sha256 = Some(String::new());
        candidate.embedding_model_sha256 = Some(String::new());
        assert_eq!(embedding_similarity_score(&previous, &candidate), 0.5);
    }

    #[test]
    fn zero_embedding_weight_preserves_the_existing_score_bit_for_bit() {
        let mut previous = track(1, 1, vec![1]);
        let mut candidate = track(2, 2, vec![2]);
        previous.mean_embedding = Some(vec![1.0, 0.0]);
        candidate.mean_embedding = Some(vec![-1.0, 0.0]);
        let weights = MixWeights::default();
        let base_score = 0.37;
        let existing = base_score + weights.sonic * transition_score(&previous, &candidate)
            - weights.diversity * diversity_penalty(&previous, &candidate);
        assert_eq!(
            anchored_ordering_score(&previous, &candidate, base_score, &weights).to_bits(),
            existing.to_bits()
        );
    }

    #[test]
    fn embedding_weight_dominates_the_default_transition_signal() {
        let profile = GenreProfile {
            theme: "mixed".to_string(),
            weights: HashMap::new(),
        };
        let mut anchor = track(99, 99, vec![99]);
        anchor.mean_embedding = Some(vec![1.0, 0.0]);
        let mut similar = track(2, 2, vec![2]);
        similar.mean_embedding = Some(vec![1.0, 0.0]);
        similar.bpm = Some(160.0);
        let mut opposite = track(1, 1, vec![1]);
        opposite.mean_embedding = Some(vec![-1.0, 0.0]);

        let mut weights = MixWeights {
            genre: 0.0,
            history: 0.0,
            sonic: 0.15,
            embedding: 0.0,
            summary: 0.0,
            summary_weights: SummaryWeights::default(),
            diversity: 0.0,
        };
        let baseline = rank_local_tracks(
            vec![similar.clone(), opposite.clone()],
            &profile,
            &weights,
            chrono::Utc::now(),
            &anchor,
            &FeedbackProfile::default(),
        );
        assert_eq!(baseline[0].id, opposite.id);

        weights.embedding = 1.0;
        let ranked = rank_local_tracks(
            vec![similar.clone(), opposite],
            &profile,
            &weights,
            chrono::Utc::now(),
            &anchor,
            &FeedbackProfile::default(),
        );
        assert_eq!(ranked[0].id, similar.id);
        let expected = 0.15 * transition_score(&anchor, &similar) + 1.0;
        assert!((ranked[0].score - expected).abs() < 0.000_001);
    }

    #[test]
    fn relative_keys_and_adjacent_diversity_are_scored() {
        assert_eq!(key_compatibility("C major", "A minor"), 0.8);
        let left = track(1, 1, vec![1]);
        let right = track(2, 1, vec![1]);
        assert_eq!(diversity_penalty(&left, &right), 1.0);
    }

    #[test]
    fn local_history_uses_all_time_listens_and_recency() {
        let now = chrono::Utc::now();
        let mut heard = track(1, 1, vec![1]);
        heard.all_full_listens = 5;
        heard.full_listens_90 = 0;
        heard.last_full_listen = Some(
            (now - chrono::Duration::days(10)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        );
        let score = local_history_score(&heard, now);
        let expected = 0.7 + 0.3 / 11.0;
        assert!((score - expected).abs() < 0.000_001);
    }

    #[test]
    fn local_history_gives_unplayed_tracks_no_recency_credit() {
        let now = chrono::Utc::now();
        let unplayed = track(1, 1, vec![1]);
        assert_eq!(unplayed.all_full_listens, 0);
        assert_eq!(unplayed.last_full_listen, None);
        assert_eq!(local_history_score(&unplayed, now), 0.0);

        // A played Track keeps the established count and recency behavior.
        let mut heard_once = track(2, 2, vec![2]);
        heard_once.all_full_listens = 1;
        heard_once.last_full_listen = Some(
            (now - chrono::Duration::days(1)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        );
        let score = local_history_score(&heard_once, now);
        let expected = 0.7 * 0.2 + 0.3 / 2.0;
        assert!((score - expected).abs() < 0.000_001);
    }

    #[test]
    fn local_ranking_is_anchored_to_the_current_track_and_not_mix_size_limited() {
        let profile = GenreProfile {
            theme: "mixed".to_string(),
            weights: HashMap::new(),
        };
        let weights = MixWeights {
            genre: 0.0,
            history: 0.0,
            sonic: 1.0,
            embedding: 0.0,
            summary: 0.0,
            summary_weights: SummaryWeights::default(),
            diversity: 0.0,
        };
        let mut anchor = track(99, 99, vec![99]);
        anchor.bpm = Some(120.0);
        let mut near = track(2, 2, vec![2]);
        near.bpm = Some(120.0);
        let mut far = track(1, 1, vec![1]);
        far.bpm = Some(160.0);
        let ranked = rank_local_tracks(
            vec![far, near],
            &profile,
            &weights,
            chrono::Utc::now(),
            &anchor,
            &FeedbackProfile::default(),
        );
        assert_eq!(
            ranked[0].id, 2,
            "the current Track anchors transition scoring"
        );

        let rows = (0..30)
            .map(|id| track(id, id, vec![id]))
            .collect::<Vec<_>>();
        let complete = rank_local_tracks(
            rows,
            &profile,
            &weights,
            chrono::Utc::now(),
            &anchor,
            &FeedbackProfile::default(),
        );
        assert_eq!(complete.len(), 30);
    }

    #[test]
    fn weights_have_finite_defaults() {
        let weights = MixWeights::default();
        assert!(weights.genre > 0.0 && weights.history > 0.0 && weights.sonic > 0.0);
        assert_eq!(weights.embedding, 0.0);
        assert_eq!(MixKind::ALL.len(), 4);
    }

    #[test]
    fn zero_embedding_weight_preserves_legacy_weight_json() {
        let weights = MixWeights::default();
        let serialized = serde_json::to_value(&weights).unwrap();
        assert_eq!(
            serialized,
            serde_json::json!({
                "genre": 0.45,
                "history": 0.35,
                "sonic": 0.15,
                "diversity": 0.05,
            })
        );
        let legacy: MixWeights = serde_json::from_value(serialized).unwrap();
        assert_eq!(legacy.embedding, 0.0);
    }

    #[test]
    fn embedding_weight_changes_the_candidate_cache_key() {
        let disabled = MixWeights::default();
        let mut enabled = disabled.clone();
        enabled.embedding = 1.0;
        assert_ne!(weights_cache_key(&disabled), weights_cache_key(&enabled));
    }

    #[test]
    fn embedding_weight_reads_its_environment_variable() {
        let previous = std::env::var_os("MIX_EMBEDDING_WEIGHT");
        // SAFETY: no other lib test reads or writes this variable, and the
        // previous value is restored immediately after the single configuration read.
        unsafe { std::env::set_var("MIX_EMBEDDING_WEIGHT", "1.0") };
        let configured = MixWeights::from_env();
        // SAFETY: restore the process environment changed by the block above.
        unsafe {
            match previous {
                Some(value) => std::env::set_var("MIX_EMBEDDING_WEIGHT", value),
                None => std::env::remove_var("MIX_EMBEDDING_WEIGHT"),
            }
        }
        assert_eq!(configured.embedding, 1.0);
        assert_eq!(MixWeights::default().embedding, 0.0);
    }

    #[test]
    fn summary_weight_defaults_to_zero_and_preserves_legacy_weight_json() {
        let weights = MixWeights::default();
        assert_eq!(weights.summary, 0.0);
        let serialized = serde_json::to_value(&weights).unwrap();
        assert_eq!(
            serialized,
            serde_json::json!({
                "genre": 0.45,
                "history": 0.35,
                "sonic": 0.15,
                "diversity": 0.05,
            })
        );
    }

    #[test]
    fn summary_weight_changes_the_candidate_cache_key() {
        let disabled = MixWeights::default();
        let mut enabled = disabled.clone();
        enabled.summary = 1.0;
        assert_ne!(weights_cache_key(&disabled), weights_cache_key(&enabled));
    }

    #[test]
    fn summary_sub_weight_changes_the_candidate_cache_key() {
        let disabled = MixWeights::default();
        let mut enabled = disabled.clone();
        enabled.summary = 1.0;
        enabled.summary_weights.mfcc = 0.5;
        assert_ne!(weights_cache_key(&disabled), weights_cache_key(&enabled));
    }

    #[test]
    fn summary_weight_reads_its_environment_variables() {
        let previous_summary = std::env::var_os("MIX_SUMMARY_WEIGHT");
        let previous_mfcc = std::env::var_os("MIX_SUMMARY_MFCC_WEIGHT");
        // SAFETY: no other lib test reads or writes these variables, and the
        // previous values are restored immediately after the configuration read.
        unsafe {
            std::env::set_var("MIX_SUMMARY_WEIGHT", "0.5");
            std::env::set_var("MIX_SUMMARY_MFCC_WEIGHT", "0.8");
        }
        let configured = MixWeights::from_env();
        // SAFETY: restore the process environment changed by the block above.
        unsafe {
            match previous_summary {
                Some(value) => std::env::set_var("MIX_SUMMARY_WEIGHT", value),
                None => std::env::remove_var("MIX_SUMMARY_WEIGHT"),
            }
            match previous_mfcc {
                Some(value) => std::env::set_var("MIX_SUMMARY_MFCC_WEIGHT", value),
                None => std::env::remove_var("MIX_SUMMARY_MFCC_WEIGHT"),
            }
        }
        assert_eq!(configured.summary, 0.5);
        assert_eq!(configured.summary_weights.mfcc, 0.8);
        assert_eq!(MixWeights::default().summary, 0.0);
    }

    #[test]
    fn mfcc_similarity_is_high_for_similar_and_low_for_dissimilar() {
        let similar_left = vec![1.0, 2.0, 3.0];
        let similar_right = vec![1.1, 2.1, 3.1];
        let dissimilar = vec![500.0, 500.0, 500.0];

        let high = mfcc_similarity(Some(&similar_left), Some(&similar_right));
        let low = mfcc_similarity(Some(&similar_left), Some(&dissimilar));
        assert!(high > 0.9, "similar MFCC should score high, got {high}");
        assert!(low < 0.5, "dissimilar MFCC should score low, got {low}");
    }

    #[test]
    fn mfcc_similarity_missing_data_is_neutral() {
        let values = vec![1.0, 2.0, 3.0];
        assert_eq!(mfcc_similarity(None, Some(&values)), 0.5);
        assert_eq!(mfcc_similarity(Some(&values), None), 0.5);
        assert_eq!(mfcc_similarity(None, None), 0.5);
    }

    #[test]
    fn chroma_similarity_captures_harmonic_relatedness() {
        let left = vec![1.0, 0.0, 0.0, 0.0];
        let same = vec![1.0, 0.0, 0.0, 0.0];
        let orthogonal = vec![0.0, 1.0, 0.0, 0.0];

        let high = chroma_similarity(Some(&left), Some(&same));
        let low = chroma_similarity(Some(&left), Some(&orthogonal));
        assert!(
            high > 0.99,
            "identical chroma should score ~1.0, got {high}"
        );
        assert!(low < 0.6, "orthogonal chroma should score low, got {low}");
    }

    #[test]
    fn chroma_similarity_missing_data_is_neutral() {
        let values = vec![1.0, 0.0, 0.0];
        assert_eq!(chroma_similarity(None, Some(&values)), 0.5);
        assert_eq!(chroma_similarity(Some(&values), None), 0.5);
    }

    #[test]
    fn spectral_similarity_missing_data_is_neutral() {
        let left = SummaryFeatures::default();
        let right = SummaryFeatures::default();
        assert_eq!(spectral_similarity(&left, &right), 0.5);
    }

    #[test]
    fn rhythm_similarity_missing_data_is_neutral() {
        let left = SummaryFeatures::default();
        let right = SummaryFeatures::default();
        assert_eq!(rhythm_similarity(&left, &right), 0.5);
    }

    #[test]
    fn summary_similarity_score_zero_sub_weights_is_neutral() {
        let left = track(1, 1, vec![1]);
        let right = track(2, 2, vec![2]);
        let weights = SummaryWeights {
            mfcc: 0.0,
            chroma: 0.0,
            spectral: 0.0,
            rhythm: 0.0,
        };
        assert_eq!(summary_similarity_score(&left, &right, &weights), 0.5);
    }

    #[test]
    fn summary_similarity_score_missing_data_is_neutral() {
        let left = track(1, 1, vec![1]);
        let right = track(2, 2, vec![2]);
        let weights = SummaryWeights::default();
        // Both tracks have default (empty) summary features.
        let score = summary_similarity_score(&left, &right, &weights);
        assert_eq!(score, 0.5);
    }

    #[test]
    fn parse_summary_features_extracts_expected_paths() {
        let json = r#"{
            "lowlevel": {
                "mfcc": {"mean": [1.0, 2.0, 3.0]},
                "spectral_centroid": {"mean": 1500.0},
                "spectral_rolloff": {"mean": 3000.0}
            },
            "tonal": {
                "hpcp": {"mean": [0.1, 0.2, 0.3]}
            },
            "rhythm": {
                "bpm": 120.0,
                "danceability": 1.5
            }
        }"#;
        let features = parse_summary_features(Some(json));
        assert_eq!(features.mfcc_mean, Some(vec![1.0, 2.0, 3.0]));
        assert_eq!(features.hpcp_mean, Some(vec![0.1, 0.2, 0.3]));
        assert_eq!(features.spectral_centroid_mean, Some(1500.0));
        assert_eq!(features.spectral_rolloff_mean, Some(3000.0));
        assert_eq!(features.bpm, Some(120.0));
        assert_eq!(features.danceability, Some(1.5));
    }

    #[test]
    fn parse_summary_features_handles_missing_and_malformed_data() {
        assert_eq!(parse_summary_features(None).mfcc_mean, None);
        assert_eq!(parse_summary_features(Some("not json")).mfcc_mean, None);
        assert_eq!(parse_summary_features(Some("{}")).mfcc_mean, None);
    }

    #[test]
    fn zero_summary_weight_preserves_anchored_ordering_score() {
        let mut left = track(1, 1, vec![1]);
        let mut right = track(2, 2, vec![2]);
        left.summary_features.mfcc_mean = Some(vec![1.0, 2.0]);
        right.summary_features.mfcc_mean = Some(vec![100.0, 200.0]);

        let weights = MixWeights::default();
        let base = 0.5;
        let score = anchored_ordering_score(&left, &right, base, &weights);
        let expected = base + weights.sonic * transition_score(&left, &right)
            - weights.diversity * diversity_penalty(&left, &right);
        assert_eq!(score, expected);
    }
}

#[cfg(test)]
#[path = "mixes/correction_cache_tests.rs"]
mod correction_cache_tests;
