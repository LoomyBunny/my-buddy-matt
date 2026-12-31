#!/usr/bin/env python3
"""Local-only Essentia enrichment batch runner.

The module has no third-party imports. Essentia, NumPy, and TensorFlow are
loaded only by EssentiaAnalyzer.__init__, so the batch tests can use a fake
analyzer without installing the optional runtime.
"""

from __future__ import annotations

import argparse
import copy
import hashlib
import json
import logging
from logging.handlers import RotatingFileHandler
import math
import os
from pathlib import Path
import re
import resource
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from datetime import datetime, timezone
from typing import Any, Iterable
from urllib.error import HTTPError, URLError
from urllib.parse import urlsplit
from urllib.request import (
    HTTPRedirectHandler,
    ProxyHandler,
    Request,
    build_opener,
)
import unicodedata

SCHEMA_VERSION = "my-buddy-matt/essentia-sidecar-v1"
STATE_SCHEMA_VERSION = "my-buddy-matt/essentia-batch-state-v1"
REPORT_SCHEMA_VERSION = "my-buddy-matt/essentia-batch-report-v1"
RUNNER_VERSION = "3"
GENRE_COUNT = 87
EMBEDDING_DIMENSIONS = 1280
MUSIC_EXTRACTOR_SUMMARY_MAX_BYTES = 200 * 1024
MUSIC_EXTRACTOR_VECTOR_PATHS = ("lowlevel.mfcc.mean", "tonal.hpcp.mean")
MUSIC_EXTRACTOR_SCALAR_PATHS = (
    "lowlevel.spectral_centroid.mean",
    "rhythm.bpm",
    "rhythm.danceability",
)
USAGE = "personal-noncommercial-evaluation; no model redistribution"
LICENSE_WARNING = (
    "Official MTG model-page and downloaded license notices conflict; "
    "local noncommercial evaluation only and no model redistribution."
)
LOG_MAX_BYTES = 5 * 1024 * 1024
LOG_BACKUP_COUNT = 2
LOGGER = logging.getLogger("my-buddy-matt.essentia-batch")

EMBEDDING_SHA256 = "3ed9af50d5367c0b9c795b294b00e7599e4943244f4cbd376869f3bfc87721b1"
CLASSIFIER_SHA256 = "a46f94fd85b03b403d6498a820e3ee652e05a24fc2a344d84545ac36224e698e"
EMBEDDING_METADATA_SHA256 = "a35003202384735c33154e20264267f9941705218a7b93202b655a1d408d4ff6"
CLASSIFIER_METADATA_SHA256 = "b0ae89110ddbdba5ed3ad375910b1cffc738436fbb4138ac4c2801b48fc5ec59"
EMBEDDING_FILENAME = "discogs-effnet-bs64-1.pb"
CLASSIFIER_FILENAME = "mtg_jamendo_genre-discogs-effnet-1.pb"
EMBEDDING_METADATA_FILENAME = "discogs-effnet-bs64-1.json"
CLASSIFIER_METADATA_FILENAME = "mtg_jamendo_genre-discogs-effnet-1.json"

MODEL_PROVENANCE = {
    "embedding": {
        "name": "discogs-effnet-bs64-1",
        "version": "1",
        "release_date": "2022-02-17",
        "framework_version": "2.8.0",
        "sha256": EMBEDDING_SHA256,
        "url": (
            "https://essentia.upf.edu/models/feature-extractors/"
            "discogs-effnet/discogs-effnet-bs64-1.pb"
        ),
    },
    "classifier": {
        "name": "mtg_jamendo_genre-discogs-effnet-1",
        "version": "1",
        "release_date": "2022-11-20",
        "framework_version": "2.8.0",
        "sha256": CLASSIFIER_SHA256,
        "url": (
            "https://essentia.upf.edu/models/classification-heads/"
            "mtg_jamendo_genre/mtg_jamendo_genre-discogs-effnet-1.pb"
        ),
    },
}


class BatchError(Exception):
    """A structured, expected batch or setup failure."""

    def __init__(
        self, stage: str, kind: str, message: str, details: dict[str, Any] | None = None
    ):
        super().__init__(message)
        self.stage = stage
        self.kind = kind
        self.message = message
        self.details = details or {}

    def as_dict(self) -> dict[str, str]:
        return {"stage": self.stage, "type": self.kind, "message": self.message}


def error_dict(stage: str, kind: str, message: str) -> dict[str, str]:
    return {"stage": stage, "type": kind, "message": message}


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
        json.dumps(
            value,
            ensure_ascii=False,
            allow_nan=False,
            sort_keys=True,
            indent=2,
        )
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
    """Write and fsync a temporary sibling, then atomically replace path."""

    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=f".{path.name}.", suffix=".tmp", dir=path.parent
    )
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, "wb") as output:
            output.write(content)
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary, path)
        if hasattr(os, "O_DIRECTORY"):
            directory = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY)
            try:
                os.fsync(directory)
            finally:
                os.close(directory)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise


def atomic_write_json(path: Path, value: Any) -> None:
    atomic_write_bytes(path, pretty_json(value))


def close_logging() -> None:
    for handler in LOGGER.handlers[:]:
        LOGGER.removeHandler(handler)
        handler.close()


def configure_logging(
    log_path: Path, music_dir: Path, protected_paths: Iterable[Path] = ()
) -> None:
    """Write bounded runner logs; native library diagnostics are suppressed separately."""

    resolved_music = music_dir.resolve(strict=True)
    resolved_log = log_path.resolve()
    try:
        resolved_log.relative_to(resolved_music)
    except ValueError:
        pass
    else:
        raise BatchError(
            "setup", "LogInsideMusicDir", "log path must be outside the read-only Music folder"
        )
    if resolved_log in {path.resolve() for path in protected_paths}:
        raise BatchError(
            "setup",
            "InvalidLogPath",
            "log path must not overwrite the Library database, resume state, or report",
        )
    close_logging()
    resolved_log.parent.mkdir(parents=True, exist_ok=True)
    handler = RotatingFileHandler(
        resolved_log,
        maxBytes=LOG_MAX_BYTES,
        backupCount=LOG_BACKUP_COUNT,
        encoding="utf-8",
    )
    handler.setFormatter(logging.Formatter("%(asctime)s %(levelname)s %(message)s"))
    LOGGER.addHandler(handler)
    LOGGER.setLevel(logging.INFO)
    LOGGER.propagate = False


def emit(message: str, level: int = logging.INFO) -> None:
    if LOGGER.handlers:
        LOGGER.log(level, message)
    else:
        print(
            message,
            file=sys.stderr if level >= logging.ERROR else sys.stdout,
            flush=True,
        )


def normalized_label(value: str) -> str:
    return unicodedata.normalize(
        "NFC", unicodedata.normalize("NFC", value.strip()).casefold()
    )


def finite_number(value: Any) -> bool:
    if not isinstance(value, (int, float)) or isinstance(value, bool):
        return False
    try:
        return math.isfinite(value)
    except OverflowError:
        return False


def _summary_value(summary: dict[str, Any], path: str) -> Any:
    value: Any = summary
    for component in path.split("."):
        if not isinstance(value, dict) or component not in value:
            raise BatchError(
                "sidecar",
                "InvalidSidecar",
                f"music_extractor_summary is missing required path {path}",
            )
        value = value[component]
    return value


def _validate_summary_json(value: Any, path: str) -> None:
    if value is None or isinstance(value, (str, bool)):
        return
    if isinstance(value, (int, float)):
        if not finite_number(value):
            raise BatchError(
                "sidecar", "InvalidSidecar", f"{path} must contain only finite numbers"
            )
        return
    if isinstance(value, list):
        for index, item in enumerate(value):
            _validate_summary_json(item, f"{path}[{index}]")
        return
    if isinstance(value, dict):
        for key, item in value.items():
            if not isinstance(key, str) or not key:
                raise BatchError(
                    "sidecar", "InvalidSidecar", f"{path} has an invalid object key"
                )
            _validate_summary_json(item, f"{path}.{key}")
        return
    raise BatchError(
        "sidecar", "InvalidSidecar", f"{path} contains an unsupported JSON value"
    )


def validate_music_extractor_summary(summary: Any) -> dict[str, Any]:
    """Validate aggregate-only MusicExtractor data and its storage bound."""

    summary = _require_object(summary, "sidecar.music_extractor_summary")
    _validate_summary_json(summary, "sidecar.music_extractor_summary")
    for path in MUSIC_EXTRACTOR_VECTOR_PATHS:
        value = _summary_value(summary, path)
        if (
            not isinstance(value, list)
            or not value
            or not all(finite_number(item) for item in value)
        ):
            raise BatchError(
                "sidecar",
                "InvalidSidecar",
                f"music_extractor_summary.{path} must be a nonempty numeric array",
            )
    for path in MUSIC_EXTRACTOR_SCALAR_PATHS:
        if not finite_number(_summary_value(summary, path)):
            raise BatchError(
                "sidecar",
                "InvalidSidecar",
                f"music_extractor_summary.{path} must be a finite number",
            )
    try:
        encoded = canonical_json(summary)
    except (TypeError, ValueError, OverflowError) as error:
        raise BatchError(
            "sidecar", "InvalidSidecar", f"music_extractor_summary is not compact key-sorted JSON: {error}"
        ) from error
    if len(encoded) > MUSIC_EXTRACTOR_SUMMARY_MAX_BYTES:
        raise BatchError(
            "sidecar",
            "InvalidSidecar",
            f"music_extractor_summary compact JSON is {len(encoded)} bytes; "
            f"limit is {MUSIC_EXTRACTOR_SUMMARY_MAX_BYTES}",
        )
    return summary


def _pool_json_value(value: Any) -> Any:
    if hasattr(value, "tolist"):
        return _pool_json_value(value.tolist())
    if hasattr(value, "item") and not isinstance(value, (str, bytes, bytearray)):
        return _pool_json_value(value.item())
    if isinstance(value, (list, tuple)):
        return [_pool_json_value(item) for item in value]
    if isinstance(value, dict):
        return {key: _pool_json_value(item) for key, item in value.items()}
    return value


def music_extractor_summary_from_pool(pool: Any) -> dict[str, Any]:
    """Convert only a MusicExtractor summary Pool; never accept its frames Pool."""

    summary: dict[str, Any] = {}
    for name in sorted(pool.descriptorNames()):
        if not isinstance(name, str) or not name or any(
            not component for component in name.split(".")
        ):
            raise RuntimeError(f"invalid MusicExtractor descriptor name {name!r}")
        components = name.split(".")
        current = summary
        for component in components[:-1]:
            existing = current.setdefault(component, {})
            if not isinstance(existing, dict):
                raise RuntimeError(f"conflicting MusicExtractor descriptor {name!r}")
            current = existing
        if components[-1] in current:
            raise RuntimeError(f"duplicate MusicExtractor descriptor {name!r}")
        current[components[-1]] = _pool_json_value(pool[name])
    try:
        return validate_music_extractor_summary(summary)
    except BatchError as error:
        raise RuntimeError(error.message) from error


def compute_mean_embedding(embeddings: Any, np: Any) -> list[float]:
    """Validate and average a frame-by-dimension Discogs-EffNet matrix."""

    matrix = np.asarray(embeddings, dtype=np.float32)
    if (
        matrix.ndim != 2
        or matrix.shape[0] < 1
        or matrix.shape[1] != EMBEDDING_DIMENSIONS
    ):
        raise RuntimeError(
            f"unexpected embedding shape {matrix.shape}; expected "
            f"[frames, {EMBEDDING_DIMENSIONS}]"
        )
    if not np.isfinite(matrix).all():
        raise RuntimeError("embedding matrix contains non-finite values")
    mean = matrix.mean(axis=0, dtype=np.float32)
    if not np.isfinite(mean).all():
        raise RuntimeError("mean embedding contains non-finite values")
    return mean.tolist()


@dataclass
class Track:
    track_id: int
    title: str | None
    album_id: int | None
    album_title: str | None
    duration_ms: int | None
    media_file_id: int | None
    relative_path: str | None
    file_size: int | None
    modified_ns: int | None


@dataclass
class AnalysisSource:
    track_id: int
    media_file_id: int
    path: Path
    relative_path: str
    sha256: str
    duration_seconds: float


@dataclass
class SourceSnapshot:
    path: Path
    sha256: str
    file_size: int
    modified_ns: int


@dataclass
class BatchOptions:
    database: Path
    music_dir: Path
    output_dir: Path
    album_id: int | None = None
    track_ids: tuple[int, ...] = ()
    auto_unscanned: bool = False
    import_enabled: bool = False
    force: bool = False
    base_url: str = "http://127.0.0.1:8080"
    request_timeout: float = 30.0
    report_path: Path | None = None
    log_path: Path | None = None


class ReadOnlyLibrary:
    """SQLite Library lookup opened with mode=ro and PRAGMA query_only."""

    def __init__(self, database: Path):
        self.database = database
        try:
            uri = database.resolve(strict=True).as_uri() + "?mode=ro"
            self.connection = sqlite3.connect(uri, uri=True)
            self.connection.row_factory = sqlite3.Row
            self.connection.execute("PRAGMA query_only = ON")
        except (OSError, sqlite3.Error) as error:
            raise BatchError(
                "selection",
                "DatabaseOpenFailed",
                f"cannot open Library SQLite database read-only at {database}: {error}",
            ) from error

    def close(self) -> None:
        self.connection.close()

    def _track_from_row(self, row: sqlite3.Row | None) -> Track | None:
        if row is None:
            return None
        return Track(
            track_id=row["track_id"],
            title=row["title"],
            album_id=row["album_id"],
            album_title=row["album_title"],
            duration_ms=row["duration_ms"],
            media_file_id=row["media_file_id"],
            relative_path=row["relative_path"],
            file_size=row["file_size"],
            modified_ns=row["modified_ns"],
        )

    def get_track(self, track_id: int) -> Track | None:
        row = self.connection.execute(
            """
            SELECT t.id AS track_id, t.title, t.album_id, a.title AS album_title,
                   t.duration_ms, mf.id AS media_file_id, mf.path AS relative_path,
                   mf.file_size, mf.modified_ns
              FROM tracks t
              JOIN albums a ON a.id = t.album_id
              LEFT JOIN media_files mf
                ON mf.id = t.preferred_media_file_id AND mf.track_id = t.id
             WHERE t.id = ?
            """,
            (track_id,),
        ).fetchone()
        return self._track_from_row(row)

    def select(self, options: BatchOptions) -> list[Track]:
        try:
            if options.auto_unscanned:
                rows = self.connection.execute(
                    """
                    SELECT t.id AS track_id, t.title, t.album_id,
                           a.title AS album_title, t.duration_ms,
                           mf.id AS media_file_id, mf.path AS relative_path,
                           mf.file_size, mf.modified_ns
                      FROM tracks t
                      JOIN albums a ON a.id = t.album_id
                      JOIN media_files mf
                        ON mf.id = t.preferred_media_file_id AND mf.track_id = t.id
                     WHERE NOT EXISTS (
                       SELECT 1 FROM track_enrichment e WHERE e.track_id = t.id
                     )
                     ORDER BY t.id
                    """
                ).fetchall()
                return [self._track_from_row(row) for row in rows if row is not None]

            if options.album_id is not None:
                album = self.connection.execute(
                    "SELECT 1 FROM albums WHERE id = ?", (options.album_id,)
                ).fetchone()
                if album is None:
                    raise BatchError(
                        "selection",
                        "AlbumNotFound",
                        f"Album {options.album_id} does not exist",
                    )
                rows = self.connection.execute(
                    """
                    SELECT t.id AS track_id, t.title, t.album_id,
                           a.title AS album_title, t.duration_ms,
                           mf.id AS media_file_id, mf.path AS relative_path,
                           mf.file_size, mf.modified_ns
                      FROM tracks t
                      JOIN albums a ON a.id = t.album_id
                      LEFT JOIN media_files mf
                        ON mf.id = t.preferred_media_file_id AND mf.track_id = t.id
                     WHERE t.album_id = ?
                     ORDER BY t.id
                    """,
                    (options.album_id,),
                ).fetchall()
                return [self._track_from_row(row) for row in rows if row is not None]

            selected: list[Track] = []
            for track_id in options.track_ids:
                selected.append(
                    self.get_track(track_id)
                    or Track(
                        track_id=track_id,
                        title=None,
                        album_id=None,
                        album_title=None,
                        duration_ms=None,
                        media_file_id=None,
                        relative_path=None,
                        file_size=None,
                        modified_ns=None,
                    )
                )
            return selected
        except sqlite3.Error as error:
            raise BatchError(
                "selection", "DatabaseQueryFailed", f"Library lookup failed: {error}"
            ) from error

    def has_enrichment(self, track_id: int) -> bool:
        """Recheck the skip contract if another importer wins a selection race."""

        try:
            row = self.connection.execute(
                "SELECT 1 FROM track_enrichment WHERE track_id = ?",
                (track_id,),
            ).fetchone()
            return row is not None
        except sqlite3.Error as error:
            raise BatchError(
                "selection", "DatabaseQueryFailed", f"Enrichment lookup failed: {error}"
            ) from error


class _NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req: Request, fp: Any, code: int, msg: str, headers: Any, newurl: str) -> None:
        return None


class HttpImporter:
    """POST only to the configured enrichment route; no redirects or proxies."""

    def __init__(self, base_url: str, timeout: float = 30.0, require_absent: bool = False):
        parsed = urlsplit(base_url)
        if (
            parsed.scheme not in {"http", "https"}
            or not parsed.netloc
            or parsed.query
            or parsed.fragment
            or parsed.username
            or parsed.password
        ):
            raise BatchError(
                "setup",
                "InvalidBaseUrl",
                "--base-url must be an HTTP(S) origin/base path without credentials, query, or fragment",
            )
        if not finite_number(timeout) or timeout <= 0:
            raise BatchError(
                "setup", "InvalidTimeout", "--request-timeout must be a finite value greater than zero"
            )
        self.endpoint = base_url.rstrip("/") + "/api/enrichment/import"
        self.timeout = timeout
        self.require_absent = require_absent
        self.opener = build_opener(ProxyHandler({}), _NoRedirect())

    def import_sidecar(self, media_file_id: int, sidecar: dict[str, Any]) -> dict[str, Any]:
        payload_value = {"media_file_id": media_file_id, "sidecar": sidecar}
        if self.require_absent:
            payload_value["require_absent"] = True
        payload = canonical_json(payload_value)
        request = Request(
            self.endpoint,
            data=payload,
            method="POST",
            headers={
                "Content-Type": "application/json",
                "Accept": "application/json",
                "User-Agent": f"my-buddy-matt-essentia-batch/{RUNNER_VERSION}",
            },
        )
        try:
            with self.opener.open(request, timeout=self.timeout) as response:
                status = response.status
                body = response.read(1024 * 1024 + 1)
        except HTTPError as error:
            body = error.read(64 * 1024).decode("utf-8", errors="replace").strip()
            if self.require_absent and error.code == 409:
                return {"already_present": True, "message": body}
            raise BatchError(
                "import",
                "HttpStatus",
                f"POST {self.endpoint} returned HTTP {error.code}: {body}",
            ) from error
        except (URLError, OSError) as error:
            raise BatchError(
                "import",
                "TransportError",
                f"POST {self.endpoint} failed: {error}",
            ) from error
        if status != 201:
            raise BatchError(
                "import",
                "HttpStatus",
                f"POST {self.endpoint} returned HTTP {status}, expected 201",
            )
        if len(body) > 1024 * 1024:
            raise BatchError("import", "InvalidResponse", "import response exceeded 1 MiB")
        try:
            decoded = json.loads(body)
        except (UnicodeDecodeError, json.JSONDecodeError) as error:
            raise BatchError(
                "import", "InvalidResponse", f"import response was not JSON: {error}"
            ) from error
        if not isinstance(decoded, dict):
            raise BatchError(
                "import", "InvalidResponse", "import response must be a JSON object"
            )
        return decoded


def resolve_media_file(music_dir: Path, relative_path: str) -> Path:
    if not relative_path or any(
        component in {"", ".", ".."} for component in relative_path.split("/")
    ):
        raise BatchError(
            "source", "InvalidRelativePath", f"invalid Media File relative path {relative_path!r}"
        )
    relative = Path(relative_path)
    if relative.is_absolute():
        raise BatchError(
            "source", "InvalidRelativePath", f"absolute Media File path is forbidden: {relative_path!r}"
        )
    try:
        root = music_dir.resolve(strict=True)
        if not root.is_dir():
            raise BatchError(
                "source", "InvalidMusicDir", f"Music folder is not a directory: {music_dir}"
            )
        resolved = root.joinpath(relative).resolve(strict=True)
        resolved.relative_to(root)
    except ValueError as error:
        raise BatchError(
            "source",
            "OutsideMusicDir",
            f"Media File {relative_path!r} resolves outside the Music folder",
        ) from error
    except OSError as error:
        raise BatchError(
            "source",
            "SourceUnavailable",
            f"cannot resolve Media File {relative_path!r}: {error}",
        ) from error
    try:
        mode = resolved.stat().st_mode
    except OSError as error:
        raise BatchError(
            "source", "SourceUnavailable", f"cannot inspect Media File {resolved}: {error}"
        ) from error
    if not stat.S_ISREG(mode):
        raise BatchError(
            "source", "NotRegularFile", f"Media File is not a regular file: {resolved}"
        )
    return resolved


def snapshot_source(music_dir: Path, relative_path: str) -> SourceSnapshot:
    path = resolve_media_file(music_dir, relative_path)
    try:
        before = path.stat()
        digest = sha256_file(path)
        after = path.stat()
    except OSError as error:
        raise BatchError(
            "source", "SourceReadFailed", f"cannot read Media File {path}: {error}"
        ) from error
    if (before.st_size, before.st_mtime_ns) != (after.st_size, after.st_mtime_ns):
        raise BatchError(
            "source",
            "SourceChanged",
            f"Media File changed while being hashed: {relative_path}",
        )
    return SourceSnapshot(
        path=path,
        sha256=digest,
        file_size=after.st_size,
        modified_ns=after.st_mtime_ns,
    )


def _require_object(value: Any, path: str) -> dict[str, Any]:
    if not isinstance(value, dict):
        raise BatchError("sidecar", "InvalidSidecar", f"{path} must be an object")
    return value


def _require_fields(
    value: dict[str, Any], required: Iterable[str], allowed: Iterable[str], path: str
) -> None:
    required_set = set(required)
    allowed_set = set(allowed)
    missing = sorted(required_set - value.keys())
    extra = sorted(value.keys() - allowed_set)
    if missing or extra:
        raise BatchError(
            "sidecar",
            "InvalidSidecar",
            f"{path} has missing fields {missing} and unknown fields {extra}",
        )


def _optional_finite(value: Any, path: str) -> None:
    if value is not None and not finite_number(value):
        raise BatchError(
            "sidecar", "InvalidSidecar", f"{path} must be a finite number or null"
        )


def validate_sidecar(sidecar: Any, expected_source_sha256: str) -> dict[str, Any]:
    """Validate the complete spike schema fields used by this runner.

    The HTTP API remains the final authority and independently revalidates the
    payload, model allowlist, preferred source, and current source hash.
    """

    sidecar = _require_object(sidecar, "sidecar")
    _require_fields(
        sidecar,
        {
            "schema_version",
            "created_utc",
            "source",
            "analyzer",
            "models",
            "status",
            "genres",
            "low_level",
            "runtime",
            "warnings",
            "errors",
        },
        {
            "schema_version",
            "created_utc",
            "usage",
            "source",
            "analyzer",
            "models",
            "status",
            "mean_embedding",
            "music_extractor_summary",
            "genres",
            "low_level",
            "runtime",
            "warnings",
            "errors",
        },
        "sidecar",
    )
    if sidecar["schema_version"] != SCHEMA_VERSION:
        raise BatchError(
            "sidecar", "InvalidSidecar", f"schema_version must be {SCHEMA_VERSION}"
        )
    if sidecar["status"] not in {"ok", "partial"}:
        raise BatchError(
            "sidecar", "InvalidSidecar", "only ok or partial sidecars can be imported"
        )
    if not isinstance(sidecar["created_utc"], str) or not sidecar["created_utc"]:
        raise BatchError("sidecar", "InvalidSidecar", "created_utc must be a nonempty string")
    mean_embedding = sidecar.get("mean_embedding")
    if mean_embedding is not None:
        if not isinstance(mean_embedding, list) or len(mean_embedding) != EMBEDDING_DIMENSIONS:
            raise BatchError(
                "sidecar",
                "InvalidSidecar",
                f"mean_embedding must contain exactly {EMBEDDING_DIMENSIONS} values or be null",
            )
        for index, value in enumerate(mean_embedding):
            if not finite_number(value):
                raise BatchError(
                    "sidecar",
                    "InvalidSidecar",
                    f"mean_embedding[{index}] must be a finite number",
                )
    if sidecar.get("music_extractor_summary") is not None:
        validate_music_extractor_summary(sidecar["music_extractor_summary"])

    source = _require_object(sidecar["source"], "sidecar.source")
    _require_fields(
        source,
        {"sha256", "duration_seconds"},
        {"filename", "format", "sha256", "duration_seconds"},
        "sidecar.source",
    )
    if source["sha256"] != expected_source_sha256:
        raise BatchError(
            "sidecar",
            "SourceHashMismatch",
            f"sidecar source SHA256 {source['sha256']!r} does not match actual {expected_source_sha256}",
        )
    if not finite_number(source["duration_seconds"]) or source["duration_seconds"] <= 0:
        raise BatchError(
            "sidecar", "InvalidSidecar", "source.duration_seconds must be greater than zero"
        )

    analyzer = _require_object(sidecar["analyzer"], "sidecar.analyzer")
    _require_fields(
        analyzer,
        {"name", "version", "runtime"},
        {"name", "version", "runtime", "numpy_version", "ffmpeg_version"},
        "sidecar.analyzer",
    )
    if analyzer["name"] != "essentia" or not all(
        isinstance(analyzer[field], str) and analyzer[field].strip()
        for field in ("version", "runtime")
    ):
        raise BatchError(
            "sidecar", "InvalidSidecar", "analyzer name/version/runtime provenance is invalid"
        )

    models = _require_object(sidecar["models"], "sidecar.models")
    _require_fields(models, {"embedding", "classifier"}, {"embedding", "classifier"}, "sidecar.models")
    for role, expected_hash in (
        ("embedding", EMBEDDING_SHA256),
        ("classifier", CLASSIFIER_SHA256),
    ):
        model = _require_object(models[role], f"sidecar.models.{role}")
        _require_fields(
            model,
            {"name", "version", "sha256", "url"},
            {"name", "version", "release_date", "framework_version", "sha256", "url"},
            f"sidecar.models.{role}",
        )
        if model["sha256"] != expected_hash or not all(
            isinstance(model[field], str) and model[field].strip()
            for field in ("name", "version", "url")
        ):
            raise BatchError(
                "sidecar",
                "InvalidSidecar",
                f"models.{role} does not match the pinned model provenance",
            )

    genres = _require_object(sidecar["genres"], "sidecar.genres")
    _require_fields(
        genres,
        {
            "type",
            "aggregation",
            "frame_count",
            "threshold",
            "score_semantics",
            "scores",
            "labels_at_or_above_threshold",
        },
        {
            "type",
            "aggregation",
            "frame_count",
            "threshold",
            "score_semantics",
            "scores",
            "labels_at_or_above_threshold",
        },
        "sidecar.genres",
    )
    scores = genres["scores"]
    if genres["type"] != "multi-label" or not isinstance(scores, list) or len(scores) != GENRE_COUNT:
        raise BatchError(
            "sidecar", "InvalidSidecar", f"genres.scores must contain {GENRE_COUNT} multi-label scores"
        )
    if not isinstance(genres["frame_count"], int) or genres["frame_count"] < 1:
        raise BatchError("sidecar", "InvalidSidecar", "genres.frame_count must be at least 1")
    if not finite_number(genres["threshold"]) or not 0 <= genres["threshold"] <= 1:
        raise BatchError("sidecar", "InvalidSidecar", "genres.threshold must be in 0..=1")
    indices: set[int] = set()
    labels: set[str] = set()
    normalized_labels: set[str] = set()
    for position, entry in enumerate(scores):
        entry = _require_object(entry, f"sidecar.genres.scores[{position}]")
        _require_fields(entry, {"index", "label", "score"}, {"index", "label", "score"}, "genre score")
        index = entry["index"]
        label = entry["label"]
        score = entry["score"]
        if not isinstance(index, int) or isinstance(index, bool) or not 0 <= index < GENRE_COUNT:
            raise BatchError("sidecar", "InvalidSidecar", "genre score index is invalid")
        if not isinstance(label, str) or not normalized_label(label):
            raise BatchError("sidecar", "InvalidSidecar", "genre label is invalid")
        if not finite_number(score) or not 0 <= score <= 1:
            raise BatchError("sidecar", "InvalidSidecar", "genre score must be finite and in 0..=1")
        folded = normalized_label(label)
        if index in indices or label in labels or folded in normalized_labels:
            raise BatchError("sidecar", "InvalidSidecar", "duplicate genre index or label")
        indices.add(index)
        labels.add(label)
        normalized_labels.add(folded)
    if indices != set(range(GENRE_COUNT)):
        raise BatchError("sidecar", "InvalidSidecar", "genre score indices must cover 0..86")
    threshold_labels = genres["labels_at_or_above_threshold"]
    if not isinstance(threshold_labels, list) or not all(
        isinstance(label, str) for label in threshold_labels
    ) or len(set(threshold_labels)) != len(threshold_labels):
        raise BatchError("sidecar", "InvalidSidecar", "threshold labels must be unique strings")

    low_level = _require_object(sidecar["low_level"], "sidecar.low_level")
    low_fields = {"bpm", "bpm_confidence", "key", "scale", "key_strength", "energy", "loudness"}
    _require_fields(low_level, low_fields, low_fields, "sidecar.low_level")
    for field in ("bpm", "bpm_confidence", "key_strength"):
        _optional_finite(low_level[field], f"sidecar.low_level.{field}")
    for field in ("key", "scale"):
        if low_level[field] is not None and not isinstance(low_level[field], str):
            raise BatchError("sidecar", "InvalidSidecar", f"low_level.{field} must be a string or null")
    energy = low_level["energy"]
    if energy is not None:
        energy = _require_object(energy, "sidecar.low_level.energy")
        _require_fields(
            energy,
            {"sum_squared_samples", "rms", "rms_dbfs", "definition"},
            {"algorithm", "sum_squared_samples", "rms", "rms_dbfs", "definition", "seconds"},
            "sidecar.low_level.energy",
        )
        for field in ("sum_squared_samples", "rms", "rms_dbfs", "seconds"):
            if field in energy:
                _optional_finite(energy[field], f"sidecar.low_level.energy.{field}")
        if not finite_number(energy["sum_squared_samples"]) or not finite_number(energy["rms"]):
            raise BatchError("sidecar", "InvalidSidecar", "energy sums and RMS must be finite")
    loudness = low_level["loudness"]
    if loudness is not None:
        loudness = _require_object(loudness, "sidecar.low_level.loudness")
        _require_fields(
            loudness,
            {"algorithm", "integrated_lufs", "loudness_range_lu", "true_peak_dbfs"},
            {"algorithm", "integrated_lufs", "loudness_range_lu", "true_peak_dbfs"},
            "sidecar.low_level.loudness",
        )
        for field in ("integrated_lufs", "loudness_range_lu", "true_peak_dbfs"):
            _optional_finite(loudness[field], f"sidecar.low_level.loudness.{field}")

    runtime = _require_object(sidecar["runtime"], "sidecar.runtime")
    _require_fields(
        runtime,
        {"genre_wall_seconds", "genre_peak_rss_bytes"},
        {
            "genre_wall_seconds",
            "genre_peak_rss_bytes",
            "genre_internal_seconds",
            "music_extractor_wall_seconds",
            "music_extractor_peak_rss_bytes",
            "low_level_wall_seconds",
            "low_level_peak_rss_bytes",
            "loudness_wall_seconds",
            "loudness_peak_rss_bytes",
        },
        "sidecar.runtime",
    )
    for field, value in runtime.items():
        if not finite_number(value) or value < 0:
            raise BatchError("sidecar", "InvalidSidecar", f"runtime.{field} must be nonnegative")
    if not isinstance(runtime["genre_peak_rss_bytes"], int):
        raise BatchError("sidecar", "InvalidSidecar", "genre_peak_rss_bytes must be an integer")

    if not isinstance(sidecar["warnings"], list) or not all(
        isinstance(warning, str) for warning in sidecar["warnings"]
    ):
        raise BatchError("sidecar", "InvalidSidecar", "warnings must be an array of strings")
    if not isinstance(sidecar["errors"], list):
        raise BatchError("sidecar", "InvalidSidecar", "errors must be an array")
    for error in sidecar["errors"]:
        error = _require_object(error, "sidecar.errors[]")
        if not all(isinstance(error.get(field), str) for field in ("stage", "type", "message")):
            raise BatchError("sidecar", "InvalidSidecar", "each error needs stage/type/message strings")
    return sidecar


def null_low_level() -> dict[str, Any]:
    return {
        "bpm": None,
        "bpm_confidence": None,
        "key": None,
        "scale": None,
        "key_strength": None,
        "energy": None,
        "loudness": None,
    }


def peak_rss_bytes() -> int:
    usage = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
    return int(usage if sys.platform == "darwin" else usage * 1024)


def suppress_essentia_logging(essentia: Any) -> None:
    """Keep repeated native diagnostics out of logs; structured failures remain in reports."""

    essentia.log.debugLevels = essentia.ENone
    essentia.log.infoActive = False
    essentia.log.warningActive = False
    essentia.log.errorActive = False


class EssentiaAnalyzer:
    """Pinned local Discogs-EffNet/MTG-Jamendo adapter; performs no downloads."""

    def __init__(self, models_dir: Path, ffmpeg: str = "ffmpeg"):
        try:
            # Must be set before TensorFlow is imported by Essentia.
            os.environ["TF_CPP_MIN_LOG_LEVEL"] = "3"
            import essentia

            suppress_essentia_logging(essentia)
            import essentia.standard as es
            import numpy as np

            if not all(
                hasattr(es, name)
                for name in (
                    "TensorflowPredict2D",
                    "TensorflowPredictEffnetDiscogs",
                    "MusicExtractor",
                )
            ):
                raise ImportError(
                    "essentia-standard does not expose the required TensorFlow/MusicExtractor "
                    "algorithms; do not install the non-TensorFlow essentia package alongside it"
                )
        except ImportError as error:
            raise BatchError(
                "setup",
                "MissingEssentia",
                "Essentia/NumPy/TensorFlow runtime is unavailable. Run the separate explicit "
                f"setup steps in docs/essentia-batch.md first: {error}",
            ) from error

        self.es = es
        self.np = np
        self.models_dir = models_dir
        self.ffmpeg = ffmpeg
        self.threshold = 0.5
        paths = {
            "embedding": models_dir / EMBEDDING_FILENAME,
            "classifier": models_dir / CLASSIFIER_FILENAME,
            "embedding_metadata": models_dir / EMBEDDING_METADATA_FILENAME,
            "classifier_metadata": models_dir / CLASSIFIER_METADATA_FILENAME,
        }
        expected_hashes = {
            "embedding": EMBEDDING_SHA256,
            "classifier": CLASSIFIER_SHA256,
            "embedding_metadata": EMBEDDING_METADATA_SHA256,
            "classifier_metadata": CLASSIFIER_METADATA_SHA256,
        }
        actual_hashes: dict[str, str] = {}
        for role, path in paths.items():
            try:
                actual_hashes[role] = sha256_file(path)
            except OSError as error:
                raise BatchError(
                    "setup", "ModelUnavailable", f"cannot read required local model artifact {path}: {error}"
                ) from error
            if actual_hashes[role] != expected_hashes[role]:
                raise BatchError(
                    "setup",
                    "ModelHashMismatch",
                    f"{path} SHA256 is {actual_hashes[role]}, expected {expected_hashes[role]}; "
                    "the runner never downloads replacements",
                )

        try:
            embedding_metadata = json.loads(paths["embedding_metadata"].read_text(encoding="utf-8"))
            classifier_metadata = json.loads(paths["classifier_metadata"].read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            raise BatchError("setup", "InvalidModelMetadata", f"cannot load model metadata: {error}") from error
        if not isinstance(embedding_metadata, dict) or not isinstance(classifier_metadata, dict):
            raise BatchError(
                "setup", "InvalidModelMetadata", "model metadata must contain JSON objects"
            )
        classes = classifier_metadata.get("classes")
        if (
            not isinstance(classes, list)
            or len(classes) != GENRE_COUNT
            or not all(isinstance(label, str) and label for label in classes)
            or len({normalized_label(label) for label in classes}) != GENRE_COUNT
        ):
            raise BatchError(
                "setup", "InvalidModelMetadata", "classifier metadata must contain 87 unique classes"
            )
        self.classes = classes
        self.paths = paths
        self.actual_hashes = actual_hashes
        try:
            self.essentia_version = str(essentia.__version__)
        except AttributeError:
            self.essentia_version = "unknown"
        try:
            from importlib.metadata import version

            self.runtime_version = version("essentia-tensorflow")
        except Exception:
            self.runtime_version = "unknown"
        self.numpy_version = str(np.__version__)
        self.ffmpeg_version = self._ffmpeg_version()
        try:
            self.embedding_model = es.TensorflowPredictEffnetDiscogs(
                graphFilename=str(paths["embedding"]), output="PartitionedCall:1"
            )
            self.classifier_model = es.TensorflowPredict2D(
                graphFilename=str(paths["classifier"]),
                input="model/Placeholder",
                output="model/Sigmoid",
            )
            self.music_extractor = es.MusicExtractor()
        except Exception as error:
            raise BatchError(
                "setup",
                "ModelInitializationFailed",
                f"could not initialize local Essentia models/extractors: {error}",
            ) from error
        self._identity = {
            "implementation": f"my-buddy-matt/essentia-analyzer-v{RUNNER_VERSION}",
            "analyzer": {
                "name": "essentia",
                "version": self.essentia_version,
                "runtime_version": self.runtime_version,
                "numpy_version": self.numpy_version,
                "ffmpeg_version": self.ffmpeg_version,
            },
            "models": MODEL_PROVENANCE,
            "model_metadata_sha256": {
                "embedding": actual_hashes["embedding_metadata"],
                "classifier": actual_hashes["classifier_metadata"],
            },
            "inference": {
                "embedding_sample_rate": 16000,
                "low_level_sample_rate": 44100,
                "classifier_input": "model/Placeholder",
                "classifier_output": "model/Sigmoid",
                "aggregation": "arithmetic mean over embedding timestamps",
                "mean_embedding": (
                    f"{EMBEDDING_DIMENSIONS} float32 values; arithmetic mean over "
                    "embedding timestamps; stored as little-endian BLOB"
                ),
                "music_extractor_summary": (
                    "summary Pool only; frames Pool discarded without inspection; "
                    f"compact key-sorted JSON limited to {MUSIC_EXTRACTOR_SUMMARY_MAX_BYTES} bytes"
                ),
                "threshold": self.threshold,
                "loudness": "FFmpeg ebur128=peak=true",
            },
        }

    def _ffmpeg_version(self) -> str:
        try:
            result = subprocess.run(
                [self.ffmpeg, "-version"],
                check=False,
                capture_output=True,
                text=True,
                timeout=10,
            )
        except (OSError, subprocess.SubprocessError) as error:
            raise BatchError("setup", "FfmpegUnavailable", f"cannot execute {self.ffmpeg}: {error}") from error
        if result.returncode != 0:
            raise BatchError(
                "setup", "FfmpegUnavailable", f"{self.ffmpeg} -version returned {result.returncode}"
            )
        return result.stdout.splitlines()[0] if result.stdout else "unknown"

    def identity(self) -> dict[str, Any]:
        return copy.deepcopy(self._identity)

    def _loudness(self, path: Path) -> dict[str, Any]:
        try:
            result = subprocess.run(
                [
                    self.ffmpeg,
                    "-hide_banner",
                    "-nostats",
                    "-i",
                    str(path),
                    "-filter_complex",
                    "ebur128=peak=true",
                    "-f",
                    "null",
                    "-",
                ],
                check=False,
                capture_output=True,
                text=True,
                timeout=300,
            )
        except (OSError, subprocess.SubprocessError) as error:
            raise RuntimeError(f"FFmpeg loudness analysis failed: {error}") from error
        output = result.stderr
        if result.returncode != 0:
            raise RuntimeError(f"FFmpeg loudness returned {result.returncode}: {output[-2000:]}")
        patterns = {
            "integrated_lufs": r"Integrated loudness:.*?I:\s*([+-]?(?:\d+(?:\.\d*)?|\.\d+))\s+LUFS",
            "loudness_range_lu": r"Loudness range:.*?LRA:\s*([+-]?(?:\d+(?:\.\d*)?|\.\d+))\s+LU",
            "true_peak_dbfs": r"True peak:.*?Peak:\s*([+-]?(?:\d+(?:\.\d*)?|\.\d+))\s+dBFS",
        }
        values: dict[str, float] = {}
        for field, pattern in patterns.items():
            matches = re.findall(pattern, output, flags=re.DOTALL)
            if not matches:
                raise RuntimeError(f"could not parse FFmpeg {field} from ebur128 summary")
            values[field] = float(matches[-1])
        return {"algorithm": "FFmpeg ebur128=peak=true", **values}

    def analyze(self, source: AnalysisSource) -> dict[str, Any]:
        errors: list[dict[str, str]] = []
        warnings = [LICENSE_WARNING]
        genre_started = time.perf_counter()
        # Genre is required: failure here invalidates the whole Track result.
        try:
            audio_16k = self.es.MonoLoader(
                filename=str(source.path), sampleRate=16000, resampleQuality=4
            )()
            source.duration_seconds = len(audio_16k) / 16000.0
            embeddings = self.embedding_model(audio_16k)
            mean_embedding = compute_mean_embedding(embeddings, self.np)
            predictions = self.np.asarray(self.classifier_model(embeddings), dtype=float)
            if (
                predictions.ndim != 2
                or predictions.shape[0] < 1
                or predictions.shape[1] != GENRE_COUNT
            ):
                raise RuntimeError(f"unexpected classifier prediction shape {predictions.shape}")
            means = predictions.mean(axis=0)
            scores = [
                {"index": index, "label": label, "score": float(means[index])}
                for index, label in enumerate(self.classes)
            ]
            genres = {
                "type": "multi-label",
                "aggregation": "arithmetic mean over embedding timestamps",
                "frame_count": int(predictions.shape[0]),
                "threshold": self.threshold,
                "score_semantics": (
                    "independent sigmoid scores; not mutually exclusive probabilities; "
                    "threshold is illustrative, not calibrated"
                ),
                "scores": scores,
                "labels_at_or_above_threshold": [
                    entry["label"] for entry in scores if entry["score"] >= self.threshold
                ],
            }
            # The genre result owns its scores; release large inference inputs
            # before MusicExtractor allocates its summary and frames Pools.
            del audio_16k, embeddings, predictions, means
        except Exception as error:
            raise BatchError("genres", type(error).__name__, str(error)) from error
        genre_wall = time.perf_counter() - genre_started

        # MusicExtractor returns aggregate and per-frame Pools. Only the summary
        # Pool is inspected; release the frames Pool before any further work.
        summary_started = time.perf_counter()
        try:
            summary_pool, frames_pool = self.music_extractor(str(source.path))
            del frames_pool
            music_extractor_summary = music_extractor_summary_from_pool(summary_pool)
            del summary_pool
        except Exception as error:
            raise BatchError(
                "music_extractor", type(error).__name__, str(error)
            ) from error
        summary_wall = time.perf_counter() - summary_started

        low_level = null_low_level()
        low_started = time.perf_counter()
        try:
            audio = self.es.MonoLoader(
                filename=str(source.path), sampleRate=44100, resampleQuality=4
            )()
            rhythm = self.es.RhythmExtractor2013(method="multifeature")(audio)
            key, scale, key_strength = self.es.KeyExtractor()(audio)
            sum_squares = float(self.es.Energy()(audio))
            if len(audio) == 0 or sum_squares < 0:
                raise RuntimeError("invalid empty audio or negative energy")
            rms = math.sqrt(sum_squares / len(audio))
            low_level = {
                "bpm": float(rhythm[0]),
                "bpm_confidence": float(rhythm[2]),
                "key": str(key),
                "scale": str(scale),
                "key_strength": float(key_strength),
                "energy": {
                    "algorithm": "Energy on the complete 44.1 kHz mono signal",
                    "definition": "sum(x[i]^2); RMS=sqrt(energy/sample_count); RMS dBFS=20*log10(RMS)",
                    "sum_squared_samples": sum_squares,
                    "rms": rms,
                    "rms_dbfs": 20 * math.log10(rms) if rms > 0 else None,
                },
                "loudness": None,
            }
        except Exception as error:
            low_level = null_low_level()
            errors.append(error_dict("low_level", type(error).__name__, str(error)))
        low_wall = time.perf_counter() - low_started

        loudness_started = time.perf_counter()
        try:
            loudness = self._loudness(source.path)
            low_level["loudness"] = loudness
            if loudness["true_peak_dbfs"] > 0:
                warnings.append("True peak exceeds 0 dBFS; preserved without clipping or normalization.")
        except Exception as error:
            low_level["loudness"] = None
            errors.append(error_dict("loudness", type(error).__name__, str(error)))
        loudness_wall = time.perf_counter() - loudness_started

        return {
            "status": "partial" if errors else "ok",
            "analyzer": {
                "name": "essentia",
                "version": self.essentia_version,
                "runtime": f"essentia-tensorflow=={self.runtime_version}; CPU",
                "numpy_version": self.numpy_version,
                "ffmpeg_version": self.ffmpeg_version,
            },
            "models": copy.deepcopy(MODEL_PROVENANCE),
            "mean_embedding": mean_embedding,
            "music_extractor_summary": music_extractor_summary,
            "genres": genres,
            "low_level": low_level,
            "runtime": {
                "genre_wall_seconds": genre_wall,
                "genre_peak_rss_bytes": peak_rss_bytes(),
                "music_extractor_wall_seconds": summary_wall,
                "music_extractor_peak_rss_bytes": peak_rss_bytes(),
                "low_level_wall_seconds": low_wall,
                "low_level_peak_rss_bytes": peak_rss_bytes(),
                "loudness_wall_seconds": loudness_wall,
                "loudness_peak_rss_bytes": peak_rss_bytes(),
            },
            "warnings": warnings,
            "errors": errors,
        }


def validate_options(options: BatchOptions) -> None:
    has_explicit_selection = options.album_id is not None or bool(options.track_ids)
    if options.auto_unscanned:
        if has_explicit_selection:
            raise BatchError(
                "selection",
                "InvalidSelection",
                "automatic unscanned mode cannot be combined with Album or Track IDs",
            )
        if not options.import_enabled:
            raise BatchError(
                "selection",
                "AutomaticImportRequired",
                "automatic unscanned mode must import results so completed Tracks stay scanned",
            )
        if options.force:
            raise BatchError(
                "selection",
                "AutomaticForceRejected",
                "--force is only valid with an explicit Album or Track selection",
            )
    elif not has_explicit_selection or (options.album_id is not None and options.track_ids):
        raise BatchError(
            "selection",
            "InvalidSelection",
            "select exactly one Album, one or more explicit Track IDs, or automatic unscanned mode",
        )
    if len(set(options.track_ids)) != len(options.track_ids):
        raise BatchError(
            "selection", "InvalidSelection", "explicit Track IDs must not contain duplicates"
        )


class BatchRunner:
    def __init__(
        self,
        options: BatchOptions,
        analyzer: Any,
        importer: Any | None = None,
    ):
        validate_options(options)
        self.options = options
        self.analyzer = analyzer
        self.importer = importer
        self.music_dir = options.music_dir.resolve(strict=True)
        self.database_path = options.database.resolve(strict=True)
        if not self.music_dir.is_dir():
            raise BatchError("setup", "InvalidMusicDir", f"not a directory: {options.music_dir}")
        self.output_dir = options.output_dir.resolve()
        try:
            self.output_dir.relative_to(self.music_dir)
        except ValueError:
            pass
        else:
            raise BatchError(
                "setup",
                "OutputInsideMusicDir",
                "output directory must be outside the read-only Music folder",
            )
        self.output_dir.mkdir(parents=True, exist_ok=True)
        self.state_path = self.output_dir / "batch-state.json"
        self.report_path = (options.report_path or self.output_dir / "batch-report.json").resolve()
        try:
            self.report_path.relative_to(self.music_dir)
        except ValueError:
            pass
        else:
            raise BatchError(
                "setup",
                "OutputInsideMusicDir",
                "report path must be outside the read-only Music folder",
            )
        if self.report_path in {self.database_path, self.state_path}:
            raise BatchError(
                "setup",
                "InvalidReportPath",
                "report path must not overwrite the Library database or resume state",
            )
        self.library = ReadOnlyLibrary(self.database_path)
        self.state = self._load_state()
        identity = analyzer.identity()
        self.analysis_fingerprint = sha256_bytes(
            canonical_json({"runner": RUNNER_VERSION, "schema": SCHEMA_VERSION, "identity": identity})
        )
        if options.import_enabled and self.importer is None:
            self.importer = HttpImporter(
                options.base_url,
                options.request_timeout,
                require_absent=options.auto_unscanned,
            )

    def close(self) -> None:
        self.library.close()

    def _load_state(self) -> dict[str, Any]:
        if not self.state_path.exists():
            return {
                "schema_version": STATE_SCHEMA_VERSION,
                "database_path": str(self.database_path),
                "music_dir": str(self.music_dir),
                "tracks": {},
            }
        try:
            state = json.loads(self.state_path.read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as error:
            raise BatchError(
                "resume", "InvalidState", f"cannot load {self.state_path}: {error}"
            ) from error
        if (
            not isinstance(state, dict)
            or state.get("schema_version") != STATE_SCHEMA_VERSION
            or not isinstance(state.get("tracks"), dict)
        ):
            raise BatchError(
                "resume", "InvalidState", f"unsupported or malformed state file {self.state_path}"
            )
        if (
            state.get("database_path") != str(self.database_path)
            or state.get("music_dir") != str(self.music_dir)
        ):
            raise BatchError(
                "resume",
                "StateLibraryMismatch",
                f"{self.state_path} belongs to a different Library database or Music folder; "
                "use a separate output directory",
            )
        return state

    def _save_state(self) -> None:
        atomic_write_json(self.state_path, self.state)

    def _sidecar_path(self, track: Track, source_hash: str) -> Path:
        assert track.media_file_id is not None
        return self.output_dir / (
            f"track-{track.track_id}-media-{track.media_file_id}-{source_hash}.essentia.json"
        )

    def _reusable_sidecar(
        self, track: Track, snapshot: SourceSnapshot, sidecar_path: Path
    ) -> tuple[dict[str, Any], dict[str, Any]] | None:
        if self.options.force:
            return None
        entry = self.state["tracks"].get(str(track.track_id))
        if not isinstance(entry, dict):
            return None
        expected = {
            "media_file_id": track.media_file_id,
            "source_path": track.relative_path,
            "source_sha256": snapshot.sha256,
            "sidecar_file": sidecar_path.name,
            "analysis_fingerprint": self.analysis_fingerprint,
        }
        if any(entry.get(field) != value for field, value in expected.items()):
            return None
        try:
            raw = sidecar_path.read_bytes()
            if sha256_bytes(raw) != entry.get("sidecar_sha256"):
                return None
            sidecar = json.loads(raw)
            validate_sidecar(sidecar, snapshot.sha256)
        except (OSError, json.JSONDecodeError, BatchError):
            return None
        return sidecar, entry

    def _check_current_preference(self, track: Track, stage: str) -> Track:
        current = self.library.get_track(track.track_id)
        if current is None:
            raise BatchError(stage, "StaleSource", f"Track {track.track_id} no longer exists")
        if (
            current.media_file_id != track.media_file_id
            or current.relative_path != track.relative_path
        ):
            raise BatchError(
                stage,
                "StalePreferredSource",
                f"Track {track.track_id} Preferred Media File changed during processing; "
                "rerun to select the new source",
            )
        return current

    def _check_current_source(self, track: Track, expected_hash: str) -> None:
        current = self._check_current_preference(track, "import")
        current_snapshot = snapshot_source(self.music_dir, current.relative_path or "")
        if current_snapshot.sha256 != expected_hash:
            raise BatchError(
                "import",
                "SourceHashMismatch",
                f"Media File changed before import: sidecar has {expected_hash}, "
                f"current file has {current_snapshot.sha256}",
            )

    def _process_track(self, selected: Track) -> dict[str, Any]:
        track = self.library.get_track(selected.track_id) or selected
        if track.media_file_id is None or not track.relative_path:
            raise BatchError(
                "selection",
                "MissingPreferredMediaFile",
                f"Track {track.track_id} does not exist or has no current Preferred Media File",
            )
        snapshot = snapshot_source(self.music_dir, track.relative_path)
        if self.options.auto_unscanned and self.library.has_enrichment(track.track_id):
            return {
                "outcome": "ok",
                "track_id": track.track_id,
                "title": track.title,
                "album_id": track.album_id,
                "album_title": track.album_title,
                "media_file_id": track.media_file_id,
                "source_path": track.relative_path,
                "source_sha256": snapshot.sha256,
                "sidecar_path": None,
                "sidecar_status": None,
                "analysis": "already-scanned",
                "import": "not-required",
                "warnings": [],
                "errors": [],
            }
        source = AnalysisSource(
            track_id=track.track_id,
            media_file_id=track.media_file_id,
            path=snapshot.path,
            relative_path=track.relative_path,
            sha256=snapshot.sha256,
            duration_seconds=(track.duration_ms or 0) / 1000.0,
        )
        sidecar_path = self._sidecar_path(track, snapshot.sha256)
        reusable = self._reusable_sidecar(track, snapshot, sidecar_path)
        if reusable is None:
            analysis = self.analyzer.analyze(source)
            if not isinstance(analysis, dict):
                raise BatchError("analysis", "InvalidAnalyzerResult", "analyzer result must be an object")
            # Re-hash after analysis so a changed file can never be imported
            # under the hash of its previous contents.
            after = snapshot_source(self.music_dir, track.relative_path)
            if after.sha256 != snapshot.sha256:
                raise BatchError(
                    "source",
                    "SourceChanged",
                    f"Media File changed during analysis: before {snapshot.sha256}, after {after.sha256}",
                )
            self._check_current_preference(track, "source")
            sidecar = {
                "schema_version": SCHEMA_VERSION,
                "created_utc": utc_now(),
                "usage": USAGE,
                "source": {
                    "filename": Path(track.relative_path).name,
                    "format": Path(track.relative_path).suffix.lstrip("."),
                    "sha256": snapshot.sha256,
                    "duration_seconds": source.duration_seconds,
                },
                "status": analysis.get("status"),
                "analyzer": analysis.get("analyzer"),
                "models": analysis.get("models"),
                "mean_embedding": analysis.get("mean_embedding"),
                "music_extractor_summary": analysis.get("music_extractor_summary"),
                "genres": analysis.get("genres"),
                "low_level": analysis.get("low_level"),
                "runtime": analysis.get("runtime"),
                "warnings": analysis.get("warnings"),
                "errors": analysis.get("errors"),
            }
            validate_sidecar(sidecar, snapshot.sha256)
            raw = pretty_json(sidecar)
            atomic_write_bytes(sidecar_path, raw)
            entry = {
                "media_file_id": track.media_file_id,
                "source_path": track.relative_path,
                "source_sha256": snapshot.sha256,
                "sidecar_file": sidecar_path.name,
                "sidecar_sha256": sha256_bytes(raw),
                "analysis_fingerprint": self.analysis_fingerprint,
                "imported": False,
                "import_response": None,
            }
            self.state["tracks"][str(track.track_id)] = entry
            # Save analysis before HTTP so an interrupted import resumes without
            # repeating expensive inference.
            self._save_state()
            analysis_kind = "analyzed"
        else:
            sidecar, entry = reusable
            analysis_kind = "reused"

        import_kind = "not-requested"
        if self.options.import_enabled:
            if self.options.auto_unscanned and self.library.has_enrichment(track.track_id):
                # Another importer finished during analysis. The conditional
                # API request below still protects the remaining check/POST race.
                import_kind = "not-required"
            elif analysis_kind == "reused" and entry.get("imported") is True:
                import_kind = "already-imported"
            else:
                details = {
                    "track_id": track.track_id,
                    "title": track.title,
                    "album_id": track.album_id,
                    "album_title": track.album_title,
                    "media_file_id": track.media_file_id,
                    "source_path": track.relative_path,
                    "source_sha256": snapshot.sha256,
                    "sidecar_path": str(sidecar_path),
                    "sidecar_status": sidecar["status"],
                    "analysis": analysis_kind,
                    "warnings": sidecar["warnings"],
                    "errors": sidecar["errors"],
                }
                try:
                    self._check_current_source(track, snapshot.sha256)
                    if self.importer is None:
                        raise BatchError(
                            "import", "ImporterUnavailable", "no HTTP importer configured"
                        )
                    response = self.importer.import_sidecar(track.media_file_id, sidecar)
                    if isinstance(response, dict) and response.get("already_present") is True:
                        entry["imported"] = False
                        entry["import_response"] = response
                        entry["already_present_utc"] = utc_now()
                        self._save_state()
                        import_kind = "already-present"
                    else:
                        if (
                            not isinstance(response, dict)
                            or response.get("track_id") != track.track_id
                            or response.get("source_sha256") != snapshot.sha256
                        ):
                            raise BatchError(
                                "import",
                                "InvalidResponse",
                                f"import response does not confirm Track {track.track_id} "
                                f"and source {snapshot.sha256}",
                            )
                        entry["imported"] = True
                        entry["import_response"] = response
                        entry["imported_utc"] = utc_now()
                        self._save_state()
                        import_kind = "imported"
                except Exception as error:
                    if isinstance(error, BatchError):
                        error.details = details
                        raise
                    raise BatchError(
                        "import", type(error).__name__, str(error), details
                    ) from error
        elif entry.get("imported") is True:
            import_kind = "already-imported"

        return {
            "outcome": sidecar["status"],
            "track_id": track.track_id,
            "title": track.title,
            "album_id": track.album_id,
            "album_title": track.album_title,
            "media_file_id": track.media_file_id,
            "source_path": track.relative_path,
            "source_sha256": snapshot.sha256,
            "sidecar_path": str(sidecar_path),
            "sidecar_status": sidecar["status"],
            "analysis": analysis_kind,
            "import": import_kind,
            "warnings": sidecar["warnings"],
            "errors": sidecar["errors"],
        }

    def run(self) -> dict[str, Any]:
        started = utc_now()
        selected = self.library.select(self.options)
        records: list[dict[str, Any]] = []
        for selection in selected:
            try:
                record = self._process_track(selection)
            except Exception as error:
                if isinstance(error, BatchError):
                    structured = error.as_dict()
                    details = error.details
                else:
                    structured = error_dict("analysis", type(error).__name__, str(error))
                    details = {}
                failure = {
                    "outcome": "failed",
                    "track_id": selection.track_id,
                    "title": selection.title,
                    "album_id": selection.album_id,
                    "album_title": selection.album_title,
                    "media_file_id": selection.media_file_id,
                    "source_path": selection.relative_path,
                    "source_sha256": None,
                    "sidecar_path": None,
                    "sidecar_status": None,
                    "analysis": "completed" if structured["stage"] == "import" else "failed",
                    "import": (
                        "failed" if structured["stage"] == "import" else "not-attempted"
                    ),
                    "warnings": [],
                }
                for field in (
                    "track_id",
                    "title",
                    "album_id",
                    "album_title",
                    "media_file_id",
                    "source_path",
                    "source_sha256",
                    "sidecar_path",
                    "sidecar_status",
                    "analysis",
                    "warnings",
                ):
                    if field in details:
                        failure[field] = details[field]
                failure["errors"] = [*details.get("errors", []), structured]
                records.append(failure)
            else:
                records.append(record)
            if self.options.auto_unscanned:
                record = records[-1]
                emit(
                    f"Essentia auto-scan [{len(records)}/{len(selected)}] "
                    f"Track {record['track_id']}: {record['analysis']}/"
                    f"{record['import']}",
                    logging.ERROR if record["outcome"] == "failed" else logging.INFO,
                )
        summary = {
            "selected": len(records),
            "analyzed": sum(record["analysis"] == "analyzed" for record in records),
            "reused": sum(record["analysis"] == "reused" for record in records),
            "already_scanned": sum(
                record["analysis"] == "already-scanned" for record in records
            ),
            "imported": sum(record["import"] == "imported" for record in records),
            "already_imported": sum(record["import"] == "already-imported" for record in records),
            "partial": sum(record["sidecar_status"] == "partial" for record in records),
            "failed": sum(record["outcome"] == "failed" for record in records),
        }
        # Partial stage errors alone do not fail a Track; outcome records
        # whether its analysis and requested import actually completed.
        report = {
            "schema_version": REPORT_SCHEMA_VERSION,
            "started_utc": started,
            "finished_utc": utc_now(),
            "selection": {
                "mode": "auto-unscanned" if self.options.auto_unscanned else "explicit",
                "album_id": self.options.album_id,
                "track_ids": list(self.options.track_ids),
            },
            "import_requested": self.options.import_enabled,
            "force": self.options.force,
            "analysis_fingerprint": self.analysis_fingerprint,
            "summary": summary,
            "tracks": records,
        }
        atomic_write_json(self.report_path, report)
        return report


def run_batch(options: BatchOptions, analyzer: Any, importer: Any | None = None) -> dict[str, Any]:
    runner = BatchRunner(options, analyzer, importer)
    try:
        return runner.run()
    finally:
        runner.close()


def positive_int(value: str) -> int:
    parsed = int(value)
    if parsed <= 0 or parsed > 9_223_372_036_854_775_807:
        raise argparse.ArgumentTypeError("must be a positive signed 64-bit SQLite ID")
    return parsed


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=(
            "Analyze every unscanned current Preferred Media File by default, or one "
            "explicitly selected Album/Track IDs. No downloads or Media File writes."
        )
    )
    parser.add_argument("--database", type=Path, required=True, help="real Library data/app.db")
    parser.add_argument("--music-dir", type=Path, required=True, help="Library Music folder (read-only)")
    parser.add_argument("--output-dir", type=Path, required=True, help="writable sidecar/state directory outside Music")
    parser.add_argument("--models-dir", type=Path, required=True, help="directory containing the four pinned model/metadata files")
    selection = parser.add_mutually_exclusive_group(required=False)
    selection.add_argument("--album-id", type=positive_int, help="explicit Album ID from the real Library")
    selection.add_argument(
        "--track-id",
        dest="track_ids",
        type=positive_int,
        action="append",
        help="explicit Track ID; repeat for multiple Tracks",
    )
    parser.add_argument(
        "--no-auto-scan",
        action="store_true",
        help="disable implicit whole-Library scanning when no Album/Track IDs are supplied",
    )
    parser.add_argument("--import", dest="import_enabled", action="store_true", help="POST each ok/partial sidecar to the existing HTTP API")
    parser.add_argument("--base-url", default="http://127.0.0.1:8080", help="app base URL used only with --import")
    parser.add_argument("--request-timeout", type=float, default=30.0, help="HTTP timeout in seconds")
    parser.add_argument("--ffmpeg", default="ffmpeg", help="FFmpeg executable for EBU R128 loudness")
    parser.add_argument("--force", action="store_true", help="reanalyze and reimport even when resumable state is valid")
    parser.add_argument("--report", type=Path, help="structured report path (default: OUTPUT_DIR/batch-report.json)")
    parser.add_argument(
        "--log-file",
        dest="log_path",
        type=Path,
        help="bounded rotating runner log (5 MiB plus two backups); native library chatter is suppressed",
    )
    return parser


def run_command(args: argparse.Namespace) -> int:
    has_explicit_selection = args.album_id is not None or bool(args.track_ids)
    if not has_explicit_selection and args.no_auto_scan:
        emit("Essentia auto-scan disabled; no explicit Album or Track IDs selected.")
        return 0
    auto_unscanned = not has_explicit_selection
    try:
        options = BatchOptions(
            database=args.database,
            music_dir=args.music_dir,
            output_dir=args.output_dir,
            album_id=args.album_id,
            track_ids=tuple(args.track_ids or ()),
            auto_unscanned=auto_unscanned,
            # Automatic mode must advance the app's Track-level Enrichment;
            # analysis-only automatic runs would select the same Tracks again.
            import_enabled=args.import_enabled or auto_unscanned,
            force=args.force,
            base_url=args.base_url,
            request_timeout=args.request_timeout,
            report_path=args.report,
            log_path=args.log_path,
        )
        validate_options(options)
        if options.log_path is not None:
            configure_logging(
                options.log_path,
                options.music_dir,
                (
                    options.database,
                    options.output_dir / "batch-state.json",
                    options.report_path or options.output_dir / "batch-report.json",
                ),
            )
        if auto_unscanned:
            library = ReadOnlyLibrary(options.database)
            try:
                pending = library.select(options)
            finally:
                library.close()
            if not pending:
                emit(
                    "Essentia auto-scan: no unscanned Tracks with a current "
                    "Preferred Media File."
                )
                return 0
        analyzer = EssentiaAnalyzer(args.models_dir, ffmpeg=args.ffmpeg)
        report = run_batch(options, analyzer)
    except (BatchError, OSError, sqlite3.Error, ValueError) as error:
        emit(f"essentia batch failed: {error}", logging.ERROR)
        return 2
    summary = report["summary"]
    emit(
        "Essentia batch: "
        f"selected={summary['selected']} analyzed={summary['analyzed']} "
        f"reused={summary['reused']} already_scanned={summary['already_scanned']} "
        f"imported={summary['imported']} "
        f"already_imported={summary['already_imported']} partial={summary['partial']} "
        f"failed={summary['failed']}"
    )
    emit(f"Structured report: {args.report or args.output_dir / 'batch-report.json'}")
    for track in report["tracks"]:
        for error in track["errors"]:
            if track["outcome"] == "failed":
                emit(
                    f"Track {track['track_id']} failed at {error['stage']} "
                    f"({error['type']}): {error['message']}",
                    logging.ERROR,
                )
    return 1 if summary["failed"] else 0


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    try:
        return run_command(args)
    finally:
        close_logging()


if __name__ == "__main__":
    raise SystemExit(main())
