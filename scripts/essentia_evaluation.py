#!/usr/bin/env python3
"""Offline, bounded Essentia recommendation-quality evaluation harness.

The real-ranker adapter starts the existing application binary against five
identical disposable SQLite copies. A test-only scan gate pauses each scanner
before it walks Music. No Essentia import, inference, downloader, container, or external-
network HTTP request is used; the real adapter makes loopback requests only.
Unit tests inject a deterministic fake ranker instead.

This module intentionally leaves the maintainer's go/no-go decision PENDING.
Its separate recommendation is derived only from pre-registered criteria. A real
run requires a decision record whose acceptance criteria were registered before
any ranking response is collected.
"""

from __future__ import annotations

import argparse
import copy
from dataclasses import dataclass, field
from datetime import date, datetime, timezone
import hashlib
import http.client
import json
import math
import os
from pathlib import Path
import re
import shutil
import socket
import sqlite3
import struct
import subprocess
import sys
import tempfile
import time
from typing import Any, Callable, Iterable, Mapping

HARNESS_VERSION = "1.1.0"
MANIFEST_SCHEMA = "my-buddy-matt/essentia-evaluation-sample-v1"
DECISION_SCHEMA = "my-buddy-matt/essentia-evaluation-decision-v1"
REPORT_SCHEMA = "my-buddy-matt/essentia-evaluation-report-v1"
TOP_K = 25
MAX_CASES = 50
MAX_SAMPLE_TRACKS = 500
MAX_CANDIDATE_POOL = 250
SAFE_TEMP_ROOT = Path("/tmp/opencode")
LOW_LEVEL_FIELDS = ("bpm", "musical_key", "energy", "lufs")
SUMMARY_SUBSIGNAL_FIELDS = ("mfcc", "chroma", "spectral", "rhythm")
SIMILARITY_PAIR_FIELDS = (
    "mean_embedding",
    "summary_mfcc",
    "summary_chroma",
    "summary_spectral_centroid",
    "summary_spectral_rolloff",
    "summary_bpm",
    "summary_danceability",
    "music_extractor_summary_fully_comparable",
)
MEAN_EMBEDDING_BYTES = 1280 * 4
ARM_NAMES = ("off", "current", "embedding", "summary", "combined")
BASELINE_ARM = "current"
EXPERIMENTAL_ARMS = ("embedding", "summary", "combined")
ARM_DIRECTORIES = {
    "off": "sonic-off",
    "current": "sonic-current",
    "embedding": "sonic-embedding",
    "summary": "sonic-summary",
    "combined": "sonic-combined",
}
DELTA_ARMS = {
    "current_minus_off": ("current", "off"),
    "embedding_minus_current": ("embedding", "current"),
    "summary_minus_current": ("summary", "current"),
    "combined_minus_current": ("combined", "current"),
}
DEFAULT_EVALUATION_WEIGHTS = {
    "embedding": 0.60,
    "summary": 0.25,
    "sonic_combined": 0.15,
}
DEFAULT_SUMMARY_WEIGHTS = {
    "mfcc": 0.25,
    "chroma": 0.25,
    "spectral": 0.25,
    "rhythm": 0.25,
}
SIGNAL_METRICS = (
    "macro_recall_at_25",
    "micro_recall_at_25",
    "macro_ndcg_at_25",
    "micro_negative_label_avoidance_fraction",
    "macro_negative_label_avoidance_fraction",
    "micro_negative_top25_violation_rate",
    "macro_negative_top25_violation_rate",
    "micro_negative_top25_avoidance_rate",
    "macro_negative_top25_avoidance_rate",
)
SIGNAL_NAMES = (
    "explicit_feedback_primary",
    "held_out_full_listens_supporting_only",
    "same_anchor_cross_selection_mix_plays_supporting_only",
)
CRITERION_SIGNAL_NAMES = SIGNAL_NAMES[:2]
SUPPORTED_CRITERION_METRICS = {
    f"arms.{arm}.{signal}.{metric}"
    for arm in ARM_NAMES
    for signal in CRITERION_SIGNAL_NAMES
    for metric in SIGNAL_METRICS
}
SUPPORTED_CRITERION_METRICS.update(
    f"{delta}.{signal}.{metric}"
    for delta in DELTA_ARMS
    for signal in CRITERION_SIGNAL_NAMES
    for metric in SIGNAL_METRICS
)
SUPPORTED_CRITERION_METRICS.update(
    f"arms.{arm}.{group}.{metric}"
    for arm in ARM_NAMES
    for group, metrics in (
        (
            "artist_diversity",
            (
                "macro_unique_artists",
                "macro_unique_artists_per_track",
                "macro_adjacent_same_artist_pairs",
                "macro_unique_albums_per_track",
            ),
        ),
        (
            "manual_preferences",
            ("preferred_higher_rate", "preferred_lower_rate", "equal_score_rate"),
        ),
        (
            "missing_data",
            (
                "cases_with_any_missing_low_level",
                "all_low_level_missing_case_count",
            ),
        ),
    )
    for metric in metrics
)
SUPPORTED_CRITERION_METRICS.update(
    f"arms.{arm}.missing_data.all_low_level_missing_ordering_match_count"
    for arm in ("off", "current")
)
SUPPORTED_CRITERION_METRICS.update(
    f"arms.{arm}.missing_data.similarity_pair_coverage.{field}.coverage_percent"
    for arm in ARM_NAMES
    for field in SIMILARITY_PAIR_FIELDS
)
SUPPORTED_CRITERION_METRICS.update(
    f"coverage.{scope}.{metric}"
    for scope in ("library", "reviewed_sample", "candidate_pool_union")
    for metric in (
        "current_enrichment_coverage_percent",
        "similarity_signals.mean_embedding.coverage_percent",
        "similarity_signals.music_extractor_summary.coverage_percent",
    )
)
SUPPORTED_CRITERION_METRICS.update(
    f"coverage.{scope}.low_level_descriptors.{field}.coverage_percent"
    for scope in ("library", "reviewed_sample", "candidate_pool_union")
    for field in LOW_LEVEL_FIELDS
)
SUPPORTED_CRITERION_METRICS.update(
    f"coverage.{scope}.experimental_87_class_genre_inference.valid_coverage_percent"
    for scope in ("library", "reviewed_sample", "candidate_pool_union")
)
CRITERION_OPERATORS = {">=", "<=", ">", "<", "==", "!="}
FEEDBACK_SIGNALS = {"like", "dislike", "not_interested", "exclude_artist"}
HEX_SHA256 = re.compile(r"^[0-9a-f]{64}$")
SOURCE_COMMIT = re.compile(r"^[0-9a-f]{40}$")


class EvaluationError(Exception):
    """An expected validation, safety, or evaluation failure."""


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat()


def canonical_json(value: Any) -> bytes:
    return json.dumps(
        value,
        ensure_ascii=False,
        allow_nan=False,
        sort_keys=True,
        separators=(",", ":"),
    ).encode("utf-8")


def pretty_json(value: Any) -> bytes:
    return (
        json.dumps(value, ensure_ascii=False, allow_nan=False, sort_keys=True, indent=2)
        + "\n"
    ).encode("utf-8")


def sha256_bytes(value: bytes) -> str:
    return hashlib.sha256(value).hexdigest()


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as source:
        while chunk := source.read(1024 * 1024):
            digest.update(chunk)
    return digest.hexdigest()


def atomic_write_bytes(path: Path, content: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(f".{path.name}.{os.getpid()}.tmp")
    try:
        with temporary.open("wb") as output:
            output.write(content)
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary, path)
    finally:
        temporary.unlink(missing_ok=True)


def atomic_write_json(path: Path, value: Any) -> None:
    atomic_write_bytes(path, pretty_json(value))


def _reject_constant(value: str) -> None:
    raise ValueError(f"non-finite JSON number {value}")


def _unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate JSON key {key!r}")
        result[key] = value
    return result


def parse_json_bytes(content: bytes, source: str) -> Any:
    try:
        return json.loads(
            content,
            parse_constant=_reject_constant,
            object_pairs_hook=_unique_object,
        )
    except (UnicodeDecodeError, ValueError) as error:
        raise EvaluationError(f"invalid JSON in {source}: {error}") from error


def load_json(path: Path) -> Any:
    return parse_json_bytes(path.read_bytes(), str(path))


def parse_database_json(value: str | None) -> tuple[Any, str | None]:
    if value is None:
        return None, None
    try:
        return parse_json_bytes(value.encode("utf-8"), "SQLite JSON column"), None
    except EvaluationError as error:
        return None, str(error)


def mapping(value: Any, field: str) -> Mapping[str, Any]:
    if not isinstance(value, dict):
        raise EvaluationError(f"{field} must be an object")
    return value


def array(value: Any, field: str) -> list[Any]:
    if not isinstance(value, list):
        raise EvaluationError(f"{field} must be an array")
    return value


def text(value: Any, field: str) -> str:
    if not isinstance(value, str) or not value.strip():
        raise EvaluationError(f"{field} must be a non-empty string")
    return value.strip()


def integer(value: Any, field: str, *, positive: bool = True) -> int:
    if isinstance(value, bool) or not isinstance(value, int):
        raise EvaluationError(f"{field} must be an integer")
    if positive and value <= 0:
        raise EvaluationError(f"{field} must be positive")
    return value


def number(value: Any, field: str) -> float:
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        raise EvaluationError(f"{field} must be a number")
    result = float(value)
    if not math.isfinite(result) or result < 0:
        raise EvaluationError(f"{field} must be finite and non-negative")
    return result


def id_list(value: Any, field: str, *, allow_empty: bool = True) -> tuple[int, ...]:
    values = array(value, field)
    if not allow_empty and not values:
        raise EvaluationError(f"{field} must not be empty")
    result = tuple(integer(item, f"{field}[{index}]") for index, item in enumerate(values))
    if len(set(result)) != len(result):
        raise EvaluationError(f"{field} must not contain duplicates")
    return result


def is_within(path: Path, root: Path) -> bool:
    try:
        path.relative_to(root)
        return True
    except ValueError:
        return False


def read_only_connection(path: Path) -> sqlite3.Connection:
    try:
        connection = sqlite3.connect(path.resolve(strict=True).as_uri() + "?mode=ro", uri=True)
        connection.row_factory = sqlite3.Row
        connection.execute("PRAGMA query_only = ON")
        connection.execute("PRAGMA foreign_keys = ON")
        return connection
    except (OSError, sqlite3.Error) as error:
        raise EvaluationError(f"cannot open SQLite database read-only at {path}: {error}") from error


def similarity_select_sql(connection: sqlite3.Connection) -> str:
    """Read similarity columns when present; allow startup to migrate legacy DBs."""

    columns = {
        row[1] for row in connection.execute("PRAGMA table_info(track_enrichment)")
    }
    embedding = (
        "e.mean_embedding" if "mean_embedding" in columns else "NULL AS mean_embedding"
    )
    summary = (
        "e.music_extractor_summary_json"
        if "music_extractor_summary_json" in columns
        else "NULL AS music_extractor_summary_json"
    )
    return f"{embedding}, {summary}"


def load_manifest(path: Path) -> dict[str, Any]:
    raw = mapping(load_json(path), "manifest")
    if raw.get("schema_version") != MANIFEST_SCHEMA:
        raise EvaluationError(f"manifest.schema_version must be {MANIFEST_SCHEMA}")
    sample = mapping(raw.get("sample"), "sample")
    text(sample.get("id"), "sample.id")
    text(sample.get("reviewer"), "sample.reviewer")
    text(sample.get("reviewed_at"), "sample.reviewed_at")
    text(sample.get("representative_rationale"), "sample.representative_rationale")
    if sample.get("manual_review_complete") is not True:
        raise EvaluationError("sample.manual_review_complete must be true after real review")
    if sample.get("volkerball_only") is not False:
        raise EvaluationError("sample.volkerball_only must be false; one Album is not representative")
    strata = array(sample.get("genre_strata"), "sample.genre_strata")
    if len(strata) < 2:
        raise EvaluationError("sample.genre_strata must contain at least two reviewed genres")
    sample_ids: set[int] = set()
    genre_by_track: dict[int, str] = {}
    genre_names: set[str] = set()
    for index, value in enumerate(strata):
        field = f"sample.genre_strata[{index}]"
        stratum = mapping(value, field)
        genre = text(stratum.get("genre"), f"{field}.genre")
        if genre in genre_names:
            raise EvaluationError(f"duplicate genre stratum {genre!r}")
        genre_names.add(genre)
        text(stratum.get("reviewer"), f"{field}.reviewer")
        text(stratum.get("reviewed_at"), f"{field}.reviewed_at")
        text(stratum.get("rationale"), f"{field}.rationale")
        track_ids = id_list(stratum.get("track_ids"), f"{field}.track_ids", allow_empty=False)
        overlap = sample_ids.intersection(track_ids)
        if overlap:
            raise EvaluationError(f"genre strata must be disjoint; repeated Track IDs: {sorted(overlap)}")
        sample_ids.update(track_ids)
        for track_id in track_ids:
            genre_by_track[track_id] = genre
    if len(sample_ids) > MAX_SAMPLE_TRACKS:
        raise EvaluationError(f"sample exceeds the {MAX_SAMPLE_TRACKS}-Track safety bound")

    ranking = mapping(raw.get("ranking"), "ranking")
    user_id = integer(ranking.get("user_id"), "ranking.user_id")
    source_commit = text(ranking.get("source_commit"), "ranking.source_commit")
    if not SOURCE_COMMIT.fullmatch(source_commit):
        raise EvaluationError("ranking.source_commit must be a full lowercase Git commit hash")
    expected_ranker = text(ranking.get("expected_ranker_version"), "ranking.expected_ranker_version")
    expected_feedback_ranker = text(
        ranking.get("expected_feedback_ranker_version"),
        "ranking.expected_feedback_ranker_version",
    )
    binary_sha256 = text(ranking.get("binary_sha256"), "ranking.binary_sha256")
    if not HEX_SHA256.fullmatch(binary_sha256):
        raise EvaluationError("ranking.binary_sha256 must be a lowercase SHA-256")
    weights = mapping(ranking.get("weights"), "ranking.weights")
    raw_summary_weights = mapping(
        weights.get("summary_weights", {}), "ranking.weights.summary_weights"
    )
    normalized_weights = {
        "genre": number(weights.get("genre"), "ranking.weights.genre"),
        "history": number(weights.get("history"), "ranking.weights.history"),
        "sonic_current": number(weights.get("sonic_current"), "ranking.weights.sonic_current"),
        "embedding": number(
            weights.get("embedding", DEFAULT_EVALUATION_WEIGHTS["embedding"]),
            "ranking.weights.embedding",
        ),
        "summary": number(
            weights.get("summary", DEFAULT_EVALUATION_WEIGHTS["summary"]),
            "ranking.weights.summary",
        ),
        "sonic_combined": number(
            weights.get("sonic_combined", DEFAULT_EVALUATION_WEIGHTS["sonic_combined"]),
            "ranking.weights.sonic_combined",
        ),
        "summary_weights": {
            field: number(
                raw_summary_weights.get(field, DEFAULT_SUMMARY_WEIGHTS[field]),
                f"ranking.weights.summary_weights.{field}",
            )
            for field in SUMMARY_SUBSIGNAL_FIELDS
        },
        "diversity": number(weights.get("diversity"), "ranking.weights.diversity"),
    }
    if normalized_weights["sonic_current"] <= 0:
        raise EvaluationError("ranking.weights.sonic_current must be greater than zero")
    for field in ("embedding", "summary", "sonic_combined"):
        if normalized_weights[field] <= 0:
            raise EvaluationError(f"ranking.weights.{field} must be greater than zero")
    if not math.isclose(
        normalized_weights["sonic_combined"]
        + normalized_weights["embedding"]
        + normalized_weights["summary"],
        1.0,
        rel_tol=0.0,
        abs_tol=1e-9,
    ):
        raise EvaluationError(
            "combined tier weights sonic_combined + embedding + summary must sum to 1.0"
        )
    if sum(normalized_weights["summary_weights"].values()) <= 0:
        raise EvaluationError("ranking.weights.summary_weights must have a positive total")

    cases_raw = array(raw.get("cases"), "cases")
    if not cases_raw or len(cases_raw) > MAX_CASES:
        raise EvaluationError(f"cases must contain 1..{MAX_CASES} entries")
    cases: list[dict[str, Any]] = []
    case_ids: set[str] = set()
    for index, value in enumerate(cases_raw):
        field = f"cases[{index}]"
        case = mapping(value, field)
        case_id = text(case.get("case_id"), f"{field}.case_id")
        if case_id in case_ids:
            raise EvaluationError(f"duplicate case_id {case_id!r}")
        case_ids.add(case_id)
        genre = text(case.get("genre_stratum"), f"{field}.genre_stratum")
        if genre not in genre_names:
            raise EvaluationError(f"{field}.genre_stratum is not a reviewed stratum")
        selection = mapping(case.get("selection"), f"{field}.selection")
        kind = text(selection.get("kind"), f"{field}.selection.kind")
        if kind not in {"track", "album", "mix"}:
            raise EvaluationError(f"{field}.selection.kind must be track, album, or mix")
        normalized_selection = {
            "kind": kind,
            "id": integer(selection.get("id"), f"{field}.selection.id"),
        }
        current = integer(case.get("current_track_id"), f"{field}.current_track_id")
        if genre_by_track.get(current) != genre:
            raise EvaluationError(f"{field} anchor must belong to its reviewed genre stratum")
        candidates = id_list(case.get("candidate_track_ids"), f"{field}.candidate_track_ids")
        if len(candidates) > MAX_CANDIDATE_POOL:
            raise EvaluationError(
                f"{field} exceeds the {MAX_CANDIDATE_POOL}-Track candidate-pool safety bound"
            )
        if not set(candidates).issubset(sample_ids) or current not in sample_ids:
            raise EvaluationError(f"{field} anchors and candidates must all be in the reviewed sample")
        exclusions = id_list(case.get("exclude_track_ids"), f"{field}.exclude_track_ids")
        if set(candidates).intersection(exclusions) or current in exclusions:
            raise EvaluationError(f"{field} exclusions overlap its anchor or candidate pool")
        if current in candidates:
            raise EvaluationError(f"{field} candidate pool contains its anchor")
        feedback_ids = id_list(case.get("feedback_ids"), f"{field}.feedback_ids")
        full_listen_ids = id_list(case.get("full_listen_ids"), f"{field}.full_listen_ids")
        mix_raw = array(case.get("mix_plays"), f"{field}.mix_plays")
        mix_plays: list[dict[str, Any]] = []
        mix_listen_ids: set[int] = set()
        for mix_index, mix_value in enumerate(mix_raw):
            mix_field = f"{field}.mix_plays[{mix_index}]"
            mix = mapping(mix_value, mix_field)
            listen_id = integer(mix.get("full_listen_id"), f"{mix_field}.full_listen_id")
            if listen_id in mix_listen_ids:
                raise EvaluationError(f"{field} repeats a Mix Play Full Listen")
            mix_listen_ids.add(listen_id)
            mix_plays.append(
                {
                    "full_listen_id": listen_id,
                    "mix_id": integer(mix.get("mix_id"), f"{mix_field}.mix_id"),
                    "session_id": text(mix.get("session_id"), f"{mix_field}.session_id"),
                }
            )
        if not mix_listen_ids.issubset(full_listen_ids):
            raise EvaluationError(f"{field} Mix Plays must reference its held-out Full Listens")
        comparisons_raw = array(case.get("manual_comparisons"), f"{field}.manual_comparisons")
        comparisons: list[dict[str, Any]] = []
        for comparison_index, comparison_value in enumerate(comparisons_raw):
            comparison_field = f"{field}.manual_comparisons[{comparison_index}]"
            comparison = mapping(comparison_value, comparison_field)
            preferred = integer(
                comparison.get("preferred_track_id"), f"{comparison_field}.preferred_track_id"
            )
            alternative = integer(
                comparison.get("alternative_track_id"), f"{comparison_field}.alternative_track_id"
            )
            if preferred == alternative:
                raise EvaluationError(f"{comparison_field} must compare two different Tracks")
            if not {preferred, alternative}.issubset(candidates):
                raise EvaluationError(f"{comparison_field} Tracks must be in the candidate pool")
            if not {preferred, alternative}.issubset(sample_ids):
                raise EvaluationError(f"{comparison_field} Tracks must be manually reviewed")
            comparisons.append(
                {
                    "preferred_track_id": preferred,
                    "alternative_track_id": alternative,
                    "reviewer": text(comparison.get("reviewer"), f"{comparison_field}.reviewer"),
                    "reviewed_at": text(
                        comparison.get("reviewed_at"), f"{comparison_field}.reviewed_at"
                    ),
                    "rationale": text(
                        comparison.get("rationale"), f"{comparison_field}.rationale"
                    ),
                }
            )
        cases.append(
            {
                "case_id": case_id,
                "genre_stratum": genre,
                "selection": normalized_selection,
                "current_track_id": current,
                "candidate_track_ids": candidates,
                "exclude_track_ids": exclusions,
                "feedback_ids": feedback_ids,
                "full_listen_ids": full_listen_ids,
                "mix_plays": mix_plays,
                "manual_comparisons": comparisons,
            }
        )

    # Holdout occurrences are disjoint so one global current-feedback row or
    # Full Listen cannot silently serve as both training and test data.
    for field in ("feedback_ids", "full_listen_ids"):
        seen: dict[int, str] = {}
        for case in cases:
            for row_id in case[field]:
                if row_id in seen:
                    raise EvaluationError(
                        f"{field} row {row_id} is reused by {seen[row_id]} and {case['case_id']}"
                    )
                seen[row_id] = case["case_id"]

    return {
        "schema_version": MANIFEST_SCHEMA,
        "sample": copy.deepcopy(sample),
        "ranking": {
            "user_id": user_id,
            "source_commit": source_commit,
            "expected_ranker_version": expected_ranker,
            "expected_feedback_ranker_version": expected_feedback_ranker,
            "binary_sha256": binary_sha256,
            "weights": normalized_weights,
        },
        "cases": cases,
        "sample_track_ids": tuple(sorted(sample_ids)),
        "genre_by_track": genre_by_track,
    }


def load_pre_registered_decision(path: Path) -> dict[str, Any]:
    raw = mapping(load_json(path), "decision")
    if raw.get("schema_version") != DECISION_SCHEMA:
        raise EvaluationError(f"decision.schema_version must be {DECISION_SCHEMA}")
    if raw.get("status") != "PRE_REGISTERED":
        raise EvaluationError(
            "decision.status must be PRE_REGISTERED before results; the PENDING template is not runnable"
        )
    threshold = mapping(raw.get("acceptance_threshold"), "acceptance_threshold")
    if threshold.get("status") != "PRE_REGISTERED":
        raise EvaluationError("acceptance_threshold.status must be PRE_REGISTERED before results")
    if threshold.get("primary_signal") != "explicit_feedback":
        raise EvaluationError("acceptance_threshold.primary_signal must be explicit_feedback")
    criteria = array(threshold.get("criteria"), "acceptance_threshold.criteria")
    if not criteria:
        raise EvaluationError("acceptance_threshold.criteria must be fixed before results")
    for index, value in enumerate(criteria):
        field = f"acceptance_threshold.criteria[{index}]"
        criterion = mapping(value, field)
        metric = text(criterion.get("metric"), f"{field}.metric")
        if metric not in SUPPORTED_CRITERION_METRICS:
            raise EvaluationError(f"{field}.metric is not a supported pre-registered metric: {metric}")
        operator = text(criterion.get("operator"), f"{field}.operator")
        if operator not in CRITERION_OPERATORS:
            raise EvaluationError(f"{field}.operator is not supported: {operator}")
        criterion_value = criterion.get("value")
        if (
            isinstance(criterion_value, bool)
            or not isinstance(criterion_value, (int, float))
            or not math.isfinite(float(criterion_value))
        ):
            raise EvaluationError(f"{field}.value must be a finite number")
        text(criterion.get("rationale"), f"{field}.rationale")
    criterion_metrics = {
        criterion["metric"] for criterion in criteria
    }
    for arm in EXPERIMENTAL_ARMS:
        manual_metric = f"arms.{arm}.manual_preferences.preferred_higher_rate"
        if manual_metric not in criterion_metrics:
            raise EvaluationError(
                f"acceptance_threshold.criteria must pre-register {manual_metric} "
                "for the manual listening assessment"
            )
        quality_prefixes = (
            f"arms.{arm}.explicit_feedback_primary.",
            f"{arm}_minus_current.explicit_feedback_primary.",
        )
        if not any(
            metric.startswith(quality_prefixes)
            for metric in criterion_metrics
        ):
            raise EvaluationError(
                f"acceptance_threshold.criteria must pre-register an explicit-feedback "
                f"quality criterion for {arm} or {arm}_minus_current"
            )
    text(threshold.get("rationale"), "acceptance_threshold.rationale")
    registration = mapping(raw.get("pre_registration"), "pre_registration")
    text(registration.get("registered_by"), "pre_registration.registered_by")
    text(registration.get("registered_at"), "pre_registration.registered_at")
    if registration.get("results_seen") is not False:
        raise EvaluationError("pre_registration.results_seen must be false")
    go_no_go = mapping(raw.get("go_no_go"), "go_no_go")
    if go_no_go.get("status") != "PENDING" or go_no_go.get("decision") is not None:
        raise EvaluationError("go_no_go must remain PENDING/null before results")
    return copy.deepcopy(raw)


@dataclass(frozen=True)
class ArmSpec:
    name: str
    data_dir: Path
    music_dir: Path
    scan_gate_dir: Path
    log_path: Path
    weights: Mapping[str, Any]
    sonic_weight: float
    binary_sha256: str | None = None
    embedding_weight: float = 0.0
    summary_weight: float = 0.0
    summary_weights: Mapping[str, float] = field(
        default_factory=lambda: dict(DEFAULT_SUMMARY_WEIGHTS)
    )


RankerFactory = Callable[[ArmSpec], Any]


def evaluation_arm_weights(weights: Mapping[str, Any]) -> dict[str, dict[str, float]]:
    """Return the exact sonic/embedding/summary tier for every evaluation arm."""

    return {
        "off": {"sonic": 0.0, "embedding": 0.0, "summary": 0.0},
        "current": {
            "sonic": weights["sonic_current"],
            "embedding": 0.0,
            "summary": 0.0,
        },
        "embedding": {
            "sonic": weights["sonic_current"],
            "embedding": weights["embedding"],
            "summary": 0.0,
        },
        "summary": {
            "sonic": weights["sonic_current"],
            "embedding": 0.0,
            "summary": weights["summary"],
        },
        "combined": {
            "sonic": weights["sonic_combined"],
            "embedding": weights["embedding"],
            "summary": weights["summary"],
        },
    }


def ranker_environment(
    weights: Mapping[str, Any],
    *,
    sonic_weight: float,
    embedding_weight: float = 0.0,
    summary_weight: float = 0.0,
    summary_weights: Mapping[str, float] | None = None,
) -> dict[str, str]:
    """Set every ranking weight explicitly; never inherit similarity settings."""

    subweights = summary_weights or DEFAULT_SUMMARY_WEIGHTS
    return {
        "MIX_GENRE_WEIGHT": str(weights["genre"]),
        "MIX_HISTORY_WEIGHT": str(weights["history"]),
        "MIX_SONIC_WEIGHT": str(sonic_weight),
        "MIX_EMBEDDING_WEIGHT": str(embedding_weight),
        "MIX_SUMMARY_WEIGHT": str(summary_weight),
        "MIX_SUMMARY_MFCC_WEIGHT": str(subweights["mfcc"]),
        "MIX_SUMMARY_CHROMA_WEIGHT": str(subweights["chroma"]),
        "MIX_SUMMARY_SPECTRAL_WEIGHT": str(subweights["spectral"]),
        "MIX_SUMMARY_RHYTHM_WEIGHT": str(subweights["rhythm"]),
        "MIX_DIVERSITY_WEIGHT": str(weights["diversity"]),
        "MIX_SIZE": str(TOP_K),
    }


def _one_row(connection: sqlite3.Connection, sql: str, parameters: Iterable[Any], field: str) -> sqlite3.Row:
    row = connection.execute(sql, tuple(parameters)).fetchone()
    if row is None:
        raise EvaluationError(f"{field} was not found")
    return row


def extract_holdout_labels(
    connection: sqlite3.Connection, manifest: Mapping[str, Any]
) -> dict[str, Any]:
    user_id = manifest["ranking"]["user_id"]
    host = _one_row(connection, "SELECT id, role FROM users WHERE id = ?", (user_id,), "ranking User")
    if host["role"] != "host":
        raise EvaluationError("ranking.user_id must identify the Host; the local endpoint ranks for the Host")
    sample_ids = set(manifest["sample_track_ids"])
    labels: dict[str, Any] = {}
    for case in manifest["cases"]:
        case_id = case["case_id"]
        candidate_ids = set(case["candidate_track_ids"])
        mix_listen_ids = {mix["full_listen_id"] for mix in case["mix_plays"]}
        feedback: list[dict[str, Any]] = []
        if case["feedback_ids"] and case["selection"]["kind"] != "track":
            raise EvaluationError(
                f"{case_id} explicit feedback context cannot be verified for Album/Mix selection; "
                "use a Track-selection case or collect a new reviewed context contract"
            )
        for feedback_id in case["feedback_ids"]:
            row = _one_row(
                connection,
                "SELECT * FROM recommendation_feedback WHERE id = ?",
                (feedback_id,),
                f"{case_id} feedback {feedback_id}",
            )
            if row["user_id"] != user_id:
                raise EvaluationError(f"{case_id} feedback {feedback_id} belongs to another User")
            if row["ranker_version"] != manifest["ranking"]["expected_feedback_ranker_version"]:
                raise EvaluationError(
                    f"{case_id} feedback {feedback_id} ranker version does not match the reviewed binary contract"
                )
            signal = row["signal"]
            if signal not in FEEDBACK_SIGNALS:
                raise EvaluationError(f"{case_id} feedback {feedback_id} has unknown signal {signal!r}")
            if row["anchor_track_id"] != case["current_track_id"]:
                raise EvaluationError(
                    f"{case_id} feedback {feedback_id} is not scoped to the case anchor; "
                    "refusing context-leaking labels"
                )
            track_id = row["track_id"]
            if track_id is not None:
                if track_id not in sample_ids or track_id not in candidate_ids:
                    raise EvaluationError(
                        f"{case_id} feedback Track {track_id} must be reviewed and in the candidate pool"
                    )
            elif row["source_track_id"] is not None and row["source_track_id"] not in sample_ids:
                raise EvaluationError(f"{case_id} Artist feedback source Track must be reviewed")
            feedback.append(
                {
                    "feedback_id": feedback_id,
                    "signal": signal,
                    "track_id": track_id,
                    "artist_id": row["artist_id"],
                    "source_track_id": row["source_track_id"],
                    "anchor_track_id": row["anchor_track_id"],
                    "context": row["context"],
                    "schema_version": row["schema_version"],
                    "ranker_version": row["ranker_version"],
                }
            )

        full_listens: list[dict[str, Any]] = []
        by_listen_id: dict[int, dict[str, Any]] = {}
        for listen_id in case["full_listen_ids"]:
            row = _one_row(
                connection,
                "SELECT f.*, s.selection_kind, s.selected_track_id, s.selected_album_id, "
                "s.selected_mix_id, s.starting_track_id "
                "FROM track_full_listens f JOIN playback_sessions s "
                "ON s.user_id = f.user_id AND s.id = f.session_id WHERE f.id = ?",
                (listen_id,),
                f"{case_id} Full Listen {listen_id}",
            )
            if row["user_id"] != user_id:
                raise EvaluationError(f"{case_id} Full Listen {listen_id} belongs to another User")
            if row["starting_track_id"] != case["current_track_id"]:
                raise EvaluationError(
                    f"{case_id} Full Listen {listen_id} starts from a different anchor"
                )
            selection = case["selection"]
            selected_id = row[f"selected_{selection['kind']}_id"]
            if listen_id not in mix_listen_ids and (
                row["selection_kind"] != selection["kind"] or selected_id != selection["id"]
            ):
                raise EvaluationError(
                    f"{case_id} Full Listen {listen_id} does not match the case selection context"
                )
            track_id = row["track_id"]
            if track_id not in sample_ids or track_id not in candidate_ids:
                raise EvaluationError(
                    f"{case_id} Full Listen Track {track_id} must be reviewed and in the candidate pool"
                )
            label = {
                "full_listen_id": listen_id,
                "track_id": track_id,
                "session_id": row["session_id"],
                "selection_kind": row["selection_kind"],
                "selected_track_id": row["selected_track_id"],
                "selected_album_id": row["selected_album_id"],
                "selected_mix_id": row["selected_mix_id"],
                "starting_track_id": row["starting_track_id"],
                "context_relation": (
                    "same_anchor_cross_selection_supporting_only"
                    if listen_id in mix_listen_ids
                    else "case_selection"
                ),
                "crossed_at": row["crossed_at"],
            }
            full_listens.append(label)
            by_listen_id[listen_id] = label

        mix_plays: list[dict[str, Any]] = []
        for mix in case["mix_plays"]:
            listen_id = mix["full_listen_id"]
            listen = by_listen_id[listen_id]
            if listen["selection_kind"] != "mix" or listen["selected_mix_id"] != mix["mix_id"]:
                raise EvaluationError(
                    f"{case_id} Full Listen {listen_id} is not attributed to the selected Mix"
                )
            if listen["session_id"] != mix["session_id"]:
                raise EvaluationError(f"{case_id} Mix Play Session ID does not match its Full Listen")
            membership = connection.execute(
                "SELECT 1 FROM mix_tracks WHERE mix_id = ? AND track_id = ?",
                (mix["mix_id"], listen["track_id"]),
            ).fetchone()
            if membership is None:
                raise EvaluationError(
                    f"{case_id} Mix Play Track {listen['track_id']} is not a member of Mix {mix['mix_id']}"
                )
            mix_plays.append({**listen, "mix_id": mix["mix_id"]})

        labels[case_id] = {
            "explicit_feedback": feedback,
            # Mix Plays are kept out of the general Full Listen metric so the
            # same occurrence is not presented as independent evidence twice.
            "full_listens": [
                listen for listen in full_listens if listen["full_listen_id"] not in mix_listen_ids
            ],
            "mix_plays": mix_plays,
            "mix_play_full_listen_ids": sorted(mix_listen_ids),
            "manual_comparisons": copy.deepcopy(case["manual_comparisons"]),
        }
    return labels


def frozen_source_state(path: Path) -> dict[str, Any]:
    """Require a checkpointed disposable source, including absent WAL sidecars."""

    state: dict[str, Any] = {"sha256": sha256_file(path)}
    for suffix in ("-wal", "-shm"):
        sidecar = Path(str(path) + suffix)
        state[suffix] = {"present": sidecar.exists(), "sha256": None}
        if sidecar.exists():
            raise EvaluationError(
                f"source DB sidecar {sidecar.name} is present; provide a checkpointed, "
                "consistent disposable backup with no active WAL writer"
            )
    return state


def freeze_source(source_path: Path, snapshot_path: Path) -> tuple[dict[str, Any], str]:
    before = frozen_source_state(source_path)
    # The no-sidecar/no-active-writer precondition makes an immutable backup
    # appropriate and prevents SQLite from creating WAL/SHM files on open.
    source = sqlite3.connect(
        source_path.resolve(strict=True).as_uri() + "?mode=ro&immutable=1", uri=True
    )
    try:
        source.execute("PRAGMA query_only = ON")
        snapshot_path.parent.mkdir(parents=True, exist_ok=True)
        destination = sqlite3.connect(snapshot_path)
        try:
            source.backup(destination)
            destination.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchall()
            mode = destination.execute("PRAGMA journal_mode=DELETE").fetchone()[0]
            if str(mode).lower() != "delete":
                raise EvaluationError(f"could not force snapshot journal mode to DELETE: {mode}")
        finally:
            destination.close()
    finally:
        source.close()
    for suffix in ("-wal", "-shm"):
        if Path(str(snapshot_path) + suffix).exists():
            raise EvaluationError(f"frozen snapshot sidecar {suffix} remains")
    after = frozen_source_state(source_path)
    if after != before:
        raise EvaluationError("source DB state changed while creating the frozen snapshot")
    return before, sha256_file(snapshot_path)


def copy_and_holdout(
    snapshot_path: Path, base_path: Path, arm_paths: Mapping[str, Path], holdout: Mapping[str, set[int]]
) -> str:
    # The snapshot is closed and immutable, so a byte copy cannot observe a
    # different WAL generation from the one used to extract labels.
    base_path.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(snapshot_path, base_path)
    base = sqlite3.connect(base_path)
    try:
        mode = base.execute("PRAGMA journal_mode=DELETE").fetchone()[0]
        if str(mode).lower() != "delete":
            raise EvaluationError(f"could not force ranking-base journal mode to DELETE: {mode}")
        base.execute("PRAGMA foreign_keys = ON")
        base.execute("BEGIN IMMEDIATE")
        for row_id in sorted(holdout["feedback_ids"]):
            cursor = base.execute("DELETE FROM recommendation_feedback WHERE id = ?", (row_id,))
            if cursor.rowcount != 1:
                raise EvaluationError(f"failed to remove held-out feedback row {row_id}")
        for row_id in sorted(holdout["full_listen_ids"]):
            cursor = base.execute("DELETE FROM track_full_listens WHERE id = ?", (row_id,))
            if cursor.rowcount != 1:
                raise EvaluationError(f"failed to remove held-out Full Listen row {row_id}")
        base.commit()
        for table, column, ids in (
            ("recommendation_feedback", "id", holdout["feedback_ids"]),
            ("track_full_listens", "id", holdout["full_listen_ids"]),
        ):
            for row_id in ids:
                if base.execute(f"SELECT 1 FROM {table} WHERE {column} = ?", (row_id,)).fetchone():
                    raise EvaluationError(f"held-out row {table}.{column}={row_id} remains visible")
    except BaseException:
        base.rollback()
        raise
    finally:
        base.close()
    for suffix in ("-wal", "-shm"):
        if Path(str(base_path) + suffix).exists():
            raise EvaluationError(f"ranking base sidecar {suffix} remains; refusing inconsistent copies")
    for arm_path in arm_paths.values():
        arm_path.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(base_path, arm_path)
    hashes = {sha256_file(base_path), *(sha256_file(path) for path in arm_paths.values())}
    if len(hashes) != 1:
        raise EvaluationError("prepared DB copies are not byte-identical")
    return hashes.pop()


def _parse_genre_scores(value: str | None) -> tuple[dict[str, Any], int, bool, str | None]:
    parsed, error = parse_database_json(value)
    if error is not None:
        return {}, 0, False, error
    if not isinstance(parsed, dict):
        return {}, 0, False, "genre_scores_json is not an object"
    valid_values = all(
        isinstance(key, str)
        and bool(key)
        and isinstance(score, (int, float))
        and not isinstance(score, bool)
        and math.isfinite(float(score))
        and 0.0 <= float(score) <= 1.0
        for key, score in parsed.items()
    )
    valid_87 = len(parsed) == 87 and valid_values
    issue = None
    if parsed and not valid_values:
        issue = "genre scores contain a non-finite or out-of-range value"
    elif parsed and len(parsed) != 87:
        issue = f"expected 87 independent genre scores, found {len(parsed)}"
    return parsed, len(parsed), valid_87, issue


def _model_provenance(value: str | None) -> tuple[dict[str, Any], list[str]]:
    parsed, error = parse_database_json(value)
    issues = [error] if error else []
    if not isinstance(parsed, dict):
        return {}, issues or ["provenance_json is not an object"]
    models = parsed.get("models") if isinstance(parsed.get("models"), dict) else {}
    result: dict[str, Any] = {
        "analyzer": parsed.get("analyzer") if isinstance(parsed.get("analyzer"), dict) else {},
        "runtime": parsed.get("runtime") if isinstance(parsed.get("runtime"), dict) else {},
        "models": {},
    }
    for role in ("embedding", "classifier"):
        model = models.get(role) if isinstance(models.get(role), dict) else {}
        sha256 = model.get("sha256")
        if not isinstance(sha256, str) or not HEX_SHA256.fullmatch(sha256):
            issues.append(f"missing or invalid {role} model SHA-256")
            sha256 = None
        result["models"][role] = {
            "name": model.get("name"),
            "version": model.get("version"),
            "sha256": sha256,
        }
    return result, issues


def _finite_number(value: Any) -> bool:
    return (
        not isinstance(value, bool)
        and isinstance(value, (int, float))
        and math.isfinite(float(value))
    )


def _finite_value(value: Any) -> int | float | None:
    return value if _finite_number(value) else None


def _finite_array(value: Any) -> bool:
    return (
        isinstance(value, list)
        and bool(value)
        and all(_finite_number(item) for item in value)
    )


def _float32_values(values: Any) -> tuple[float, ...] | None:
    """Mirror Rust's f64-as-f32 conversion for production HPCP comparisons."""

    if not isinstance(values, list) or not values:
        return None
    try:
        packed = struct.pack(f"<{len(values)}f", *values)
        converted = struct.unpack(f"<{len(values)}f", packed)
    except (OverflowError, struct.error, TypeError, ValueError):
        return None
    return converted if all(math.isfinite(value) for value in converted) else None


def _summary_path(value: Any, path: tuple[str, ...]) -> Any:
    current = value
    for component in path:
        if not isinstance(current, dict) or component not in current:
            return None
        current = current[component]
    return current


def similarity_input_metrics(
    entry: Mapping[str, Any], embedding_model_sha256: Any
) -> dict[str, Any]:
    """Measure valid per-track inputs; pair comparability is evaluated separately."""

    issues: list[str] = []
    raw_embedding = entry.get("mean_embedding")
    embedding_valid = False
    if raw_embedding is not None:
        if not isinstance(raw_embedding, bytes) or len(raw_embedding) != MEAN_EMBEDDING_BYTES:
            issues.append("mean_embedding must be a 5120-byte float32 BLOB")
        else:
            values = struct.unpack("<1280f", raw_embedding)
            if not all(math.isfinite(value) for value in values):
                issues.append("mean_embedding contains a non-finite value")
            elif not any(value != 0.0 for value in values):
                issues.append("mean_embedding is zero and receives neutral similarity")
            elif not isinstance(embedding_model_sha256, str) or not HEX_SHA256.fullmatch(
                embedding_model_sha256
            ):
                issues.append("mean_embedding has no valid embedding model SHA-256")
            else:
                embedding_valid = True

    raw_summary = entry.get("music_extractor_summary_json")
    parsed_summary, summary_error = parse_database_json(raw_summary)
    if summary_error is not None:
        issues.append(f"music_extractor_summary_json is invalid: {summary_error}")
        parsed_summary = None
    mfcc_values = _summary_path(parsed_summary, ("lowlevel", "mfcc", "mean"))
    chroma_values = _summary_path(parsed_summary, ("tonal", "hpcp", "mean"))
    mfcc_array = _finite_array(mfcc_values)
    chroma_array = _finite_array(chroma_values)
    chroma_float32 = _float32_values(chroma_values) if chroma_array else None
    chroma_nonzero = bool(
        chroma_float32 and any(value != 0 for value in chroma_float32)
    )
    spectral_centroid = _finite_value(
        _summary_path(parsed_summary, ("lowlevel", "spectral_centroid", "mean"))
    )
    spectral_rolloff = _finite_value(
        _summary_path(parsed_summary, ("lowlevel", "spectral_rolloff", "mean"))
    )
    bpm = _finite_value(_summary_path(parsed_summary, ("rhythm", "bpm")))
    danceability = _finite_value(
        _summary_path(parsed_summary, ("rhythm", "danceability"))
    )
    subsignals = {
        "mfcc": mfcc_array,
        "chroma": chroma_array and chroma_nonzero,
        "spectral": spectral_centroid is not None or spectral_rolloff is not None,
        "rhythm": bpm is not None or danceability is not None,
    }
    if chroma_array and not chroma_nonzero:
        issues.append("chroma/HPCP is zero or non-finite after float32 conversion")
    if raw_summary is not None and not any(subsignals.values()):
        issues.append("music_extractor_summary_json has no usable similarity sub-signals")
    return {
        "mean_embedding_valid": embedding_valid,
        "embedding_model_sha256": embedding_model_sha256 if embedding_valid else None,
        "music_extractor_summary_valid": any(subsignals.values()),
        "summary_subsignals": subsignals,
        "summary_pair_features": {
            "mfcc_dimensions": len(mfcc_values) if mfcc_array else None,
            "chroma_dimensions": len(chroma_values) if chroma_array else None,
            "chroma_nonzero": chroma_nonzero,
            "spectral_centroid": spectral_centroid,
            "spectral_rolloff": spectral_rolloff,
            "bpm": bpm,
            "danceability": danceability,
        },
        "similarity_issues": issues,
    }


def similarity_pair_counts(
    anchor: Mapping[str, Any], candidates: Iterable[Mapping[str, Any]]
) -> dict[str, int]:
    """Count anchor/candidate pairs production can compare without neutral fallback."""

    anchor_summary = anchor.get("summary_pair_features", {})

    def embedding_pair(candidate: Mapping[str, Any]) -> bool:
        return bool(
            anchor.get("mean_embedding_valid")
            and candidate.get("mean_embedding_valid")
            and anchor.get("embedding_model_sha256")
            == candidate.get("embedding_model_sha256")
        )

    def vector_pair(candidate: Mapping[str, Any], field: str) -> bool:
        other = candidate.get("summary_pair_features", {})
        dimensions = anchor_summary.get(f"{field}_dimensions")
        if dimensions is None or dimensions != other.get(f"{field}_dimensions"):
            return False
        return field != "chroma" or bool(
            anchor_summary.get("chroma_nonzero") and other.get("chroma_nonzero")
        )

    def scalar_pair(candidate: Mapping[str, Any], field: str) -> bool:
        return (
            anchor_summary.get(field) is not None
            and candidate.get("summary_pair_features", {}).get(field) is not None
        )

    counts = {field: 0 for field in SIMILARITY_PAIR_FIELDS}
    for candidate in candidates:
        components = {
            "mean_embedding": embedding_pair(candidate),
            "summary_mfcc": vector_pair(candidate, "mfcc"),
            "summary_chroma": vector_pair(candidate, "chroma"),
            "summary_spectral_centroid": scalar_pair(candidate, "spectral_centroid"),
            "summary_spectral_rolloff": scalar_pair(candidate, "spectral_rolloff"),
            "summary_bpm": scalar_pair(candidate, "bpm"),
            "summary_danceability": scalar_pair(candidate, "danceability"),
        }
        for field, comparable in components.items():
            counts[field] += comparable
        counts["music_extractor_summary_fully_comparable"] += all(
            comparable
            for field, comparable in components.items()
            if field != "mean_embedding"
        )
    return counts


def load_track_metadata(connection: sqlite3.Connection, track_ids: Iterable[int]) -> dict[int, dict[str, Any]]:
    ids = sorted(set(track_ids))
    metadata: dict[int, dict[str, Any]] = {}
    similarity_columns = similarity_select_sql(connection)
    for offset in range(0, len(ids), 200):
        chunk = ids[offset : offset + 200]
        if not chunk:
            continue
        placeholders = ",".join("?" for _ in chunk)
        rows = connection.execute(
            "SELECT t.id, t.title, t.album_id, a.title AS album_title, "
            "a.album_artist_id, ar.name AS album_artist_name, t.preferred_media_file_id, "
            "preferred.id AS playable_media_file_id, "
            "e.analyzer_name, e.analyzer_version, e.model_version, "
            "e.source_media_file_id AS enrichment_source_media_file_id, e.source_sha256, "
            "e.bpm, e.musical_key, e.energy, e.lufs, e.genre_scores_json, e.provenance_json, "
            f"{similarity_columns} "
            "FROM tracks t JOIN albums a ON a.id = t.album_id "
            "JOIN artists ar ON ar.id = a.album_artist_id "
            "LEFT JOIN media_files preferred ON preferred.id = t.preferred_media_file_id "
            "AND preferred.track_id = t.id "
            "LEFT JOIN track_enrichment e ON e.track_id = t.id "
            f"WHERE t.id IN ({placeholders})",
            chunk,
        ).fetchall()
        for row in rows:
            metadata[row["id"]] = dict(row)
    missing = set(ids) - set(metadata)
    if missing:
        raise EvaluationError(f"sample Track IDs are missing from the Library: {sorted(missing)}")

    for offset in range(0, len(ids), 200):
        chunk = ids[offset : offset + 200]
        if not chunk:
            continue
        placeholders = ",".join("?" for _ in chunk)
        relations = connection.execute(
            "SELECT ta.track_id, ta.artist_id, ar.name, ta.position "
            "FROM track_artists ta JOIN artists ar ON ar.id = ta.artist_id "
            f"WHERE ta.track_id IN ({placeholders}) "
            "ORDER BY ta.track_id, ta.position, ar.name",
            chunk,
        ).fetchall()
        for row in relations:
            entry = metadata[row["track_id"]]
            entry.setdefault("credited_artists", []).append(
                {"artist_id": row["artist_id"], "name": row["name"], "position": row["position"]}
            )
    for track_id, entry in metadata.items():
        credited = entry.pop("credited_artists", [])
        if credited:
            entry["artist_ids"] = [artist["artist_id"] for artist in credited]
            entry["artist_names"] = [artist["name"] for artist in credited]
        else:
            entry["artist_ids"] = [entry["album_artist_id"]]
            entry["artist_names"] = [entry["album_artist_name"]]
        entry["playable"] = entry["playable_media_file_id"] is not None
        entry["enrichment_present"] = entry["analyzer_name"] is not None
        entry["current_enrichment"] = bool(
            entry["playable"]
            and entry["enrichment_present"]
            and entry["enrichment_source_media_file_id"] == entry["preferred_media_file_id"]
        )
        entry["stale_enrichment"] = bool(
            entry["playable"] and entry["enrichment_present"] and not entry["current_enrichment"]
        )
        entry["low_level"] = {
            field: entry[field] if entry["current_enrichment"] else None for field in LOW_LEVEL_FIELDS
        }
        entry["missing_low_level"] = [
            field
            for field in LOW_LEVEL_FIELDS
            if entry["low_level"][field] is None
            or (
                field != "musical_key"
                and (
                    not isinstance(entry["low_level"][field], (int, float))
                    or not math.isfinite(float(entry["low_level"][field]))
                )
            )
            or (field == "musical_key" and not str(entry["low_level"][field] or "").strip())
        ]
        genre_scores, class_count, valid_87, genre_issue = _parse_genre_scores(
            entry["genre_scores_json"] if entry["current_enrichment"] else None
        )
        entry["genre_scores"] = genre_scores if entry["current_enrichment"] else {}
        entry["genre_class_count"] = class_count if entry["current_enrichment"] else 0
        entry["genre_valid_87"] = valid_87 if entry["current_enrichment"] else False
        entry["genre_issue"] = genre_issue
        provenance, provenance_issues = _model_provenance(
            entry["provenance_json"] if entry["current_enrichment"] else None
        )
        entry["model_provenance"] = provenance if entry["current_enrichment"] else {}
        entry["provenance_issues"] = provenance_issues if entry["current_enrichment"] else []
        similarity_entry = dict(entry)
        if not entry["current_enrichment"]:
            similarity_entry["mean_embedding"] = None
            similarity_entry["music_extractor_summary_json"] = None
        embedding_sha256 = provenance.get("models", {}).get("embedding", {}).get("sha256")
        entry.update(
            similarity_input_metrics(
                similarity_entry,
                embedding_sha256 if entry["current_enrichment"] else None,
            )
        )
    return metadata


def new_coverage() -> dict[str, Any]:
    return {
        "total_tracks": 0,
        "playable_tracks": 0,
        "current_enrichment": 0,
        "stale_enrichment": 0,
        "descriptor_covered": {field: 0 for field in LOW_LEVEL_FIELDS},
        "genre_any_scores": 0,
        "genre_valid_87": 0,
        "genre_invalid_or_incomplete": 0,
        "similarity_covered": {
            "mean_embedding": 0,
            "music_extractor_summary": 0,
        },
        "summary_subsignal_covered": {field: 0 for field in SUMMARY_SUBSIGNAL_FIELDS},
        "issues": [],
    }


def update_coverage(coverage: dict[str, Any], entry: Mapping[str, Any]) -> None:
    coverage["total_tracks"] += 1
    if not entry["playable"]:
        return
    coverage["playable_tracks"] += 1
    if entry["stale_enrichment"]:
        coverage["stale_enrichment"] += 1
    if not entry["current_enrichment"]:
        return
    coverage["current_enrichment"] += 1
    for field in LOW_LEVEL_FIELDS:
        if field not in entry["missing_low_level"]:
            coverage["descriptor_covered"][field] += 1
    if entry["genre_class_count"] > 0:
        coverage["genre_any_scores"] += 1
    if entry["genre_valid_87"]:
        coverage["genre_valid_87"] += 1
    else:
        coverage["genre_invalid_or_incomplete"] += 1
    for signal, field in (
        ("mean_embedding", "mean_embedding_valid"),
        ("music_extractor_summary", "music_extractor_summary_valid"),
    ):
        if entry.get(field, False):
            coverage["similarity_covered"][signal] += 1
    for field, covered in entry.get(
        "summary_subsignals", {field: False for field in SUMMARY_SUBSIGNAL_FIELDS}
    ).items():
        if covered:
            coverage["summary_subsignal_covered"][field] += 1
    if entry.get("genre_issue"):
        coverage["issues"].append({"track_id": entry["id"], "issue": entry["genre_issue"]})
    for issue in entry.get("provenance_issues", []):
        coverage["issues"].append({"track_id": entry["id"], "issue": issue})
    for issue in entry.get("similarity_issues", []):
        coverage["issues"].append({"track_id": entry["id"], "issue": issue})


def finish_coverage(coverage: dict[str, Any]) -> dict[str, Any]:
    playable = coverage["playable_tracks"]
    coverage["current_enrichment_coverage_percent"] = (
        100.0 * coverage["current_enrichment"] / playable if playable else None
    )
    coverage["missing_current_enrichment"] = playable - coverage["current_enrichment"]
    coverage["low_level_descriptors"] = {}
    for field in LOW_LEVEL_FIELDS:
        covered = coverage["descriptor_covered"][field]
        coverage["low_level_descriptors"][field] = {
            "covered": covered,
            "missing": playable - covered,
            "coverage_percent": 100.0 * covered / playable if playable else None,
        }
    coverage["experimental_87_class_genre_inference"] = {
        "any_scores": coverage["genre_any_scores"],
        "valid_87_class_scores": coverage["genre_valid_87"],
        "invalid_or_incomplete": coverage["genre_invalid_or_incomplete"],
        "valid_coverage_percent": 100.0 * coverage["genre_valid_87"] / playable if playable else None,
        "semantics": "experimental independent multi-label sigmoid scores; not low-level descriptors or ground truth",
    }
    coverage["similarity_signals"] = {}
    for signal in ("mean_embedding", "music_extractor_summary"):
        covered = coverage["similarity_covered"][signal]
        coverage["similarity_signals"][signal] = {
            "covered": covered,
            "missing": playable - covered,
            "coverage_percent": 100.0 * covered / playable if playable else None,
        }
    coverage["similarity_signals"]["summary_subsignals"] = {}
    for field in SUMMARY_SUBSIGNAL_FIELDS:
        covered = coverage["summary_subsignal_covered"][field]
        coverage["similarity_signals"]["summary_subsignals"][field] = {
            "covered": covered,
            "missing": playable - covered,
            "coverage_percent": 100.0 * covered / playable if playable else None,
        }
    coverage["issue_count_before_truncation"] = len(coverage["issues"])
    coverage["issues"] = coverage["issues"][:100]
    return coverage


def library_coverage(connection: sqlite3.Connection) -> dict[str, Any]:
    coverage = new_coverage()
    logical_track_count = connection.execute("SELECT COUNT(*) FROM tracks").fetchone()[0]
    rows = connection.execute(
        "SELECT t.id, t.preferred_media_file_id, preferred.id AS playable_media_file_id, "
        "e.analyzer_name, e.source_media_file_id AS enrichment_source_media_file_id, "
        "e.bpm, e.musical_key, e.energy, e.lufs, e.genre_scores_json, e.provenance_json, "
        f"{similarity_select_sql(connection)} "
        "FROM tracks t JOIN media_files preferred ON preferred.id = t.preferred_media_file_id "
        "AND preferred.track_id = t.id LEFT JOIN track_enrichment e ON e.track_id = t.id"
    )
    for row in rows:
        entry = dict(row)
        entry["playable"] = True
        entry["enrichment_present"] = entry["analyzer_name"] is not None
        entry["current_enrichment"] = bool(
            entry["enrichment_present"]
            and entry["enrichment_source_media_file_id"] == entry["preferred_media_file_id"]
        )
        entry["stale_enrichment"] = entry["enrichment_present"] and not entry["current_enrichment"]
        entry["low_level"] = {
            field: entry[field] if entry["current_enrichment"] else None for field in LOW_LEVEL_FIELDS
        }
        entry["missing_low_level"] = [
            field
            for field in LOW_LEVEL_FIELDS
            if entry["low_level"][field] is None
            or (
                field != "musical_key"
                and (
                    not isinstance(entry["low_level"][field], (int, float))
                    or not math.isfinite(float(entry["low_level"][field]))
                )
            )
            or (field == "musical_key" and not str(entry["low_level"][field] or "").strip())
        ]
        _, class_count, valid_87, issue = _parse_genre_scores(
            entry["genre_scores_json"] if entry["current_enrichment"] else None
        )
        entry["genre_class_count"] = class_count if entry["current_enrichment"] else 0
        entry["genre_valid_87"] = valid_87 if entry["current_enrichment"] else False
        entry["genre_issue"] = issue
        # Whole-Library coverage deliberately does not retain or report model
        # provenance for every row. Evaluated-pool provenance is collected from
        # load_track_metadata instead.
        entry["provenance_issues"] = []
        provenance, _ = _model_provenance(
            entry["provenance_json"] if entry["current_enrichment"] else None
        )
        similarity_entry = dict(entry)
        if not entry["current_enrichment"]:
            similarity_entry["mean_embedding"] = None
            similarity_entry["music_extractor_summary_json"] = None
        embedding_sha256 = provenance.get("models", {}).get("embedding", {}).get("sha256")
        entry.update(
            similarity_input_metrics(
                similarity_entry,
                embedding_sha256 if entry["current_enrichment"] else None,
            )
        )
        update_coverage(coverage, entry)
    coverage["total_tracks"] = logical_track_count
    return finish_coverage(coverage)


def collect_model_provenance(metadata: Mapping[int, Mapping[str, Any]]) -> dict[str, Any]:
    grouped: dict[str, dict[str, Any]] = {}
    for track_id, entry in metadata.items():
        if not entry["current_enrichment"]:
            continue
        provenance = entry["model_provenance"]
        sql_identity = {
            "analyzer_name": entry["analyzer_name"],
            "analyzer_version": entry["analyzer_version"],
            "model_version": entry["model_version"],
        }
        issues = set(entry["provenance_issues"])
        json_analyzer = provenance.get("analyzer", {})
        if json_analyzer.get("name") not in (None, sql_identity["analyzer_name"]):
            issues.add("SQL analyzer_name conflicts with provenance_json")
        if json_analyzer.get("version") not in (None, sql_identity["analyzer_version"]):
            issues.add("SQL analyzer_version conflicts with provenance_json")
        classifier_version = provenance.get("models", {}).get("classifier", {}).get("version")
        if (
            classifier_version is not None
            and sql_identity["model_version"] is not None
            and classifier_version != sql_identity["model_version"]
        ):
            issues.add("SQL model_version conflicts with classifier provenance")
        identity = {"sql": sql_identity, "provenance": provenance}
        key = sha256_bytes(canonical_json(identity))
        group = grouped.setdefault(
            key,
            {
                "sql_identity": sql_identity,
                "provenance": provenance,
                "track_ids": [],
                "issues": set(),
            },
        )
        group["track_ids"].append(track_id)
        group["issues"].update(issues)
    records = []
    for group in grouped.values():
        records.append(
            {
                "sql_identity": group["sql_identity"],
                "analyzer": group["provenance"].get("analyzer", {}),
                "runtime": group["provenance"].get("runtime", {}),
                "models": group["provenance"].get("models", {}),
                "track_count": len(group["track_ids"]),
                "track_ids": sorted(group["track_ids"]),
                "issues": sorted(group["issues"]),
            }
        )
    records.sort(key=lambda record: canonical_json(record))
    return {
        "status": "RECORDED_FROM_CURRENT_ENRICHMENT" if records else "UNAVAILABLE_NO_CURRENT_ENRICHMENT",
        "scope": "current Preferred Media File Enrichment in evaluated anchor/candidate pools",
        "records": records,
        "note": "SQL versions and hashes are read from evaluated DB provenance; pinned documentation values are never substituted.",
    }


def _context_ids(connection: sqlite3.Connection, case: Mapping[str, Any], user_id: int) -> set[int]:
    selection = case["selection"]
    current = case["current_track_id"]
    if selection["kind"] == "track":
        if selection["id"] != current:
            raise EvaluationError(f"{case['case_id']} Track selection must equal its current Track")
        return {current}
    if selection["kind"] == "album":
        album_id = selection["id"]
        row = _one_row(
            connection,
            "SELECT album_id FROM tracks WHERE id = ?",
            (current,),
            f"{case['case_id']} anchor",
        )
        if row["album_id"] != album_id:
            raise EvaluationError(f"{case['case_id']} anchor does not belong to the selected Album")
        return {
            row[0]
            for row in connection.execute("SELECT id FROM tracks WHERE album_id = ?", (album_id,))
        }
    mix_id = selection["id"]
    mix = _one_row(
        connection,
        "SELECT id FROM mixes WHERE id = ? AND user_id = ?",
        (mix_id, user_id),
        f"{case['case_id']} Mix",
    )
    del mix
    members = {
        row[0] for row in connection.execute("SELECT track_id FROM mix_tracks WHERE mix_id = ?", (mix_id,))
    }
    if current not in members:
        raise EvaluationError(f"{case['case_id']} anchor does not belong to the selected Mix")
    return members


def build_case_requests(
    connection: sqlite3.Connection,
    manifest: Mapping[str, Any],
    metadata: Mapping[int, Mapping[str, Any]],
) -> dict[str, dict[str, Any]]:
    user_id = manifest["ranking"]["user_id"]
    all_playable = {
        row[0]
        for row in connection.execute(
            "SELECT t.id FROM tracks t JOIN media_files preferred "
            "ON preferred.id = t.preferred_media_file_id AND preferred.track_id = t.id"
        )
    }
    negative_tracks = {
        row[0]
        for row in connection.execute(
            "SELECT track_id FROM recommendation_feedback "
            "WHERE user_id = ? AND signal IN ('dislike', 'not_interested') AND track_id IS NOT NULL",
            (user_id,),
        )
    }
    excluded_artists = {
        row[0]
        for row in connection.execute(
            "SELECT artist_id FROM recommendation_feedback "
            "WHERE user_id = ? AND signal = 'exclude_artist' AND artist_id IS NOT NULL",
            (user_id,),
        )
    }
    requests: dict[str, dict[str, Any]] = {}
    for case in manifest["cases"]:
        case_id = case["case_id"]
        current = case["current_track_id"]
        candidates = set(case["candidate_track_ids"])
        if current not in all_playable or not candidates.issubset(all_playable):
            raise EvaluationError(f"{case_id} anchor and candidates must all be playable")
        context = _context_ids(connection, case, user_id)
        if candidates.intersection(context):
            raise EvaluationError(f"{case_id} candidate pool contains selected context Tracks")
        ineligible = {
            track_id
            for track_id in candidates
            if track_id in negative_tracks
            or excluded_artists.intersection(metadata[track_id]["artist_ids"])
        }
        if ineligible:
            raise EvaluationError(
                f"{case_id} candidate pool contains Tracks excluded by training feedback: {sorted(ineligible)}; "
                "hold out those labels or correct the reviewed pool"
            )
        # Bound the scored/returned pool without changing production ranking:
        # all Tracks outside the explicit reviewed pool are request exclusions.
        # The endpoint still loads every playable row before its own context
        # and feedback filtering; DB I/O and memory are not bounded here.
        effective_exclusions = sorted((all_playable - candidates - {current}) | set(case["exclude_track_ids"]))
        requests[case_id] = {
            "selection": copy.deepcopy(case["selection"]),
            "current_track_id": current,
            "exclude_track_ids": effective_exclusions,
            "limit": None,
        }
    return requests


def derive_label_sets(
    case: Mapping[str, Any], labels: Mapping[str, Any], metadata: Mapping[int, Mapping[str, Any]]
) -> dict[str, Any]:
    candidates = set(case["candidate_track_ids"])
    positive: set[int] = set()
    negative: set[int] = set()
    for feedback in labels["explicit_feedback"]:
        signal = feedback["signal"]
        if signal == "like" and feedback["track_id"] is not None:
            positive.add(feedback["track_id"])
        elif signal in {"dislike", "not_interested"} and feedback["track_id"] is not None:
            negative.add(feedback["track_id"])
        elif signal == "exclude_artist" and feedback["artist_id"] is not None:
            negative.update(
                track_id
                for track_id in candidates
                if feedback["artist_id"] in metadata[track_id]["artist_ids"]
            )
    if positive.intersection(negative):
        raise EvaluationError(
            f"{case['case_id']} has contradictory positive and negative explicit labels for "
            f"Tracks {sorted(positive.intersection(negative))}"
        )
    return {
        "explicit_positive_track_ids": sorted(positive),
        "explicit_negative_track_ids": sorted(negative),
        "full_listen_track_ids": sorted({row["track_id"] for row in labels["full_listens"]}),
        "mix_play_track_ids": sorted({row["track_id"] for row in labels["mix_plays"]}),
        "explicit_feedback_label_row_count": len(labels["explicit_feedback"]),
        "full_listen_label_row_count": len(labels["full_listens"]),
        "mix_play_label_row_count": len(labels["mix_plays"]),
        "manual_comparison_label_row_count": len(labels["manual_comparisons"]),
        "metric_unit": "unique Track IDs; label row counts are reported separately",
    }


def evaluation_label_track_ids(
    case: Mapping[str, Any], labels: Mapping[str, Any], derived: Mapping[str, Any]
) -> set[int]:
    track_ids = set(derived["explicit_positive_track_ids"])
    track_ids.update(derived["explicit_negative_track_ids"])
    track_ids.update(derived["full_listen_track_ids"])
    track_ids.update(derived["mix_play_track_ids"])
    track_ids.update(
        track_id
        for comparison in labels[case["case_id"]]["manual_comparisons"]
        for track_id in (
            comparison["preferred_track_id"],
            comparison["alternative_track_id"],
        )
    )
    return track_ids


def validate_track_disjoint_history(
    connection: sqlite3.Connection,
    manifest: Mapping[str, Any],
    labels: Mapping[str, Any],
    derived_labels: Mapping[str, Any],
) -> None:
    """Reject residual history for any Track used as an evaluation label."""

    user_id = manifest["ranking"]["user_id"]
    for case in manifest["cases"]:
        case_id = case["case_id"]
        labeled_tracks = evaluation_label_track_ids(
            case, labels, derived_labels[case_id]
        )
        for track_id in sorted(labeled_tracks):
            remaining = [
                row[0]
                for row in connection.execute(
                    "SELECT id FROM track_full_listens WHERE user_id = ? AND track_id = ? ORDER BY id",
                    (user_id, track_id),
                )
            ]
            if remaining:
                raise EvaluationError(
                    f"{case_id} labeled Track {track_id} has remaining Full Listen rows {remaining} "
                    "after automatic history-only holdout expansion"
                )


def prepare_evaluation(
    manifest: Mapping[str, Any], source_path: Path, output_dir: Path, music_dir: Path
) -> dict[str, Any]:
    if source_path.is_symlink():
        raise EvaluationError("source DB symlinks are forbidden; use a real disposable copy")
    source_path = source_path.resolve(strict=True)
    output_dir = output_dir.resolve()
    music_dir = music_dir.resolve(strict=True)
    if not source_path.is_file() or not music_dir.is_dir():
        raise EvaluationError("source DB must be a file and Music must be a directory")
    if not is_within(source_path, SAFE_TEMP_ROOT) or not is_within(output_dir, SAFE_TEMP_ROOT):
        raise EvaluationError("source DB and output directory must be under /tmp/opencode")
    if output_dir.exists():
        raise EvaluationError("output directory must not exist; choose a unique disposable path")
    if is_within(output_dir, music_dir) or is_within(music_dir, output_dir):
        raise EvaluationError("output directory and Music directory must not contain one another")
    output_dir.mkdir(parents=True, exist_ok=False)
    snapshot_path = output_dir / "prepared" / "source-snapshot.db"
    source_state_before, source_snapshot_sha256 = freeze_source(source_path, snapshot_path)
    source_hash_before = source_state_before["sha256"]
    sample_ids = set(manifest["sample_track_ids"])
    snapshot = read_only_connection(snapshot_path)
    try:
        labels = extract_holdout_labels(snapshot, manifest)
        metadata = load_track_metadata(snapshot, sample_ids)
        derived_labels: dict[str, Any] = {}
        labeled_tracks: set[int] = set()
        for case in manifest["cases"]:
            case_id = case["case_id"]
            derived_labels[case_id] = derive_label_sets(
                case, labels[case_id], metadata
            )
            labeled_tracks.update(
                evaluation_label_track_ids(case, labels, derived_labels[case_id])
            )
        # Label IDs and history-only holdout IDs are deliberately different.
        # Additional cross-context listens are removed as ranking inputs but
        # never become evaluation labels or undergo label-context checks.
        history_holdout_ids: set[int] = set()
        ordered_tracks = sorted(labeled_tracks)
        for offset in range(0, len(ordered_tracks), 200):
            chunk = ordered_tracks[offset : offset + 200]
            if not chunk:
                continue
            placeholders = ",".join("?" for _ in chunk)
            history_holdout_ids.update(
                row[0]
                for row in snapshot.execute(
                    "SELECT id FROM track_full_listens WHERE user_id = ? "
                    f"AND track_id IN ({placeholders})",
                    (manifest["ranking"]["user_id"], *chunk),
                )
            )
    finally:
        snapshot.close()
    label_holdout = {
        "feedback_ids": {
            row_id for case in manifest["cases"] for row_id in case["feedback_ids"]
        },
        "full_listen_ids": {
            row_id for case in manifest["cases"] for row_id in case["full_listen_ids"]
        },
    }
    history_only_full_listen_ids = history_holdout_ids - label_holdout["full_listen_ids"]
    holdout = {
        "feedback_ids": set(label_holdout["feedback_ids"]),
        "full_listen_ids": set(history_holdout_ids),
    }
    base_path = output_dir / "prepared" / "ranking-base.db"
    arm_paths = {
        arm: output_dir / ARM_DIRECTORIES[arm] / "data" / "app.db"
        for arm in ARM_NAMES
    }
    identical_hash = copy_and_holdout(snapshot_path, base_path, arm_paths, holdout)
    if frozen_source_state(source_path) != source_state_before:
        raise EvaluationError("source DB changed during read-only preparation")
    if sha256_file(snapshot_path) != source_snapshot_sha256:
        raise EvaluationError("frozen source snapshot changed during preparation")

    base = read_only_connection(base_path)
    try:
        requests = build_case_requests(base, manifest, metadata)
        validate_track_disjoint_history(base, manifest, labels, derived_labels)
        coverage = {
            "library": library_coverage(base),
            "reviewed_sample": finish_coverage(
                _coverage_for_metadata(metadata, sample_ids)
            ),
            "candidate_pool_union": finish_coverage(
                _coverage_for_metadata(
                    metadata,
                    {
                        track_id
                        for case in manifest["cases"]
                        for track_id in (
                            *case["candidate_track_ids"],
                            case["current_track_id"],
                        )
                    },
                )
            ),
        }
        evaluation_pool_ids = {
            track_id
            for case in manifest["cases"]
            for track_id in (*case["candidate_track_ids"], case["current_track_id"])
        }
        model_provenance = collect_model_provenance(
            {track_id: metadata[track_id] for track_id in evaluation_pool_ids}
        )
        for row_id in holdout["feedback_ids"]:
            if base.execute(
                "SELECT 1 FROM recommendation_feedback WHERE id = ?", (row_id,)
            ).fetchone():
                raise EvaluationError("held-out explicit feedback leaked into ranking input")
        for row_id in holdout["full_listen_ids"]:
            if base.execute(
                "SELECT 1 FROM track_full_listens WHERE id = ?", (row_id,)
            ).fetchone():
                raise EvaluationError("held-out Full Listen leaked into ranking input")
    finally:
        base.close()
    if frozen_source_state(source_path) != source_state_before:
        raise EvaluationError("source DB changed during preparation")
    if sha256_file(snapshot_path) != source_snapshot_sha256:
        raise EvaluationError("frozen source snapshot changed during preparation")

    prepared = {
        "manifest": manifest,
        "source_path": source_path,
        "source_state": source_state_before,
        "source_sha256": source_hash_before,
        "source_snapshot_path": snapshot_path,
        "source_snapshot_sha256": source_snapshot_sha256,
        "output_dir": output_dir,
        "music_dir": music_dir,
        "base_path": base_path,
        "arm_paths": arm_paths,
        "identical_copy_sha256": identical_hash,
        "labels": labels,
        "derived_labels": derived_labels,
        "metadata": metadata,
        "requests": requests,
        "coverage": coverage,
        "model_provenance": model_provenance,
        "holdout": holdout,
        "label_holdout": label_holdout,
        "history_only_full_listen_ids": history_only_full_listen_ids,
    }
    atomic_write_json(
        output_dir / "prepared-snapshot.json",
        {
            "schema_version": REPORT_SCHEMA,
            "source_sha256": source_hash_before,
            "source_snapshot_sha256": source_snapshot_sha256,
            "source_wal_policy": "checkpointed disposable source; -wal/-shm sidecars forbidden",
            "identical_copy_sha256_before_ranker_start": identical_hash,
            "holdout_row_ids": {key: sorted(value) for key, value in holdout.items()},
            "label_row_ids": {
                key: sorted(value) for key, value in label_holdout.items()
            },
            "history_only_full_listen_ids": sorted(history_only_full_listen_ids),
            "sample": manifest["sample"],
            "labels": labels,
            "derived_labels": derived_labels,
            "requests": requests,
            "coverage": coverage,
            "model_provenance": model_provenance,
        },
    )
    return prepared


def _coverage_for_metadata(
    metadata: Mapping[int, Mapping[str, Any]], ids: Iterable[int]
) -> dict[str, Any]:
    coverage = new_coverage()
    for track_id in sorted(set(ids)):
        update_coverage(coverage, metadata[track_id])
    return coverage


def recall_at_k(ranking: list[int], relevant: Iterable[int], k: int = TOP_K) -> float | None:
    relevant_ids = set(relevant)
    if not relevant_ids:
        return None
    top = set(ranking[:k])
    return len(top.intersection(relevant_ids)) / len(relevant_ids)


def ndcg_at_k(ranking: list[int], relevant: Iterable[int], k: int = TOP_K) -> float | None:
    relevant_ids = set(relevant)
    if not relevant_ids:
        return None
    dcg = sum(
        1.0 / math.log2(rank + 1)
        for rank, track_id in enumerate(ranking[:k], start=1)
        if track_id in relevant_ids
    )
    ideal_length = min(len(relevant_ids), k)
    ideal = sum(1.0 / math.log2(rank + 1) for rank in range(1, ideal_length + 1))
    return dcg / ideal if ideal else None


def negative_label_avoidance_fraction(
    ranking: list[int], negative: Iterable[int], k: int = TOP_K
) -> float | None:
    """Fraction of all negative labels absent from top-k (not a top-k slot rate)."""

    negative_ids = set(negative)
    if not negative_ids:
        return None
    violations = len(set(ranking[:k]).intersection(negative_ids))
    return 1.0 - violations / len(negative_ids)


def _mean(values: Iterable[float | None]) -> float | None:
    present = [value for value in values if value is not None]
    return sum(present) / len(present) if present else None


def _ratio(numerator: int, denominator: int) -> float | None:
    return numerator / denominator if denominator else None


def ranking_metrics(
    ranking: list[int], relevant: Iterable[int], negative: Iterable[int] = ()
) -> dict[str, Any]:
    relevant_ids = set(relevant)
    negative_ids = set(negative)
    top = ranking[:TOP_K]
    hits = len(set(top).intersection(relevant_ids))
    violations = len(set(top).intersection(negative_ids))
    return {
        "relevant_count": len(relevant_ids),
        "returned_top25_count": len(top),
        "hits_at_25": hits,
        "recall_at_25": recall_at_k(ranking, relevant_ids),
        "ndcg_at_25": ndcg_at_k(ranking, relevant_ids),
        "negative_count": len(negative_ids),
        "negative_violations_at_25": violations,
        "negative_label_avoidance_fraction": negative_label_avoidance_fraction(
            ranking, negative_ids
        ),
        "negative_evaluated_top25_count": len(top) if negative_ids else 0,
        "negative_top25_violation_rate": (
            _ratio(violations, len(top)) if negative_ids else None
        ),
        "negative_top25_avoidance_rate": (
            1.0 - violations / len(top) if top and negative_ids else None
        ),
        "evaluated": bool(relevant_ids),
        "not_meaningful_reason": None if relevant_ids else "no held-out positive labels in this candidate pool",
    }


def artist_diversity(ranking: list[int], metadata: Mapping[int, Mapping[str, Any]]) -> dict[str, Any]:
    top = ranking[:TOP_K]
    artist_sets = [set(metadata[track_id]["artist_ids"]) for track_id in top]
    unique_artists = set().union(*artist_sets) if artist_sets else set()
    adjacent_same_artist = sum(
        bool(artist_sets[index].intersection(artist_sets[index - 1]))
        for index in range(1, len(artist_sets))
    )
    unique_albums = {metadata[track_id]["album_id"] for track_id in top}
    return {
        "returned_tracks": len(top),
        "unique_artists": len(unique_artists),
        "unique_artists_per_track": _ratio(len(unique_artists), len(top)),
        "adjacent_same_artist_pairs": adjacent_same_artist,
        "unique_albums": len(unique_albums),
        "unique_albums_per_track": _ratio(len(unique_albums), len(top)),
    }


def manual_preference_metrics(
    ranking: list[int], comparisons: Iterable[Mapping[str, Any]], response: Mapping[str, Any]
) -> list[dict[str, Any]]:
    positions = {track_id: index for index, track_id in enumerate(ranking, start=1)}
    scores = {
        integer(track["id"], "response Track ID"): track.get("score")
        for track in response["tracks"]
    }
    results = []
    for comparison in comparisons:
        preferred = comparison["preferred_track_id"]
        alternative = comparison["alternative_track_id"]
        preferred_position = positions[preferred]
        alternative_position = positions[alternative]
        preferred_score = scores.get(preferred)
        alternative_score = scores.get(alternative)
        if not _finite_number(preferred_score) or not _finite_number(alternative_score):
            raise EvaluationError(
                "manual comparison Tracks must have finite numeric scores"
            )
        scores_equal = preferred_score == alternative_score
        if scores_equal:
            outcome = "equal_score"
        elif preferred_position < alternative_position:
            outcome = "preferred_higher"
        else:
            outcome = "preferred_lower"
        results.append(
            {
                **copy.deepcopy(comparison),
                "preferred_position": preferred_position,
                "alternative_position": alternative_position,
                "outcome": outcome,
                "scores_equal": scores_equal,
            }
        )
    return results


def missing_data_metrics(
    case: Mapping[str, Any], metadata: Mapping[int, Mapping[str, Any]]
) -> dict[str, Any]:
    candidate_ids = list(case["candidate_track_ids"])
    anchor = metadata[case["current_track_id"]]
    candidates = [metadata[track_id] for track_id in candidate_ids]
    pair_counts = similarity_pair_counts(anchor, candidates)
    # An empty candidate pool is not evidence of neutral ordering.
    all_missing = bool(candidates) and all(
        len(entry["missing_low_level"]) == len(LOW_LEVEL_FIELDS)
        for entry in [anchor, *candidates]
    )
    return {
        "anchor_missing_fields": anchor["missing_low_level"],
        "candidate_missing_counts": {
            field: sum(field in entry["missing_low_level"] for entry in candidates)
            for field in LOW_LEVEL_FIELDS
        },
        "candidates_with_stale_enrichment": sum(entry["stale_enrichment"] for entry in candidates),
        "candidates_without_valid_87_class_scores": sum(
            not entry["genre_valid_87"] for entry in candidates
        ),
        "anchor_missing_similarity_inputs": [
            signal
            for signal, field in (
                ("mean_embedding", "mean_embedding_valid"),
                ("music_extractor_summary", "music_extractor_summary_valid"),
            )
            if not anchor.get(field, False)
        ],
        "candidate_missing_similarity_counts": {
            signal: sum(not entry.get(field, False) for entry in candidates)
            for signal, field in (
                ("mean_embedding", "mean_embedding_valid"),
                ("music_extractor_summary", "music_extractor_summary_valid"),
            )
        },
        "candidate_pair_count": len(candidates),
        "candidate_similarity_pair_counts": pair_counts,
        "all_low_level_missing": all_missing,
        "policy": "production uses neutral 0.5 per missing low-level or similarity sub-signal; missing data never excludes a Track",
    }


def validate_ranker_response(
    response: Any,
    case: Mapping[str, Any],
    arm: str,
    expected_ranker: str,
) -> tuple[dict[str, Any], list[int], str]:
    response = mapping(response, f"{arm} response")
    tracks = array(response.get("tracks"), f"{arm}.tracks")
    ids: list[int] = []
    for index, value in enumerate(tracks):
        track = mapping(value, f"{arm}.tracks[{index}]")
        if not _finite_number(track.get("score")):
            raise EvaluationError(
                f"{arm}.tracks[{index}].score must be a finite number"
            )
        ids.append(integer(track.get("id"), f"{arm}.tracks[{index}].id"))
    if len(ids) != len(set(ids)):
        raise EvaluationError(f"{arm} returned duplicate Track IDs for {case['case_id']}")
    expected = set(case["candidate_track_ids"])
    if set(ids) != expected or len(ids) != len(expected):
        raise EvaluationError(
            f"{arm} candidate pool mismatch for {case['case_id']}: "
            f"missing={sorted(expected - set(ids))}, unexpected={sorted(set(ids) - expected)}"
        )
    if response.get("total_matching") != len(expected) or response.get("returned_count") != len(ids):
        raise EvaluationError(f"{arm} returned inconsistent pool counts for {case['case_id']}")
    if response.get("exhausted") is not True:
        raise EvaluationError(f"{arm} complete ranking was not exhausted for {case['case_id']}")
    profile = mapping(response.get("ranking_profile"), f"{arm}.ranking_profile")
    if profile.get("name") != expected_ranker:
        raise EvaluationError(f"{arm} ranker version changed: {profile.get('name')!r}")
    if profile.get("anchor_track_id") != case["current_track_id"]:
        raise EvaluationError(f"{arm} ranker anchor changed for {case['case_id']}")
    ranking_date = text(profile.get("ranking_date"), f"{arm}.ranking_date")
    try:
        date.fromisoformat(ranking_date)
    except ValueError as error:
        raise EvaluationError(f"{arm} returned invalid ranking_date {ranking_date!r}") from error
    return copy.deepcopy(response), ids, ranking_date


def aggregate_signal(signal_metrics: Iterable[Mapping[str, Any]]) -> dict[str, Any]:
    metrics = list(signal_metrics)
    relevant = sum(metric["relevant_count"] for metric in metrics)
    hits = sum(metric["hits_at_25"] for metric in metrics)
    negative = sum(metric["negative_count"] for metric in metrics)
    violations = sum(metric["negative_violations_at_25"] for metric in metrics)
    negative_top25 = sum(metric["negative_evaluated_top25_count"] for metric in metrics)
    return {
        "case_count": len(metrics),
        "evaluated_case_count": sum(metric["evaluated"] for metric in metrics),
        "macro_recall_at_25": _mean(metric["recall_at_25"] for metric in metrics),
        "micro_recall_at_25": _ratio(hits, relevant),
        "macro_ndcg_at_25": _mean(metric["ndcg_at_25"] for metric in metrics),
        "relevant_count": relevant,
        "hits_at_25": hits,
        "negative_count": negative,
        "negative_violations_at_25": violations,
        "micro_negative_label_avoidance_fraction": (
            1.0 - violations / negative if negative else None
        ),
        "macro_negative_label_avoidance_fraction": _mean(
            metric["negative_label_avoidance_fraction"] for metric in metrics
        ),
        "returned_top25_count": sum(metric["returned_top25_count"] for metric in metrics),
        "negative_evaluated_top25_count": negative_top25,
        "micro_negative_top25_violation_rate": _ratio(violations, negative_top25),
        "macro_negative_top25_violation_rate": _mean(
            metric["negative_top25_violation_rate"] for metric in metrics
        ),
        "micro_negative_top25_avoidance_rate": (
            1.0 - violations / negative_top25 if negative_top25 else None
        ),
        "macro_negative_top25_avoidance_rate": _mean(
            metric["negative_top25_avoidance_rate"] for metric in metrics
        ),
    }


def paired_manual_outcome(
    baseline: str, experimental: str, *, win: str, loss: str
) -> str:
    """Pair decisive preferences without turning score ties into tie-break wins."""

    if baseline == experimental:
        return "same"
    if "equal_score" in (baseline, experimental):
        return "indecisive"
    if baseline == "preferred_lower" and experimental == "preferred_higher":
        return win
    if baseline == "preferred_higher" and experimental == "preferred_lower":
        return loss
    return "indecisive"


def build_case_metrics(
    case: Mapping[str, Any],
    responses: Mapping[str, Mapping[str, Any]],
    rankings: Mapping[str, list[int]],
    labels: Mapping[str, Any],
    derived: Mapping[str, Any],
    metadata: Mapping[int, Mapping[str, Any]],
) -> dict[str, Any]:
    arms: dict[str, Any] = {}
    for arm in ARM_NAMES:
        ranking = rankings[arm]
        explicit = ranking_metrics(
            ranking, derived["explicit_positive_track_ids"], derived["explicit_negative_track_ids"]
        )
        full_listens = ranking_metrics(ranking, derived["full_listen_track_ids"])
        mix_plays = ranking_metrics(ranking, derived["mix_play_track_ids"])
        arms[arm] = {
            "explicit_feedback": explicit,
            "held_out_full_listens_supporting_only": full_listens,
            "same_anchor_cross_selection_mix_plays_supporting_only": mix_plays,
            "artist_diversity": artist_diversity(ranking, metadata),
            "manual_preferences": manual_preference_metrics(
                ranking, labels["manual_comparisons"], responses[arm]
            ),
            "missing_data": missing_data_metrics(case, metadata),
        }
    for arm in ARM_NAMES:
        all_missing = arms[arm]["missing_data"]["all_low_level_missing"]
        matches_baseline = (
            rankings[arm] == rankings[BASELINE_ARM]
            if all_missing and arm == "off"
            else None
        )
        arms[arm]["missing_data"]["all_missing_ordering_matches_baseline"] = matches_baseline
        if arm in ("off", "current"):
            # Preserve the original report field for existing consumers.
            arms[arm]["missing_data"]["all_missing_ordering_matches_current"] = (
                rankings["off"] == rankings["current"] if all_missing else None
            )
    manual_pairs = []
    for index, comparison in enumerate(labels["manual_comparisons"]):
        off_outcome = arms["off"]["manual_preferences"][index]["outcome"]
        current_outcome = arms["current"]["manual_preferences"][index]["outcome"]
        paired = paired_manual_outcome(
            off_outcome,
            current_outcome,
            win="current_win",
            loss="current_loss",
        )
        manual_pairs.append({"comparison_index": index, "paired_outcome": paired})
    manual_pairs_vs_baseline: dict[str, list[dict[str, Any]]] = {}
    for arm in EXPERIMENTAL_ARMS:
        pairs = []
        for index, comparison in enumerate(labels["manual_comparisons"]):
            baseline_outcome = arms[BASELINE_ARM]["manual_preferences"][index]["outcome"]
            arm_outcome = arms[arm]["manual_preferences"][index]["outcome"]
            paired = paired_manual_outcome(
                baseline_outcome,
                arm_outcome,
                win=f"{arm}_win",
                loss=f"{arm}_loss",
            )
            pairs.append({"comparison_index": index, "paired_outcome": paired})
        manual_pairs_vs_baseline[arm] = pairs
    return {
        "case_id": case["case_id"],
        "genre_stratum": case["genre_stratum"],
        "candidate_pool_size": len(case["candidate_track_ids"]),
        "candidate_pool_sha256": sha256_bytes(
            canonical_json(sorted(case["candidate_track_ids"]))
        ),
        "metric_unit": derived["metric_unit"],
        "label_counts": {
            key: derived[key]
            for key in (
                "explicit_feedback_label_row_count",
                "full_listen_label_row_count",
                "mix_play_label_row_count",
                "manual_comparison_label_row_count",
            )
        },
        "mix_play_context_rule": "valid own-Mix Session and membership; same anchor; cross-selection labels are supporting only and excluded from general Full Listen metrics",
        "arms": arms,
        "manual_preference_pairs": manual_pairs,
        "manual_preference_pairs_vs_baseline": manual_pairs_vs_baseline,
    }


def aggregate_report_metrics(case_metrics: list[Mapping[str, Any]]) -> dict[str, Any]:
    result: dict[str, Any] = {
        "arms": {},
        "metric_unit": "unique Track IDs for Recall/NDCG; occurrence rows are counted separately",
        "label_counts": {
            key: sum(case["label_counts"][key] for case in case_metrics)
            for key in (
                "explicit_feedback_label_row_count",
                "full_listen_label_row_count",
                "mix_play_label_row_count",
                "manual_comparison_label_row_count",
            )
        },
    }
    for arm in ARM_NAMES:
        arms = [case["arms"][arm] for case in case_metrics]
        manual = [item for values in arms for item in values["manual_preferences"]]
        preferred_higher = sum(
            item["outcome"] == "preferred_higher" for item in manual
        )
        preferred_lower = sum(
            item["outcome"] == "preferred_lower" for item in manual
        )
        equal_score = sum(item["outcome"] == "equal_score" for item in manual)
        decisive_comparisons = preferred_higher + preferred_lower
        diversity = [values["artist_diversity"] for values in arms]
        missing = [values["missing_data"] for values in arms]
        all_missing = [values for values in missing if values["all_low_level_missing"]]
        ordering_field = (
            "all_missing_ordering_matches_current"
            if arm in ("off", "current")
            else None
        )
        candidate_pair_count = sum(values["candidate_pair_count"] for values in missing)
        pair_counts = {
            field: sum(
                values["candidate_similarity_pair_counts"][field] for values in missing
            )
            for field in SIMILARITY_PAIR_FIELDS
        }
        result["arms"][arm] = {
            "explicit_feedback_primary": aggregate_signal(
                values["explicit_feedback"] for values in arms
            ),
            "held_out_full_listens_supporting_only": aggregate_signal(
                values["held_out_full_listens_supporting_only"] for values in arms
            ),
            "same_anchor_cross_selection_mix_plays_supporting_only": aggregate_signal(
                values["same_anchor_cross_selection_mix_plays_supporting_only"] for values in arms
            ),
            "artist_diversity": {
                "macro_unique_artists": _mean(values["unique_artists"] for values in diversity),
                "macro_unique_artists_per_track": _mean(
                    values["unique_artists_per_track"] for values in diversity
                ),
                "macro_adjacent_same_artist_pairs": _mean(
                    values["adjacent_same_artist_pairs"] for values in diversity
                ),
                "macro_unique_albums_per_track": _mean(
                    values["unique_albums_per_track"] for values in diversity
                ),
            },
            "manual_preferences": {
                "comparison_count": len(manual),
                "decisive_comparison_count": decisive_comparisons,
                "preferred_higher": preferred_higher,
                "preferred_lower": preferred_lower,
                "equal_score": equal_score,
                "preferred_higher_rate": _ratio(
                    preferred_higher, decisive_comparisons
                ),
                "preferred_lower_rate": _ratio(preferred_lower, decisive_comparisons),
                "equal_score_rate": _ratio(equal_score, len(manual)),
            },
            "missing_data": {
                "cases_with_any_missing_low_level": sum(
                    bool(values["anchor_missing_fields"])
                    or any(values["candidate_missing_counts"].values())
                    for values in missing
                ),
                "all_low_level_missing_case_count": len(all_missing),
                "cases_with_any_missing_similarity": sum(
                    bool(values["anchor_missing_similarity_inputs"])
                    or any(values["candidate_missing_similarity_counts"].values())
                    for values in missing
                ),
                "all_low_level_missing_ordering_match_count": (
                    sum(values[ordering_field] is True for values in all_missing)
                    if ordering_field is not None
                    else None
                ),
                "similarity_pair_coverage": {
                    field: {
                        "comparable_pairs": pair_counts[field],
                        "candidate_pairs": candidate_pair_count,
                        "coverage_percent": (
                            100.0 * pair_counts[field] / candidate_pair_count
                            if candidate_pair_count
                            else None
                        ),
                    }
                    for field in SIMILARITY_PAIR_FIELDS
                },
                "candidate_pool_retention_verified_for_all_cases": True,
            },
        }
    paired = [pair for case in case_metrics for pair in case["manual_preference_pairs"]]
    result["manual_preference_paired_current_vs_off"] = {
        "comparison_count": len(paired),
        "current_win": sum(pair["paired_outcome"] == "current_win" for pair in paired),
        "current_loss": sum(pair["paired_outcome"] == "current_loss" for pair in paired),
        "same": sum(pair["paired_outcome"] == "same" for pair in paired),
        "indecisive": sum(pair["paired_outcome"] == "indecisive" for pair in paired),
    }
    result["manual_preference_paired_vs_baseline"] = {}
    for arm in EXPERIMENTAL_ARMS:
        paired = [
            pair
            for case in case_metrics
            for pair in case["manual_preference_pairs_vs_baseline"][arm]
        ]
        result["manual_preference_paired_vs_baseline"][arm] = {
            "comparison_count": len(paired),
            f"{arm}_win": sum(pair["paired_outcome"] == f"{arm}_win" for pair in paired),
            f"{arm}_loss": sum(pair["paired_outcome"] == f"{arm}_loss" for pair in paired),
            "same": sum(pair["paired_outcome"] == "same" for pair in paired),
            "indecisive": sum(pair["paired_outcome"] == "indecisive" for pair in paired),
        }
    for delta, (arm, baseline) in DELTA_ARMS.items():
        result[delta] = {}
        for signal in SIGNAL_NAMES:
            result[delta][signal] = {}
            for metric in SIGNAL_METRICS:
                baseline_value = result["arms"][baseline][signal][metric]
                arm_value = result["arms"][arm][signal][metric]
                result[delta][signal][metric] = (
                    arm_value - baseline_value
                    if baseline_value is not None and arm_value is not None
                    else None
                )
    return result


LIMITATIONS = [
    "The bounded, manually reviewed pool is not a random or statistically representative sample of the whole Library; genre-stratum attestations do not prove representativeness.",
    "Explicit feedback is sparse and self-selected. Held-out rows are removed globally from every ranking copy because current feedback is User/Target-scoped, not independently versioned per evaluation case. Album/Mix feedback is rejected because its selection context cannot be verified from the current row.",
    "Recall/NDCG use unique Track IDs, not listen occurrences. After label derivation, every Host Full Listen for every labeled Track is automatically removed as label or history-only holdout; residual same-Track history is rejected. General Full Listen metrics exclude Mix Play occurrences to avoid double counting.",
    "Full Listens and Mix Plays are supporting retrieval evidence only, not proof of liking. General Full Listens must match the case selection and anchor. Mix Plays require their own valid Mix Session/membership and the same anchor; cross-selection Mix Plays are explicitly supporting-only and are not represented as same-context evidence.",
    "Mix Play Tracks belong to the selected Mix, which local-mix-v1 excludes from that Mix's recommendation context. Same-context Mix Play Recall/NDCG is therefore not meaningful; only explicitly labeled cross-selection supporting metrics are reported.",
    "MIX_SONIC_WEIGHT=0 isolates anchored low-level transition scoring only. Experimental 87-class genre scores can still affect base genre affinity in EVERY arm, so this comparison does not isolate or validate genre inference. The combined arm changes sonic, embedding, and summary weights together; its delta from current estimates the full tiered package, not an independent interaction effect.",
    "The evaluated endpoint is local-mix-v1, not the separately versioned local-up-next-v2 prepared Up Next ranker.",
    "Only the scored/returned pool is bounded. The production endpoint loads all playable Library rows and stats before applying request exclusions for every case and arm, so DB I/O, memory, and runtime are not whole-Library-bounded; the 120-second request timeout can abort large runs. All five app children start before ranking and remain alive concurrently, multiplying resident memory and DB I/O by up to five.",
    "Existing-binary initialization can migrate and update scan/Up Next state in the disposable copies. Byte identity is proven before startup and exact logical candidate-pool equality afterward. The checkpointed source and frozen snapshot remain unchanged, and every Music scan stays paused before traversal.",
    "Binary preflight uses empty disposable Music and proves only that the exact hashed artifact emits the gate. It is not proof against a malicious binary and does not independently verify read-only mounts or network isolation; those remain explicit maintainer safety gates.",
    "Sonic-control all-missing ordering equality is consistent with neutral transition behavior but is not a proof for partially missing descriptors. It is not computed for similarity arms because low-level missingness does not imply missing embedding or summary inputs; production unit tests separately check neutral values.",
    "Manual comparisons are Track-level reviewer judgments, not blinded arm-level A/B preferences; reviewer expectations and small counts limit inference. Equal-score pairs are reported as ties and excluded from decisive preferred-higher/lower rates rather than resolved by deterministic position. A GO recommendation means only that every pre-registered criterion passed, including the required manual-preference criteria; it is not the maintainer's production decision.",
    "Per-track embedding and summary coverage describe valid inputs, not model accuracy or pairwise comparability. Anchor/candidate pair counts separately expose model-hash matches, vector dimensions, nonzero chroma, and strictly fully comparable summary pairs. Missing or neutral inputs can make similarity-arm results uninformative; no missing coverage is silently treated as a quality failure or success.",
    "No statistical significance, causal, whole-Library quality, model-accuracy, or commercial-license conclusion is established by this harness.",
]


def criterion_actual(report: Mapping[str, Any], path: str) -> float | int | None:
    root: Any = report
    if (
        path.startswith(("arms.", "manual_preference_paired_"))
        or path.split(".", 1)[0] in DELTA_ARMS
    ):
        root = report["metrics"]
    value = root
    for component in path.split("."):
        if not isinstance(value, dict) or component not in value:
            raise EvaluationError(f"pre-registered metric path is absent from the report: {path}")
        value = value[component]
    if value is None:
        return None
    if isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(float(value)):
        raise EvaluationError(f"pre-registered metric is not numeric: {path}")
    return value


def evaluate_criteria(
    report: Mapping[str, Any], criteria: Iterable[Mapping[str, Any]]
) -> list[dict[str, Any]]:
    results = []
    for criterion in criteria:
        actual = criterion_actual(report, criterion["metric"])
        expected = criterion["value"]
        operator = criterion["operator"]
        passed: bool | None = None
        if actual is not None:
            if operator == ">=":
                passed = actual >= expected
            elif operator == "<=":
                passed = actual <= expected
            elif operator == ">":
                passed = actual > expected
            elif operator == "<":
                passed = actual < expected
            elif operator == "==":
                passed = actual == expected
            elif operator == "!=":
                passed = actual != expected
            else:
                raise EvaluationError(f"unsupported criterion operator {operator}")
        results.append(
            {
                "metric": criterion["metric"],
                "operator": operator,
                "expected": expected,
                "actual": actual,
                "passed": passed,
                "status": "NOT_MEANINGFUL" if passed is None else ("PASS" if passed else "FAIL"),
            }
        )
    return results


def recommendation_from_criteria(
    criteria_results: Iterable[Mapping[str, Any]],
) -> dict[str, Any]:
    """Recommend from frozen criteria only; never record the maintainer's decision."""

    results = list(criteria_results)
    if any(result["passed"] is False for result in results):
        decision = "NO-GO"
        basis = "At least one pre-registered acceptance criterion failed."
    elif any(result["passed"] is None for result in results):
        decision = "PENDING"
        basis = "At least one pre-registered criterion is NOT_MEANINGFUL; collect sufficient evidence before deciding."
    else:
        decision = "GO"
        basis = "Every pre-registered quality and manual-listening criterion passed."
    return {
        "decision": decision,
        "status": "GENERATED_FROM_PRE_REGISTERED_CRITERIA",
        "basis": basis,
        "maintainer_decision_required": True,
    }


def build_report(
    prepared: Mapping[str, Any],
    decision: Mapping[str, Any],
    decision_sha256: str,
    provenance: Mapping[str, Any],
    rankings_record: list[Mapping[str, Any]],
    case_metrics: list[Mapping[str, Any]],
    evaluation_date: str,
    started_at: str,
    finished_at: str,
) -> dict[str, Any]:
    manifest = prepared["manifest"]
    metrics = aggregate_report_metrics(case_metrics)
    feedback_rows = [
        row
        for case in prepared["labels"].values()
        for row in case["explicit_feedback"]
    ]
    label_provenance = {
        "holdout_row_ids": {
            key: sorted(value) for key, value in prepared["holdout"].items()
        },
        "label_row_ids": {
            key: sorted(value) for key, value in prepared["label_holdout"].items()
        },
        "history_only_full_listen_ids": sorted(
            prepared["history_only_full_listen_ids"]
        ),
        "feedback_schema_versions": sorted(
            {row["schema_version"] for row in feedback_rows}
        ),
        "feedback_ranker_versions": sorted(
            {row["ranker_version"] for row in feedback_rows}
        ),
        "cases": prepared["labels"],
        "derived_label_sets": prepared["derived_labels"],
    }
    arm_weights = evaluation_arm_weights(manifest["ranking"]["weights"])
    ranker_arms = {
        arm: ranker_environment(
            manifest["ranking"]["weights"],
            sonic_weight=tier["sonic"],
            embedding_weight=tier["embedding"],
            summary_weight=tier["summary"],
            summary_weights=manifest["ranking"]["weights"]["summary_weights"],
        )
        for arm, tier in arm_weights.items()
    }
    report = {
        "schema_version": REPORT_SCHEMA,
        "status": "METRICS_COMPLETE__MAINTAINER_DECISION_PENDING",
        "harness_version": HARNESS_VERSION,
        "data_mode": provenance["data_mode"],
        "safety_evidence": provenance.get(
            "safety_evidence",
            {"status": "NOT_APPLICABLE_TO_FAKE_RANKER_OR_NOT_PROVIDED"},
        ),
        "evaluation_date": evaluation_date,
        "started_at": started_at,
        "finished_at": finished_at,
        "source": {
            "commit": manifest["ranking"]["source_commit"],
            "database_sha256": prepared["source_sha256"],
            "source_snapshot_sha256": prepared["source_snapshot_sha256"],
            "source_wal_policy": "checkpointed disposable source; -wal/-shm sidecars forbidden",
            "database_unchanged": True,
            "manifest_sha256": provenance.get("manifest_sha256"),
            "identical_copy_sha256_before_ranker_start": prepared["identical_copy_sha256"],
            "binary_sha256": provenance["binary_sha256"],
            "binary_preflight": provenance.get("binary_preflight"),
            "ranker_implementation": provenance["ranker_implementation"],
        },
        "ranker": {
            "name": manifest["ranking"]["expected_ranker_version"],
            "expected_feedback_ranker_version": manifest["ranking"]["expected_feedback_ranker_version"],
            "expected_binary_sha256": manifest["ranking"]["binary_sha256"],
            "version_note": "Expected versions are bound to the reviewed source commit and binary hash; historical label versions are recorded separately.",
            "ranking_date": evaluation_date,
            "weights": manifest["ranking"]["weights"],
            "arms": ranker_arms,
            "candidate_pool_policy": "explicit reviewed IDs; all other playable Tracks are request exclusions; exact post-context/post-feedback sets verified in every arm",
        },
        "model_provenance": prepared["model_provenance"],
        "sample_construction": manifest["sample"],
        "evaluation_labels": label_provenance,
        "decision": {
            "pre_registered_decision_sha256": decision_sha256,
            "acceptance_threshold": copy.deepcopy(decision["acceptance_threshold"]),
            "pre_registration": copy.deepcopy(decision["pre_registration"]),
            "go_no_go": "PENDING",
            "decision_recorded_by_maintainer": False,
        },
        "coverage": prepared["coverage"],
        "metrics": metrics,
        "cases": case_metrics,
        "rankings_record": rankings_record,
        "limitations": LIMITATIONS,
    }
    criteria_results = evaluate_criteria(
        report, decision["acceptance_threshold"]["criteria"]
    )
    report["decision"]["criteria_evaluation"] = criteria_results
    report["recommendation"] = recommendation_from_criteria(criteria_results)
    report["decision"]["all_criteria_passed"] = (
        False
        if any(result["passed"] is False for result in criteria_results)
        else (
            None
            if any(result["passed"] is None for result in criteria_results)
            else True
        )
    )
    return report


def _fmt(value: Any) -> str:
    if value is None:
        return "N/A"
    if isinstance(value, float):
        return f"{value:.6f}"
    return str(value)


def render_markdown(report: Mapping[str, Any]) -> str:
    lines = [
        "# Essentia recommendation-quality evaluation",
        "",
        f"**Status: {report['status']}**",
        "",
        f"- Evaluation/ranking date: `{report['evaluation_date']}`",
        f"- Data mode: `{report['data_mode']}`",
        f"- Safety evidence (maintainer-supplied, not independently verified): `{report['safety_evidence']}`",
        f"- Source commit: `{report['source']['commit']}`",
        f"- Binary SHA-256: `{report['source']['binary_sha256']}`",
        f"- Frozen source snapshot SHA-256: `{report['source']['source_snapshot_sha256']}`",
        f"- Ranker: `{report['ranker']['name']}`",
        f"- Pre-registered decision SHA-256: `{report['decision']['pre_registered_decision_sha256']}`",
        f"- History-only Full Listen holdout IDs (removed, not labels): `{report['evaluation_labels']['history_only_full_listen_ids']}`",
        f"- **Generated recommendation: {report['recommendation']['decision']}** — {report['recommendation']['basis']}",
        "- **Maintainer go/no-go: PENDING — the generated recommendation is not a production decision.**",
        "",
        "## Pre-registered acceptance threshold",
        "",
        f"Primary signal: `{report['decision']['acceptance_threshold']['primary_signal']}`.",
        "",
    ]
    for criterion, result in zip(
        report["decision"]["acceptance_threshold"]["criteria"],
        report["decision"]["criteria_evaluation"],
        strict=True,
    ):
        lines.append(
            f"- `{criterion['metric']}` {criterion['operator']} `{criterion['value']}`; "
            f"actual `{result['actual']}`: **{result['status']}** — {criterion['rationale']}"
        )
    arm_headers = " | ".join(ARM_NAMES)
    lines.extend(
        [
            "",
            "## Primary explicit-feedback results",
            "",
            "Held-out explicit feedback is the primary signal. Recall/NDCG use unique Track IDs; label row counts are separate. Negative label avoidance uses all negative candidate labels as its denominator; top-25 violation/avoidance rates use returned slots only in cases with negative evidence. Negative signals are not positive relevance. `current` is the current-transition baseline.",
            "",
            f"| Metric | {arm_headers} |",
            f"|---|{'---:|' * len(ARM_NAMES)}",
        ]
    )
    primary_metrics = (
        "macro_recall_at_25",
        "micro_recall_at_25",
        "macro_ndcg_at_25",
        "micro_negative_label_avoidance_fraction",
        "micro_negative_top25_violation_rate",
        "micro_negative_top25_avoidance_rate",
    )
    for metric in primary_metrics:
        values = [
            report["metrics"]["arms"][arm]["explicit_feedback_primary"][metric]
            for arm in ARM_NAMES
        ]
        lines.append(f"| {metric} | {' | '.join(_fmt(value) for value in values)} |")
    lines.extend(["", "### Delta from baseline", "", "| Delta / metric | Value |", "|---|---:|"])
    for delta in DELTA_ARMS:
        for metric in ("macro_recall_at_25", "micro_recall_at_25", "macro_ndcg_at_25"):
            value = report["metrics"][delta]["explicit_feedback_primary"][metric]
            lines.append(f"| {delta} / {metric} | {_fmt(value)} |")
    lines.extend(
        [
            "",
            "## Supporting evidence only",
            "",
            "Full Listens and context-validated Mix Plays are not proof of liking. Mix Play occurrences are excluded from general Full Listen metrics; cross-selection Mix Plays are same-anchor supporting evidence only.",
            "",
            f"| Signal / metric | {arm_headers} |",
            f"|---|{'---:|' * len(ARM_NAMES)}",
        ]
    )
    for signal in ("held_out_full_listens_supporting_only", "same_anchor_cross_selection_mix_plays_supporting_only"):
        for metric in ("macro_recall_at_25", "macro_ndcg_at_25"):
            values = [report["metrics"]["arms"][arm][signal][metric] for arm in ARM_NAMES]
            lines.append(f"| {signal} / {metric} | {' | '.join(_fmt(value) for value in values)} |")
    lines.extend(
        [
            "",
            "## Artist diversity and manual preferences",
            "",
            f"| Metric | {arm_headers} |",
            f"|---|{'---:|' * len(ARM_NAMES)}",
        ]
    )
    for metric in ("macro_unique_artists", "macro_unique_artists_per_track", "macro_adjacent_same_artist_pairs"):
        values = [report["metrics"]["arms"][arm]["artist_diversity"][metric] for arm in ARM_NAMES]
        lines.append(f"| {metric} | {' | '.join(_fmt(value) for value in values)} |")
    for arm in ARM_NAMES:
        manual = report["metrics"]["arms"][arm]["manual_preferences"]
        values = [
            f"{_fmt(manual['preferred_higher_rate'])} "
            f"({manual['preferred_higher']}/{manual['decisive_comparison_count']}); "
            f"ties {manual['equal_score']}"
            if item == arm else "—"
            for item in ARM_NAMES
        ]
        lines.append(f"| {arm} manual preferred-higher rate | {' | '.join(values)} |")
    lines.extend(["", "## Coverage: low-level descriptors", ""])
    for scope in ("library", "reviewed_sample", "candidate_pool_union"):
        coverage = report["coverage"][scope]
        lines.append(
            f"- **{scope}**: {coverage['playable_tracks']} playable / {coverage['total_tracks']} logical Tracks; "
            f"current Enrichment {coverage['current_enrichment']} ({_fmt(coverage['current_enrichment_coverage_percent'])}%); "
            f"stale {coverage['stale_enrichment']}."
        )
        for field, values in coverage["low_level_descriptors"].items():
            lines.append(
                f"  - `{field}`: covered {values['covered']}, missing {values['missing']}, coverage {_fmt(values['coverage_percent'])}%."
            )
    lines.extend(["", "## Coverage: similarity inputs", ""])
    for scope in ("library", "reviewed_sample", "candidate_pool_union"):
        signals = report["coverage"][scope]["similarity_signals"]
        for signal in ("mean_embedding", "music_extractor_summary"):
            values = signals[signal]
            lines.append(
                f"- **{scope} / {signal}**: covered {values['covered']}, "
                f"missing {values['missing']}, coverage {_fmt(values['coverage_percent'])}%."
            )
    lines.extend(["", "## Coverage: experimental 87-class genre inference", ""])
    for scope in ("library", "reviewed_sample", "candidate_pool_union"):
        genre = report["coverage"][scope]["experimental_87_class_genre_inference"]
        lines.append(
            f"- **{scope}**: valid 87-class score maps {genre['valid_87_class_scores']}; "
            f"invalid/incomplete {genre['invalid_or_incomplete']}; coverage {_fmt(genre['valid_coverage_percent'])}%. "
            "These are independent multi-label sigmoid scores, not ground truth or low-level descriptors."
        )
    lines.extend(["", "## Model provenance", "", f"Status: `{report['model_provenance']['status']}`.", ""])
    if not report["model_provenance"]["records"]:
        lines.append("No current evaluated-pool Enrichment provenance was available; no hash is inferred or substituted.")
    for record in report["model_provenance"]["records"]:
        lines.append(
            f"- Tracks {record['track_ids']}: SQL identity `{record['sql_identity']}`; "
            f"embedding `{record['models'].get('embedding', {}).get('sha256')}`, "
            f"classifier `{record['models'].get('classifier', {}).get('sha256')}`; issues: {record['issues'] or 'none'}."
        )
    lines.extend(["", "## Missing-data behavior", ""])
    for arm in ARM_NAMES:
        missing = report["metrics"]["arms"][arm]["missing_data"]
        pairs = missing["similarity_pair_coverage"]
        embedding_pairs = pairs["mean_embedding"]
        summary_pairs = pairs["music_extractor_summary_fully_comparable"]
        lines.append(
            f"- **{arm}**: any-missing cases {missing['cases_with_any_missing_low_level']}; "
            f"all-missing cases {missing['all_low_level_missing_case_count']}; "
            f"sonic-control all-missing ordering matches {_fmt(missing['all_low_level_missing_ordering_match_count'])}; "
            f"candidate retention verified: {missing['candidate_pool_retention_verified_for_all_cases']}."
        )
        lines.append(
            f"  - comparable anchor/candidate pairs: embedding {embedding_pairs['comparable_pairs']}/"
            f"{embedding_pairs['candidate_pairs']} ({_fmt(embedding_pairs['coverage_percent'])}%); "
            f"fully comparable summary {summary_pairs['comparable_pairs']}/"
            f"{summary_pairs['candidate_pairs']} ({_fmt(summary_pairs['coverage_percent'])}%)."
        )
    lines.extend(["", "## Limitations", ""])
    lines.extend(f"- {limitation}" for limitation in report["limitations"])
    lines.extend(
        [
            "",
            "## Maintainer decision",
            "",
            "**PENDING.** Compare the pre-registered criteria with these results, record reviewer/date/rationale and an explicit GO or NO-GO in a separate maintainer action, and preserve the pre-registered decision hash. Do not edit the threshold after seeing results. No whole-Library Essentia run is authorized by this report.",
            "",
        ]
    )
    return "\n".join(lines)


def execute_evaluation(
    *,
    manifest: Mapping[str, Any],
    manifest_path: Path | None = None,
    decision: Mapping[str, Any],
    decision_path: Path,
    source_db: Path,
    music_dir: Path,
    output_dir: Path,
    ranker_factory: RankerFactory,
    provenance: Mapping[str, Any],
) -> dict[str, Any]:
    started_at = utc_now()
    provenance = dict(provenance)
    manifest_sha256 = provenance.get("manifest_sha256")
    if manifest_path is not None:
        validated_manifest = load_manifest(manifest_path)
        if canonical_json(validated_manifest) != canonical_json(manifest):
            raise EvaluationError("manifest object differs from the exact manifest file")
        manifest_sha256 = sha256_file(manifest_path)
        provenance["manifest_sha256"] = manifest_sha256
    # Revalidate at the execution boundary so internal callers cannot bypass
    # the pre-registration gate. Hash and copy the exact pre-results criteria
    # before preparing rankers or collecting any response.
    validated_decision = load_pre_registered_decision(decision_path)
    if canonical_json(validated_decision) != canonical_json(decision):
        raise EvaluationError("decision object differs from the pre-registered decision file")
    decision = validated_decision
    decision_sha256 = sha256_file(decision_path)
    if provenance.get("require_binary_match") and provenance.get("binary_sha256") != manifest[
        "ranking"
    ]["binary_sha256"]:
        raise EvaluationError("binary SHA-256 differs from the pre-recorded manifest; preflight refused")
    prepared = prepare_evaluation(manifest, source_db, output_dir, music_dir)
    if manifest_path is not None:
        shutil.copyfile(manifest_path, output_dir / "pre-registered-manifest.json")
        if sha256_file(output_dir / "pre-registered-manifest.json") != manifest_sha256:
            raise EvaluationError("manifest changed before the pre-results copy was preserved")
    shutil.copyfile(decision_path, output_dir / "pre-registered-decision.json")
    if sha256_file(output_dir / "pre-registered-decision.json") != decision_sha256:
        raise EvaluationError("pre-registered decision copy hash mismatch")
    weights = manifest["ranking"]["weights"]
    specs = {
        arm: ArmSpec(
            name=arm,
            data_dir=prepared["arm_paths"][arm].parent,
            music_dir=prepared["music_dir"],
            scan_gate_dir=output_dir / ARM_DIRECTORIES[arm] / "scan-gate",
            log_path=output_dir / ARM_DIRECTORIES[arm] / "app.log",
            weights=weights,
            sonic_weight=tier["sonic"],
            binary_sha256=manifest["ranking"]["binary_sha256"],
            embedding_weight=tier["embedding"],
            summary_weight=tier["summary"],
            summary_weights=weights["summary_weights"],
        )
        for arm, tier in evaluation_arm_weights(weights).items()
    }
    rankers: dict[str, Any] = {}
    rankings_record: list[dict[str, Any]] = []
    case_metrics: list[dict[str, Any]] = []
    ranking_dates: set[str] = set()
    try:
        for arm, spec in specs.items():
            rankers[arm] = ranker_factory(spec)
        for case in manifest["cases"]:
            case_id = case["case_id"]
            request = prepared["requests"][case_id]
            responses: dict[str, Any] = {}
            rankings: dict[str, list[int]] = {}
            record: dict[str, Any] = {"case_id": case_id, "request": request, "arms": {}}
            for arm in ARM_NAMES:
                raw_response = rankers[arm].rank(copy.deepcopy(request))
                response, ranking, ranking_date = validate_ranker_response(
                    raw_response, case, arm, manifest["ranking"]["expected_ranker_version"]
                )
                responses[arm] = response
                rankings[arm] = ranking
                ranking_dates.add(ranking_date)
                record["arms"][arm] = {"response": response, "track_ids": ranking}
                if len(ranking_dates) > 1:
                    raise EvaluationError(
                        "UTC ranking date changed during the run; discard it and rerun every arm together"
                    )
            rankings_record.append(record)
            case_metrics.append(
                build_case_metrics(
                    case,
                    responses,
                    rankings,
                    prepared["labels"][case_id],
                    prepared["derived_labels"][case_id],
                    prepared["metadata"],
                )
            )
    finally:
        primary_error = sys.exc_info()[1]
        cleanup_errors: list[Exception] = []
        for ranker in rankers.values():
            close = getattr(ranker, "close", None)
            if close is not None:
                try:
                    close()
                except Exception as error:  # attempt every child cleanup
                    cleanup_errors.append(error)
        if cleanup_errors and primary_error is None:
            raise EvaluationError(f"ranker cleanup failed: {cleanup_errors}") from cleanup_errors[0]
        if cleanup_errors:
            print(f"ranker cleanup also failed: {cleanup_errors}", file=sys.stderr)
    if len(ranking_dates) != 1:
        raise EvaluationError("no consistent ranking date was collected")
    if frozen_source_state(prepared["source_path"]) != prepared["source_state"]:
        raise EvaluationError("source DB or WAL sidecar state changed during evaluation")
    if sha256_file(prepared["source_snapshot_path"]) != prepared["source_snapshot_sha256"]:
        raise EvaluationError("frozen source snapshot changed during evaluation")
    finished_at = utc_now()
    report = build_report(
        prepared,
        decision,
        decision_sha256,
        provenance,
        rankings_record,
        case_metrics,
        next(iter(ranking_dates)),
        started_at,
        finished_at,
    )
    atomic_write_json(output_dir / "rankings.json", rankings_record)
    atomic_write_json(output_dir / "report.json", report)
    atomic_write_bytes(output_dir / "report.md", render_markdown(report).encode("utf-8"))
    return report


def preflight_binary(
    binary: Path, expected_sha256: str, weights: Mapping[str, float]
) -> dict[str, Any]:
    """Prove the exact hashed binary honors the gate before real Music is exposed."""

    actual_sha256 = sha256_file(binary)
    if actual_sha256 != expected_sha256:
        raise EvaluationError(
            f"binary SHA-256 {actual_sha256} does not match pre-recorded {expected_sha256}"
        )
    root = Path(tempfile.mkdtemp(prefix="essentia-evaluation-preflight-", dir=SAFE_TEMP_ROOT))
    ranker: AppRanker | None = None
    try:
        data_dir = root / "data"
        music_dir = root / "empty-music"
        data_dir.mkdir()
        music_dir.mkdir()
        spec = ArmSpec(
            name="preflight",
            data_dir=data_dir,
            music_dir=music_dir,
            scan_gate_dir=root / "scan-gate",
            log_path=root / "app.log",
            weights=weights,
            sonic_weight=weights["sonic_current"],
            binary_sha256=expected_sha256,
        )
        ranker = AppRanker(spec, binary)
        if not (spec.scan_gate_dir / "waiting-0").is_file():
            raise EvaluationError("binary preflight did not reach the pre-Music scan gate")
        return {
            "status": "PASSED_EMPTY_DISPOSABLE_MUSIC",
            "binary_sha256": actual_sha256,
            "scan_gate": "waiting-0 observed before traversal; gate never released",
            "scope": "artifact/gate preflight only; not proof against a malicious binary or a substitute for read-only Music/network isolation",
        }
    finally:
        try:
            if ranker is not None:
                ranker.close()
        finally:
            shutil.rmtree(root, ignore_errors=True)


def free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
        listener.bind(("127.0.0.1", 0))
        return int(listener.getsockname()[1])


class AppRanker:
    """Existing binary + disposable DB; scanner paused before Music traversal."""

    def __init__(self, spec: ArmSpec, binary: Path):
        self.spec = spec
        self.binary = binary
        self._verify_binary()
        self.port = free_port()
        self.spec.scan_gate_dir.mkdir(parents=True, exist_ok=False)
        environment = os.environ.copy()
        for key in (
            "http_proxy",
            "https_proxy",
            "all_proxy",
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
        ):
            environment[key] = "http://127.0.0.1:9"
        environment["NO_PROXY"] = "127.0.0.1,localhost"
        environment["no_proxy"] = "127.0.0.1,localhost"
        environment.update(
            ranker_environment(
                spec.weights,
                sonic_weight=spec.sonic_weight,
                embedding_weight=spec.embedding_weight,
                summary_weight=spec.summary_weight,
                summary_weights=spec.summary_weights,
            )
        )
        environment.update(
            {
                "DATA_DIR": str(spec.data_dir),
                "MUSIC_DIR": str(spec.music_dir),
                "PORT": str(self.port),
                "EXPECTED_AUTHORITIES": f"127.0.0.1:{self.port}",
                "MY_BUDDY_MATT_TEST_SCAN_GATE_DIR": str(spec.scan_gate_dir),
                # Defense in depth: any accidental external-service route in
                # this child targets a closed loopback port, never a real host.
                "MUSICBRAINZ_BASE_URL": "http://127.0.0.1:9",
            }
        )
        spec.log_path.parent.mkdir(parents=True, exist_ok=True)
        self.log = spec.log_path.open("wb")
        try:
            self._verify_binary()  # immediately before every child spawn
            self.process = subprocess.Popen(
                [str(binary)],
                stdin=subprocess.DEVNULL,
                stdout=self.log,
                stderr=subprocess.STDOUT,
                env=environment,
                cwd=spec.data_dir,
            )
        except BaseException:
            self.log.close()
            raise
        try:
            self._wait_until_ready_and_paused()
        except BaseException:
            self.close()
            raise

    def _verify_binary(self) -> None:
        expected = self.spec.binary_sha256
        if expected is not None:
            actual = sha256_file(self.binary)
            if actual != expected:
                raise EvaluationError(
                    f"binary changed before execution: expected {expected}, found {actual}"
                )

    def _wait_until_ready_and_paused(self) -> None:
        deadline = time.monotonic() + 30.0
        waiting = self.spec.scan_gate_dir / "waiting-0"
        last_error = "not ready"
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise EvaluationError(
                    f"{self.spec.name} app exited with {self.process.returncode}; see {self.spec.log_path}"
                )
            try:
                status, body = self._request("GET", "/healthz")
                if status == 200 and waiting.is_file():
                    # waiting-0 is published before read_directory in the
                    # existing scanner. Do not release it: no Music walk occurs.
                    return
                last_error = f"HTTP {status}: {body[:200]}"
            except (OSError, http.client.HTTPException) as error:
                last_error = str(error)
            time.sleep(0.05)
        raise EvaluationError(f"{self.spec.name} app was not ready and scan-paused: {last_error}")

    def _request(self, method: str, path: str, body: Mapping[str, Any] | None = None) -> tuple[int, str]:
        connection = http.client.HTTPConnection("127.0.0.1", self.port, timeout=120.0)
        try:
            payload = canonical_json(body) if body is not None else None
            headers = {"Content-Type": "application/json"} if payload is not None else {}
            connection.request(method, path, body=payload, headers=headers)
            response = connection.getresponse()
            content = response.read().decode("utf-8", errors="replace")
            return response.status, content
        finally:
            connection.close()

    def rank(self, request: Mapping[str, Any]) -> dict[str, Any]:
        self._verify_binary()
        try:
            status, body = self._request("POST", "/api/recommendations/local", request)
        except (OSError, http.client.HTTPException) as error:
            raise EvaluationError(f"{self.spec.name} ranking transport failed: {error}") from error
        if status != 200:
            raise EvaluationError(f"{self.spec.name} ranking failed with HTTP {status}: {body[:1000]}")
        return mapping(parse_json_bytes(body.encode("utf-8"), f"{self.spec.name} response"), "response")

    def close(self) -> None:
        verification_error: Exception | None = None
        try:
            self._verify_binary()  # verify the artifact after its final request
        except Exception as error:
            verification_error = error
        try:
            if self.process.poll() is None:
                self.process.terminate()
                try:
                    self.process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    self.process.kill()
                    self.process.wait(timeout=5)
        finally:
            self.log.close()
        if verification_error is not None:
            raise verification_error


def build_argument_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path, required=True)
    parser.add_argument("--decision", type=Path, required=True)
    parser.add_argument("--source-db", type=Path, required=True, help="Disposable DB copy under /tmp/opencode")
    parser.add_argument("--music-dir", type=Path, required=True, help="Read-only Music; scanner remains paused")
    parser.add_argument("--binary", type=Path, required=True, help="Existing app binary; never built or downloaded")
    parser.add_argument(
        "--music-read-only-evidence",
        required=True,
        help="Maintainer's read-only mount/permission verification command and output",
    )
    parser.add_argument(
        "--network-isolation-evidence",
        required=True,
        help="Maintainer's network namespace/firewall verification command and output",
    )
    parser.add_argument("--output-dir", type=Path, required=True, help="New unique directory under /tmp/opencode")
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_argument_parser().parse_args(argv)
    try:
        binary = args.binary.resolve(strict=True)
        if not binary.is_file() or not os.access(binary, os.X_OK):
            raise EvaluationError("--binary must be an existing executable; the harness never builds it")
        manifest = load_manifest(args.manifest)
        manifest_sha256 = sha256_file(args.manifest)
        if canonical_json(load_manifest(args.manifest)) != canonical_json(manifest):
            raise EvaluationError("manifest changed while it was being frozen")
        decision = load_pre_registered_decision(args.decision)
        preflight = preflight_binary(
            binary,
            manifest["ranking"]["binary_sha256"],
            manifest["ranking"]["weights"],
        )
        provenance = {
            "data_mode": "DISPOSABLE_DB_COPIES_EXISTING_RANKER_SCAN_PAUSED",
            "binary_preflight": preflight,
            "binary_sha256": sha256_file(binary),
            "manifest_sha256": manifest_sha256,
            "require_binary_match": True,
            "ranker_implementation": "existing application HTTP local-mix-v1 adapter",
            "safety_evidence": {
                "music_read_only": text(
                    args.music_read_only_evidence, "--music-read-only-evidence"
                ),
                "network_isolation": text(
                    args.network_isolation_evidence, "--network-isolation-evidence"
                ),
                "verification_scope": "maintainer-supplied evidence; not independently verified by the harness",
            },
            "python_version": sys.version,
        }

        def factory(spec: ArmSpec) -> AppRanker:
            return AppRanker(spec, binary)

        report = execute_evaluation(
            manifest=manifest,
            manifest_path=args.manifest,
            decision=decision,
            decision_path=args.decision,
            source_db=args.source_db,
            music_dir=args.music_dir,
            output_dir=args.output_dir,
            ranker_factory=factory,
            provenance=provenance,
        )
        print(f"Metrics written to {args.output_dir / 'report.md'}")
        print("Go/no-go remains PENDING for explicit maintainer review; no whole-Library run was started.")
        return 0 if report["status"] else 1
    except (EvaluationError, OSError, sqlite3.Error, subprocess.SubprocessError) as error:
        print(f"evaluation failed: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
