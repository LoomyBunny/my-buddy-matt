use std::collections::HashSet;
use std::fmt::{Display, Formatter};
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use tokio::io::AsyncReadExt;
use unicode_casefold::UnicodeCaseFold;
use unicode_normalization::UnicodeNormalization;

use crate::up_next;

const SIDECAR_SCHEMA_VERSION: &str = "my-buddy-matt/essentia-sidecar-v1";
const GENRE_COUNT: usize = 87;
const MEAN_EMBDDING_DIMENSIONS: usize = 1280;
const MEAN_EMBDDING_BYTES: usize = MEAN_EMBDDING_DIMENSIONS * std::mem::size_of::<f32>();
const MUSIC_EXTRACTOR_SUMMARY_MAX_BYTES: usize = 200 * 1024;

/// Pinned model hashes from the local Essentia feasibility spike.
/// Each role has its own pinned hash; the embedding extractor and classifier
/// are not interchangeable. Overridable via ENRICHMENT_ALLOWED_MODEL_SHA256
/// (format: "embedding=<hash>,classifier=<hash>"). An unset or empty variable
/// falls back to the pinned defaults — the allowlist never fails open.
const PINNED_EMBEDDING_SHA256: &str =
    "3ed9af50d5367c0b9c795b294b00e7599e4943244f4cbd376869f3bfc87721b1";
const PINNED_CLASSIFIER_SHA256: &str =
    "a46f94fd85b03b403d6498a820e3ee652e05a24fc2a344d84545ac36224e698e";

fn allowed_model_hash(role: &str, default: &str) -> String {
    let env_key = format!("ENRICHMENT_ALLOWED_{}_SHA256", role.to_uppercase());
    match std::env::var(&env_key) {
        Ok(value) => {
            let trimmed = value.trim().to_lowercase();
            if trimmed.is_empty() {
                default.to_string()
            } else {
                trimmed
            }
        }
        Err(_) => default.to_string(),
    }
}

#[derive(Debug, Deserialize)]
pub struct ImportRequest {
    pub media_file_id: i64,
    pub sidecar: Value,
    /// Automatic startup passes use this to avoid overwriting an Enrichment
    /// row committed by another importer while analysis was running.
    #[serde(default)]
    pub require_absent: bool,
}

#[derive(Debug, Serialize)]
pub struct ImportSummary {
    pub track_id: i64,
    pub analyzer_version: String,
    pub genre_count: usize,
    pub top_genres: Vec<String>,
    pub source_sha256: String,
}

#[derive(Debug)]
pub enum ImportError {
    Invalid(String),
    AlreadyPresent(String),
    Internal(anyhow::Error),
}

impl Display for ImportError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::AlreadyPresent(message) => formatter.write_str(message),
            Self::Internal(error) => write!(formatter, "{error:#}"),
        }
    }
}

impl std::error::Error for ImportError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Invalid(_) | Self::AlreadyPresent(_) => None,
            Self::Internal(error) => Some(error.as_ref()),
        }
    }
}

#[derive(Debug)]
struct GenreScore {
    index: usize,
    normalized_label: String,
    score: f64,
}

#[derive(Debug)]
struct ValidatedSidecar {
    analyzer_name: String,
    analyzer_version: String,
    classifier_model_version: String,
    source_sha256: String,
    genres: Vec<GenreScore>,
    bpm: Option<f64>,
    musical_key: Option<String>,
    energy: Option<f64>,
    lufs: Option<f64>,
    lra: Option<f64>,
    true_peak: Option<f64>,
    mean_embedding: Option<Vec<u8>>,
    music_extractor_summary_json: Option<String>,
    genre_scores_json: String,
    features_json: String,
    provenance_json: String,
}

pub async fn import_sidecar(
    pool: &SqlitePool,
    music_dir: &Path,
    request: ImportRequest,
) -> Result<ImportSummary, ImportError> {
    let sidecar = validate_sidecar(&request.sidecar)?;

    let media_file = sqlx::query_as::<_, (i64, String, Option<i64>)>(
        "SELECT mf.track_id, mf.path, t.preferred_media_file_id \
         FROM media_files mf JOIN tracks t ON t.id = mf.track_id \
         WHERE mf.id = ?",
    )
    .bind(request.media_file_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| internal(error, "failed to look up Media File for enrichment"))?
    .ok_or_else(|| {
        invalid(format!(
            "Media File {} does not exist",
            request.media_file_id
        ))
    })?;

    let (track_id, stored_path, preferred_media_file_id) = media_file;
    if preferred_media_file_id != Some(request.media_file_id) {
        return Err(invalid(format!(
            "Media File {} is not the current preferred Media File for Track {track_id}",
            request.media_file_id
        )));
    }

    let relative_path = Path::new(&stored_path);
    if stored_path.is_empty()
        || relative_path.is_absolute()
        || relative_path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(invalid(format!(
            "Media File {0} has an invalid relative path",
            request.media_file_id
        )));
    }

    let canonical_music_dir = tokio::fs::canonicalize(music_dir)
        .await
        .map_err(|error| internal(error, "failed to resolve the Music folder"))?;
    let canonical_file = tokio::fs::canonicalize(canonical_music_dir.join(relative_path))
        .await
        .map_err(|error| internal(error, "failed to resolve the source Media File"))?;
    if !canonical_file.starts_with(&canonical_music_dir) {
        return Err(invalid(
            "source Media File resolves outside the Music folder".to_string(),
        ));
    }

    let metadata = tokio::fs::metadata(&canonical_file)
        .await
        .map_err(|error| internal(error, "failed to inspect the source Media File"))?;
    if !metadata.is_file() {
        return Err(invalid(
            "source Media File is not a regular file".to_string(),
        ));
    }

    let actual_sha256 = hash_file(&canonical_file).await?;
    if actual_sha256 != sidecar.source_sha256 {
        return Err(invalid(format!(
            "source SHA256 mismatch: sidecar declares {}, actual file is {actual_sha256}",
            sidecar.source_sha256
        )));
    }

    let mut top_genres = sidecar.genres.iter().collect::<Vec<_>>();
    top_genres.sort_by(|left, right| {
        right
            .score
            .total_cmp(&left.score)
            .then_with(|| left.normalized_label.cmp(&right.normalized_label))
            .then_with(|| left.index.cmp(&right.index))
    });
    let top_genres = top_genres
        .into_iter()
        .take(5)
        .map(|genre| genre.normalized_label.clone())
        .collect();

    // Recheck the sourcing rule in the write transaction so a scanner change
    // cannot attach a hash for one encoding to a newly preferred encoding.
    let mut transaction = crate::db::begin_immediate(pool).await.map_err(|error| {
        ImportError::Internal(error.context("failed to start enrichment transaction"))
    })?;
    let current_source = sqlx::query_as::<_, (Option<i64>, String)>(
        "SELECT t.preferred_media_file_id, mf.path \
         FROM tracks t JOIN media_files mf ON mf.track_id = t.id \
         WHERE t.id = ? AND mf.id = ?",
    )
    .bind(track_id)
    .bind(request.media_file_id)
    .fetch_optional(&mut *transaction)
    .await
    .map_err(|error| internal(error, "failed to recheck enrichment source"))?;
    match current_source {
        Some((Some(preferred_id), current_path))
            if preferred_id == request.media_file_id && current_path == stored_path => {}
        _ => {
            return Err(invalid(
                "Media File is no longer the unchanged preferred source for this Track".to_string(),
            ));
        }
    }

    if request.require_absent {
        let existing =
            sqlx::query_scalar::<_, i64>("SELECT 1 FROM track_enrichment WHERE track_id = ?")
                .bind(track_id)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(|error| internal(error, "failed to recheck existing Track enrichment"))?;
        if existing.is_some() {
            return Err(ImportError::AlreadyPresent(format!(
                "Track {track_id} already has Enrichment; automatic import will not replace it"
            )));
        }
    }

    sqlx::query(
        "INSERT INTO track_enrichment (\
           track_id, analyzer_name, analyzer_version, model_version, \
           source_media_file_id, source_media_file_path, source_sha256, \
           bpm, musical_key, energy, lufs, lra, true_peak, mean_embedding, \
           music_extractor_summary_json, genre_scores_json, features_json, provenance_json, updated_at\
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, \
           strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) \
         ON CONFLICT(track_id) DO UPDATE SET \
           analyzer_name = excluded.analyzer_name, \
           analyzer_version = excluded.analyzer_version, \
           model_version = excluded.model_version, \
           source_media_file_id = excluded.source_media_file_id, \
           source_media_file_path = excluded.source_media_file_path, \
           source_sha256 = excluded.source_sha256, \
           bpm = excluded.bpm, \
           musical_key = excluded.musical_key, \
           energy = excluded.energy, \
           lufs = excluded.lufs, \
           lra = excluded.lra, \
           true_peak = excluded.true_peak, \
           mean_embedding = excluded.mean_embedding, \
           music_extractor_summary_json = excluded.music_extractor_summary_json, \
           genre_scores_json = excluded.genre_scores_json, \
           features_json = excluded.features_json, \
           provenance_json = excluded.provenance_json, \
           updated_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now')",
    )
    .bind(track_id)
    .bind(&sidecar.analyzer_name)
    .bind(&sidecar.analyzer_version)
    .bind(&sidecar.classifier_model_version)
    .bind(request.media_file_id)
    .bind(&stored_path)
    .bind(&actual_sha256)
    .bind(sidecar.bpm)
    .bind(&sidecar.musical_key)
    .bind(sidecar.energy)
    .bind(sidecar.lufs)
    .bind(sidecar.lra)
    .bind(sidecar.true_peak)
    .bind(sidecar.mean_embedding.as_deref())
    .bind(&sidecar.music_extractor_summary_json)
    .bind(&sidecar.genre_scores_json)
    .bind(&sidecar.features_json)
    .bind(&sidecar.provenance_json)
    .execute(&mut *transaction)
    .await
    .map_err(|error| internal(error, "failed to upsert Track enrichment"))?;
    up_next::invalidate_ranking_inputs_tx(&mut transaction)
        .await
        .map_err(|error| {
            ImportError::Internal(error.context("failed to invalidate prepared Up Next data"))
        })?;

    transaction
        .commit()
        .await
        .map_err(|error| internal(error, "failed to commit Track enrichment"))?;

    Ok(ImportSummary {
        track_id,
        analyzer_version: sidecar.analyzer_version,
        genre_count: sidecar.genres.len(),
        top_genres,
        source_sha256: actual_sha256,
    })
}

async fn hash_file(path: &Path) -> Result<String, ImportError> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|error| internal(error, "failed to open source Media File for hashing"))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    loop {
        let bytes_read = file
            .read(&mut buffer)
            .await
            .map_err(|error| internal(error, "failed to read source Media File for hashing"))?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buffer[..bytes_read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn retain_payload_provenance(
    object: &mut serde_json::Map<String, Value>,
    payload_key: &str,
    provenance_key: &str,
    bytes: &[u8],
) {
    object.remove(payload_key);
    object.insert(
        provenance_key.to_string(),
        json!({
            "bytes": bytes.len(),
            "sha256": format!("{:x}", Sha256::digest(bytes)),
        }),
    );
}

fn validate_sidecar(sidecar: &Value) -> Result<ValidatedSidecar, ImportError> {
    if required_string(sidecar, "schema_version", "sidecar")? != SIDECAR_SCHEMA_VERSION {
        return Err(invalid(format!(
            "sidecar.schema_version must be exactly {SIDECAR_SCHEMA_VERSION:?}"
        )));
    }

    match required_string(sidecar, "status", "sidecar")? {
        "ok" | "partial" => {}
        "failed" => return Err(invalid("sidecar status 'failed' cannot be imported")),
        _ => {
            return Err(invalid("sidecar.status must be either 'ok' or 'partial'"));
        }
    }

    let analyzer = required_value(sidecar, "analyzer", "sidecar")?;
    if required_string(analyzer, "name", "sidecar.analyzer")? != "essentia" {
        return Err(invalid("sidecar.analyzer.name must be 'essentia'"));
    }
    let analyzer_version = required_nonempty_string(analyzer, "version", "sidecar.analyzer")?;

    let source = required_value(sidecar, "source", "sidecar")?;
    let source_sha256 = required_sha256(source, "sha256", "sidecar.source")?;

    let models = required_value(sidecar, "models", "sidecar")?;
    for (model_name, default_hash) in [
        ("embedding", PINNED_EMBEDDING_SHA256),
        ("classifier", PINNED_CLASSIFIER_SHA256),
    ] {
        let path = format!("sidecar.models.{model_name}");
        let model = required_value(models, model_name, "sidecar.models")?;
        required_nonempty_string(model, "name", &path)?;
        required_nonempty_string(model, "version", &path)?;
        let model_sha256 = required_sha256(model, "sha256", &path)?;
        let allowed = allowed_model_hash(model_name, default_hash);
        if model_sha256 != allowed {
            return Err(invalid(format!(
                "{path}.sha256 does not match the pinned {model_name} model hash; \
                 set ENRICHMENT_ALLOWED_{}_SHA256 to override",
                model_name.to_uppercase()
            )));
        }
    }
    let classifier = required_value(models, "classifier", "sidecar.models")?;
    let classifier_model_version =
        required_nonempty_string(classifier, "version", "sidecar.models.classifier")?;

    let genres = required_value(sidecar, "genres", "sidecar")?;
    let scores = required_value(genres, "scores", "sidecar.genres")?
        .as_array()
        .ok_or_else(|| invalid("sidecar.genres.scores must be an array"))?;
    if scores.len() != GENRE_COUNT {
        return Err(invalid(format!(
            "sidecar.genres.scores must contain exactly {GENRE_COUNT} entries"
        )));
    }

    let mut parsed_genres = Vec::with_capacity(GENRE_COUNT);
    let mut seen_indices = [false; GENRE_COUNT];
    let mut seen_labels = HashSet::with_capacity(GENRE_COUNT);
    let mut seen_normalized_labels = HashSet::with_capacity(GENRE_COUNT);
    let mut genre_scores = Map::with_capacity(GENRE_COUNT);
    for (position, entry) in scores.iter().enumerate() {
        let path = format!("sidecar.genres.scores[{position}]");
        let index = required_value(entry, "index", &path)?
            .as_i64()
            .ok_or_else(|| invalid(format!("{path}.index must be an integer")))?;
        if !(0..GENRE_COUNT as i64).contains(&index) {
            return Err(invalid(format!(
                "{path}.index must be between 0 and {}",
                GENRE_COUNT - 1
            )));
        }
        let index = index as usize;
        if seen_indices[index] {
            return Err(invalid(format!("duplicate genre score index {index}")));
        }
        seen_indices[index] = true;

        let label = required_string(entry, "label", &path)?;
        if label.trim().is_empty() {
            return Err(invalid(format!("{path}.label must not be empty")));
        }
        if !seen_labels.insert(label.to_string()) {
            return Err(invalid(format!("duplicate genre label {label:?}")));
        }
        let normalized_label = normalize_component(label);
        if normalized_label.is_empty() {
            return Err(invalid(format!(
                "{path}.label is empty after normalization"
            )));
        }
        if !seen_normalized_labels.insert(normalized_label.clone()) {
            return Err(invalid(format!(
                "duplicate normalized genre label {normalized_label:?}"
            )));
        }

        let score = required_value(entry, "score", &path)?
            .as_f64()
            .filter(|score| score.is_finite() && (0.0..=1.0).contains(score))
            .ok_or_else(|| invalid(format!("{path}.score must be finite and in 0..=1")))?;
        let score_value = serde_json::Number::from_f64(score)
            .map(Value::Number)
            .ok_or_else(|| invalid(format!("{path}.score must be finite")))?;
        genre_scores.insert(normalized_label.clone(), score_value);
        parsed_genres.push(GenreScore {
            index,
            normalized_label,
            score,
        });
    }

    let low_level = required_value(sidecar, "low_level", "sidecar")?;
    if !low_level.is_object() {
        return Err(invalid("sidecar.low_level must be an object"));
    }
    let bpm = optional_number(low_level, "bpm", "sidecar.low_level")?;
    let key = optional_string(low_level, "key", "sidecar.low_level")?;
    let scale = optional_string(low_level, "scale", "sidecar.low_level")?;
    let musical_key = match (key, scale) {
        (Some(key), Some(scale)) => Some(format!("{key} {scale}")),
        (Some(key), None) => Some(key.to_string()),
        (None, _) => None,
    };

    let energy = match optional_object(low_level, "energy", "sidecar.low_level")? {
        Some(energy) => optional_number(energy, "rms", "sidecar.low_level.energy")?,
        None => None,
    };
    let (lufs, lra, true_peak) = match optional_object(low_level, "loudness", "sidecar.low_level")?
    {
        Some(loudness) => (
            optional_number(loudness, "integrated_lufs", "sidecar.low_level.loudness")?,
            optional_number(loudness, "loudness_range_lu", "sidecar.low_level.loudness")?,
            optional_number(loudness, "true_peak_dbfs", "sidecar.low_level.loudness")?,
        ),
        None => (None, None, None),
    };

    let mean_embedding = optional_mean_embedding(sidecar)?;
    let music_extractor_summary_json = optional_music_extractor_summary(sidecar)?;
    let genre_scores_json = serde_json::to_string(&Value::Object(genre_scores))
        .map_err(|error| internal(error, "failed to serialize genre scores"))?;
    let features_json = serde_json::to_string(&json!({
        "low_level": low_level,
        "runtime": sidecar.get("runtime").cloned().unwrap_or(Value::Null),
        "warnings": sidecar.get("warnings").cloned().unwrap_or_else(|| json!([])),
        "errors": sidecar.get("errors").cloned().unwrap_or_else(|| json!([])),
    }))
    .map_err(|error| internal(error, "failed to serialize enrichment features"))?;
    let mut provenance = sidecar.clone();
    if let Some(object) = provenance.as_object_mut() {
        if let Some(embedding) = &mean_embedding {
            retain_payload_provenance(
                object,
                "mean_embedding",
                "mean_embedding_provenance",
                embedding,
            );
        }
        if let Some(summary_json) = &music_extractor_summary_json {
            retain_payload_provenance(
                object,
                "music_extractor_summary",
                "music_extractor_summary_provenance",
                summary_json.as_bytes(),
            );
        }
    }
    let provenance_json = serde_json::to_string(&provenance)
        .map_err(|error| internal(error, "failed to serialize sidecar provenance"))?;

    Ok(ValidatedSidecar {
        analyzer_name: "essentia".to_string(),
        analyzer_version,
        classifier_model_version,
        source_sha256,
        genres: parsed_genres,
        bpm,
        musical_key,
        energy,
        lufs,
        lra,
        true_peak,
        mean_embedding,
        music_extractor_summary_json,
        genre_scores_json,
        features_json,
        provenance_json,
    })
}

fn required_value<'a>(value: &'a Value, field: &str, path: &str) -> Result<&'a Value, ImportError> {
    value
        .as_object()
        .ok_or_else(|| invalid(format!("{path} must be an object")))?
        .get(field)
        .ok_or_else(|| invalid(format!("{path}.{field} is required")))
}

fn required_string<'a>(value: &'a Value, field: &str, path: &str) -> Result<&'a str, ImportError> {
    required_value(value, field, path)?
        .as_str()
        .ok_or_else(|| invalid(format!("{path}.{field} must be a string")))
}

fn required_nonempty_string(value: &Value, field: &str, path: &str) -> Result<String, ImportError> {
    let value = required_string(value, field, path)?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(invalid(format!("{path}.{field} must not be empty")));
    }
    Ok(trimmed.to_string())
}

fn required_sha256(value: &Value, field: &str, path: &str) -> Result<String, ImportError> {
    let hash = required_string(value, field, path)?;
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(invalid(format!(
            "{path}.{field} must be exactly 64 lowercase hexadecimal characters"
        )));
    }
    Ok(hash.to_string())
}

fn optional_mean_embedding(sidecar: &Value) -> Result<Option<Vec<u8>>, ImportError> {
    const PATH: &str = "sidecar.mean_embedding";

    match sidecar.get("mean_embedding") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(values)) => {
            if values.len() != MEAN_EMBDDING_DIMENSIONS {
                return Err(invalid(format!(
                    "{PATH} must contain exactly {MEAN_EMBDDING_DIMENSIONS} values or be null"
                )));
            }
            let mut bytes = Vec::with_capacity(MEAN_EMBDDING_BYTES);
            for (index, value) in values.iter().enumerate() {
                let number = value
                    .as_f64()
                    .filter(|number| number.is_finite())
                    .ok_or_else(|| invalid(format!("{PATH}[{index}] must be a finite number")))?;
                let float = number as f32;
                if !float.is_finite() {
                    return Err(invalid(format!(
                        "{PATH}[{index}] must be representable as a finite float32"
                    )));
                }
                bytes.extend_from_slice(&float.to_le_bytes());
            }
            Ok(Some(bytes))
        }
        Some(_) => Err(invalid(format!(
            "{PATH} must be an array of {MEAN_EMBDDING_DIMENSIONS} finite numbers or null"
        ))),
    }
}

fn optional_music_extractor_summary(sidecar: &Value) -> Result<Option<String>, ImportError> {
    const PATH: &str = "sidecar.music_extractor_summary";

    let Some(summary) = optional_object(sidecar, "music_extractor_summary", "sidecar")? else {
        return Ok(None);
    };
    validate_summary_json(summary, PATH)?;
    for path in ["lowlevel.mfcc.mean", "tonal.hpcp.mean"] {
        let value = summary_path(summary, path)?;
        let valid = value
            .as_array()
            .filter(|values| !values.is_empty())
            .map(|values| values.iter().all(summary_number))
            .unwrap_or(false);
        if !valid {
            return Err(invalid(format!(
                "{PATH}.{path} must be a nonempty numeric array"
            )));
        }
    }
    for path in [
        "lowlevel.spectral_centroid.mean",
        "rhythm.bpm",
        "rhythm.danceability",
    ] {
        if !summary_number(summary_path(summary, path)?) {
            return Err(invalid(format!("{PATH}.{path} must be a finite number")));
        }
    }

    let encoded = serde_json::to_string(summary)
        .map_err(|error| internal(error, "failed to serialize MusicExtractor summary"))?;
    if encoded.len() > MUSIC_EXTRACTOR_SUMMARY_MAX_BYTES {
        return Err(invalid(format!(
            "{PATH} compact JSON is {} bytes; limit is {MUSIC_EXTRACTOR_SUMMARY_MAX_BYTES}",
            encoded.len()
        )));
    }
    Ok(Some(encoded))
}

fn summary_path<'a>(summary: &'a Value, path: &str) -> Result<&'a Value, ImportError> {
    let mut value = summary;
    for component in path.split('.') {
        value = value
            .as_object()
            .and_then(|object| object.get(component))
            .ok_or_else(|| {
                invalid(format!(
                    "sidecar.music_extractor_summary is missing required path {path}"
                ))
            })?;
    }
    Ok(value)
}

fn summary_number(value: &Value) -> bool {
    value
        .as_f64()
        .map(|number| number.is_finite())
        .unwrap_or(false)
}

fn validate_summary_json(value: &Value, path: &str) -> Result<(), ImportError> {
    match value {
        Value::Null | Value::Bool(_) | Value::String(_) => Ok(()),
        Value::Number(_) if summary_number(value) => Ok(()),
        Value::Number(_) => Err(invalid(format!("{path} must contain only finite numbers"))),
        Value::Array(values) => {
            for (index, value) in values.iter().enumerate() {
                validate_summary_json(value, &format!("{path}[{index}]"))?;
            }
            Ok(())
        }
        Value::Object(values) => {
            for (key, value) in values {
                if key.is_empty() {
                    return Err(invalid(format!("{path} has an invalid object key")));
                }
                validate_summary_json(value, &format!("{path}.{key}"))?;
            }
            Ok(())
        }
    }
}

fn optional_string<'a>(
    value: &'a Value,
    field: &str,
    path: &str,
) -> Result<Option<&'a str>, ImportError> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value)),
        Some(_) => Err(invalid(format!("{path}.{field} must be a string or null"))),
    }
}

fn optional_number(value: &Value, field: &str, path: &str) -> Result<Option<f64>, ImportError> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_f64()
            .filter(|number| number.is_finite())
            .map(Some)
            .ok_or_else(|| invalid(format!("{path}.{field} must be a finite number or null"))),
    }
}

fn optional_object<'a>(
    value: &'a Value,
    field: &str,
    path: &str,
) -> Result<Option<&'a Value>, ImportError> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) if value.is_object() => Ok(Some(value)),
        Some(_) => Err(invalid(format!("{path}.{field} must be an object or null"))),
    }
}

fn normalize_component(value: &str) -> String {
    let normalized = value.trim().nfc().collect::<String>();
    let folded = normalized.as_str().case_fold().collect::<String>();
    folded.as_str().nfc().collect()
}

fn invalid(message: impl Into<String>) -> ImportError {
    ImportError::Invalid(message.into())
}

fn internal<E>(error: E, context: &'static str) -> ImportError
where
    E: std::error::Error + Send + Sync + 'static,
{
    ImportError::Internal(anyhow::Error::new(error).context(context))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{
        GENRE_COUNT, ImportError, MEAN_EMBDDING_BYTES, MEAN_EMBDDING_DIMENSIONS,
        MUSIC_EXTRACTOR_SUMMARY_MAX_BYTES, normalize_component, validate_sidecar,
    };
    use sha2::{Digest, Sha256};

    fn music_extractor_summary() -> Value {
        serde_json::from_str(include_str!(
            "../docs/research/essentia-spike/music-extractor-summary.example.json"
        ))
        .expect("recorded MusicExtractor summary fixture")
    }

    fn model(name: &str) -> Value {
        let sha256 = match name {
            "embedding-model" => {
                "3ed9af50d5367c0b9c795b294b00e7599e4943244f4cbd376869f3bfc87721b1".to_string()
            }
            "classifier-model" => {
                "a46f94fd85b03b403d6498a820e3ee652e05a24fc2a344d84545ac36224e698e".to_string()
            }
            _ => "a".repeat(64),
        };
        json!({
            "name": name,
            "version": "1",
            "sha256": sha256,
        })
    }

    fn valid_sidecar() -> Value {
        let scores = (0..GENRE_COUNT)
            .map(|index| {
                json!({
                    "index": index,
                    "label": format!("Genre {index}"),
                    "score": index as f64 / GENRE_COUNT as f64,
                })
            })
            .collect::<Vec<_>>();
        json!({
            "schema_version": "my-buddy-matt/essentia-sidecar-v1",
            "status": "ok",
            "source": { "sha256": "b".repeat(64) },
            "analyzer": { "name": "essentia", "version": "2.1-beta6" },
            "models": {
                "embedding": model("embedding-model"),
                "classifier": model("classifier-model"),
            },
            "genres": { "scores": scores },
            "low_level": {
                "bpm": null,
                "key": null,
                "scale": null,
                "energy": null,
                "loudness": null,
            },
            "runtime": {},
            "warnings": [],
            "errors": [],
        })
    }

    #[test]
    fn accepts_partial_sidecar_with_null_optional_descriptors() {
        let mut sidecar = valid_sidecar();
        sidecar["status"] = json!("partial");
        let validated = validate_sidecar(&sidecar).expect("valid partial sidecar");
        assert_eq!(validated.genres.len(), GENRE_COUNT);
        assert_eq!(validated.analyzer_version, "2.1-beta6");
        assert_eq!(validated.classifier_model_version, "1");
        assert_eq!(validated.bpm, None);
        assert_eq!(validated.musical_key, None);
        assert_eq!(validated.energy, None);
        assert_eq!(validated.lufs, None);
        assert!(validated.mean_embedding.is_none());
    }

    #[test]
    fn parses_mean_embedding_as_little_endian_float32() {
        let mut sidecar = valid_sidecar();
        sidecar["mean_embedding"] = json!(
            (0..MEAN_EMBDDING_DIMENSIONS)
                .map(|index| index as f64)
                .collect::<Vec<_>>()
        );

        let validated = validate_sidecar(&sidecar).expect("valid mean embedding");
        let bytes = validated
            .mean_embedding
            .as_deref()
            .expect("embedding bytes");
        assert_eq!(bytes.len(), MEAN_EMBDDING_BYTES);
        for (index, chunk) in bytes.chunks(4).enumerate() {
            assert_eq!(
                f32::from_le_bytes(chunk.try_into().expect("four-byte float")),
                index as f32
            );
        }
        let provenance: Value =
            serde_json::from_str(&validated.provenance_json).expect("provenance JSON");
        assert!(provenance.get("mean_embedding").is_none());
        assert_eq!(
            provenance["mean_embedding_provenance"]["bytes"],
            json!(MEAN_EMBDDING_BYTES)
        );
        assert_eq!(
            provenance["mean_embedding_provenance"]["sha256"],
            json!(format!("{:x}", Sha256::digest(bytes)))
        );
    }

    #[test]
    fn rejects_invalid_mean_embeddings() {
        let mut short = valid_sidecar();
        short["mean_embedding"] = json!(vec![0.0; MEAN_EMBDDING_DIMENSIONS - 1]);
        assert!(matches!(
            validate_sidecar(&short),
            Err(ImportError::Invalid(message)) if message.contains("exactly 1280")
        ));

        let mut non_numeric = valid_sidecar();
        non_numeric["mean_embedding"] = Value::Array(
            (0..MEAN_EMBDDING_DIMENSIONS)
                .map(|index| if index == 0 { json!("bad") } else { json!(0.0) })
                .collect(),
        );
        assert!(matches!(
            validate_sidecar(&non_numeric),
            Err(ImportError::Invalid(message)) if message.contains("finite number")
        ));

        let mut out_of_range = valid_sidecar();
        let mut values = vec![0.0; MEAN_EMBDDING_DIMENSIONS];
        values[0] = 1e100;
        out_of_range["mean_embedding"] = json!(values);
        assert!(matches!(
            validate_sidecar(&out_of_range),
            Err(ImportError::Invalid(message)) if message.contains("finite float32")
        ));
    }

    #[test]
    fn parses_music_extractor_summary_as_bounded_compact_json() {
        let mut sidecar = valid_sidecar();
        sidecar["music_extractor_summary"] = music_extractor_summary();

        let validated = validate_sidecar(&sidecar).expect("valid MusicExtractor summary");
        let stored = validated
            .music_extractor_summary_json
            .expect("summary JSON column value");
        assert!(stored.len() <= MUSIC_EXTRACTOR_SUMMARY_MAX_BYTES);
        let stored_summary: Value = serde_json::from_str(&stored).expect("stored summary JSON");
        fn descriptor_count(value: &Value) -> usize {
            match value {
                Value::Object(values) => values.values().map(descriptor_count).sum(),
                _ => 1,
            }
        }
        assert_eq!(descriptor_count(&stored_summary), 584);
        for pointer in ["/lowlevel/mfcc/mean", "/tonal/hpcp/mean"] {
            assert!(
                stored_summary
                    .pointer(pointer)
                    .and_then(Value::as_array)
                    .is_some(),
                "missing numeric array at {pointer}"
            );
        }
        for pointer in [
            "/lowlevel/spectral_centroid/mean",
            "/rhythm/bpm",
            "/rhythm/danceability",
        ] {
            assert!(
                stored_summary
                    .pointer(pointer)
                    .and_then(Value::as_f64)
                    .is_some(),
                "missing finite number at {pointer}"
            );
        }
        assert_eq!(
            stored_summary
                .pointer("/metadata/version/extractor")
                .and_then(Value::as_str),
            Some("music 2.0")
        );

        let provenance: Value =
            serde_json::from_str(&validated.provenance_json).expect("provenance JSON");
        assert!(provenance.get("music_extractor_summary").is_none());
        assert_eq!(
            provenance["music_extractor_summary_provenance"]["bytes"],
            json!(stored.len())
        );
        assert_eq!(
            provenance["music_extractor_summary_provenance"]["sha256"]
                .as_str()
                .map(str::len),
            Some(64)
        );
    }

    #[test]
    fn rejects_invalid_music_extractor_summaries_and_accepts_legacy_null() {
        let mut legacy = valid_sidecar();
        legacy["music_extractor_summary"] = Value::Null;
        assert!(
            validate_sidecar(&legacy)
                .expect("legacy null summary")
                .music_extractor_summary_json
                .is_none()
        );

        let mut missing = valid_sidecar();
        missing["music_extractor_summary"] = music_extractor_summary();
        missing["music_extractor_summary"]["lowlevel"]["mfcc"]
            .as_object_mut()
            .unwrap()
            .remove("mean");
        assert!(matches!(
            validate_sidecar(&missing),
            Err(ImportError::Invalid(message)) if message.contains("lowlevel.mfcc.mean")
        ));

        let mut wrong_type = valid_sidecar();
        wrong_type["music_extractor_summary"] = music_extractor_summary();
        wrong_type["music_extractor_summary"]["rhythm"]["bpm"] = json!([120.0]);
        assert!(matches!(
            validate_sidecar(&wrong_type),
            Err(ImportError::Invalid(message)) if message.contains("rhythm.bpm")
        ));

        let mut oversized = valid_sidecar();
        oversized["music_extractor_summary"] = music_extractor_summary();
        oversized["music_extractor_summary"]["padding"] =
            json!("x".repeat(MUSIC_EXTRACTOR_SUMMARY_MAX_BYTES));
        assert!(matches!(
            validate_sidecar(&oversized),
            Err(ImportError::Invalid(message)) if message.contains("204800")
        ));
    }

    #[test]
    fn parses_low_level_descriptors_and_normalizes_genre_labels() {
        let mut sidecar = valid_sidecar();
        sidecar["low_level"] = json!({
            "bpm": 123.5,
            "key": "D",
            "scale": "major",
            "energy": { "rms": 0.25, "rms_dbfs": -12.0 },
            "loudness": {
                "integrated_lufs": -8.3,
                "loudness_range_lu": 4.3,
                "true_peak_dbfs": 2.0,
            },
        });
        sidecar["genres"]["scores"][0]["label"] = json!("  BJÖRK  ");
        let validated = validate_sidecar(&sidecar).expect("valid descriptors");
        assert_eq!(validated.bpm, Some(123.5));
        assert_eq!(validated.musical_key.as_deref(), Some("D major"));
        assert_eq!(validated.energy, Some(0.25));
        assert_eq!(validated.lufs, Some(-8.3));
        assert_eq!(validated.lra, Some(4.3));
        assert_eq!(validated.true_peak, Some(2.0));
        assert_eq!(validated.genres[0].normalized_label, "björk");
        assert!(validated.genre_scores_json.contains("björk"));
        assert_eq!(normalize_component("  Björk  "), "björk");
    }

    #[test]
    fn rejects_duplicate_indices_and_normalized_labels() {
        let mut duplicate_index = valid_sidecar();
        duplicate_index["genres"]["scores"][1]["index"] = json!(0);
        assert!(matches!(
            validate_sidecar(&duplicate_index),
            Err(ImportError::Invalid(message)) if message.contains("duplicate genre score index")
        ));

        let mut duplicate_label = valid_sidecar();
        duplicate_label["genres"]["scores"][0]["label"] = json!("Rock");
        duplicate_label["genres"]["scores"][1]["label"] = json!("rock");
        assert!(matches!(
            validate_sidecar(&duplicate_label),
            Err(ImportError::Invalid(message)) if message.contains("duplicate normalized genre label")
        ));
    }

    #[test]
    fn rejects_invalid_hashes_scores_and_failed_status() {
        let mut uppercase_hash = valid_sidecar();
        uppercase_hash["source"]["sha256"] = json!("A".repeat(64));
        assert!(matches!(
            validate_sidecar(&uppercase_hash),
            Err(ImportError::Invalid(_))
        ));

        let mut invalid_score = valid_sidecar();
        invalid_score["genres"]["scores"][0]["score"] = json!(1.01);
        assert!(matches!(
            validate_sidecar(&invalid_score),
            Err(ImportError::Invalid(_))
        ));

        let mut failed = valid_sidecar();
        failed["status"] = json!("failed");
        assert!(matches!(
            validate_sidecar(&failed),
            Err(ImportError::Invalid(message)) if message.contains("failed")
        ));
    }

    #[test]
    fn rejects_swapped_model_hashes_between_roles() {
        // The embedding and classifier pinned hashes are not interchangeable.
        let mut swapped = valid_sidecar();
        let embedding_hash = swapped["models"]["embedding"]["sha256"].clone();
        let classifier_hash = swapped["models"]["classifier"]["sha256"].clone();
        swapped["models"]["embedding"]["sha256"] = classifier_hash;
        swapped["models"]["classifier"]["sha256"] = embedding_hash;
        assert!(matches!(
            validate_sidecar(&swapped),
            Err(ImportError::Invalid(message)) if message.contains("pinned embedding model hash")
        ));
    }
}
