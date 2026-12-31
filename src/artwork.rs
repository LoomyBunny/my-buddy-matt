//! Read-only artwork resolution from the configured Library.
//!
//! Artwork is deliberately not persisted. Candidate Media File paths come from
//! the existing Track/Album/Artist relations, then conventional sidecar images
//! and embedded pictures are read on demand. No network client is involved.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use lofty::config::ParseOptions;
use lofty::file::TaggedFileExt;
use lofty::picture::{Picture, PictureType};
use lofty::probe::Probe;
use sqlx::SqlitePool;
use tokio::sync::{Semaphore, watch};

use crate::placeholder::Placeholder;

const MAX_CANDIDATE_FILES: i64 = 16;
const MAX_CANDIDATE_DIRECTORIES: usize = 8;
const MAX_DIRECTORY_ENTRIES: usize = 64;
const MAX_REQUEST_DIRECTORY_ENTRIES: usize = 512;
const MAX_LOCAL_CANDIDATES: usize = 16;
const MAX_REQUEST_CANDIDATES: usize = 128;
const MAX_PATH_COMPONENTS: usize = 32;
const MAX_PATH_BYTES: usize = 4096;
const MAX_ARTWORK_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PARSER_READ_BYTES: u64 = 16 * 1024 * 1024;
// One aggregate actual-read budget for a whole resolution, not a per-file cap.
const MAX_REQUEST_BYTES: u64 = 64 * 1024 * 1024;
const MAX_REQUEST_TIME: Duration = Duration::from_secs(5);
const MAX_UNIQUE_JOBS: usize = 8;
const MAX_TOTAL_WAITERS: usize = 32;
const LOCAL_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp"];
const ALBUM_LOCAL_STEMS: &[&str] = &["cover", "folder", "front", "album"];
const ARTIST_LOCAL_STEMS: &[&str] = &["artist", "band", "cover", "folder", "front", "album"];

// Bound blocking parser work across simultaneous image requests. The semaphore
// is process-local and does not add persistence or change application state.
static PARSER_PERMITS: Semaphore = Semaphore::const_new(2);
static RESOLVER: LazyLock<Arc<Resolver>> = LazyLock::new(|| Arc::new(Resolver::new()));

#[derive(Debug)]
pub enum LoadError {
    Busy,
    Internal(anyhow::Error),
}

impl fmt::Display for LoadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => formatter.write_str("artwork resolver busy"),
            Self::Internal(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for LoadError {}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum SourceKind {
    Track,
    Album,
    Artist,
}

#[derive(Debug)]
pub struct Source {
    placeholder_name: String,
    kind: SourceKind,
    paths: Vec<String>,
}

impl Source {
    pub fn placeholder_svg(&self) -> String {
        Placeholder::from_name(&self.placeholder_name).svg()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Artwork {
    pub bytes: Vec<u8>,
    pub content_type: &'static str,
}

pub async fn track_source(pool: &SqlitePool, track_id: i64) -> Result<Option<Source>> {
    let row = sqlx::query_as::<_, (String, String)>(
        "SELECT a.title, mf.path FROM tracks t \
         JOIN albums a ON a.id = t.album_id \
         JOIN media_files mf ON mf.id = t.preferred_media_file_id AND mf.track_id = t.id \
         WHERE t.id = ?",
    )
    .bind(track_id)
    .fetch_optional(pool)
    .await
    .context("failed to load Track artwork source")?;

    Ok(row.map(|(album_title, path)| Source {
        placeholder_name: album_title,
        kind: SourceKind::Track,
        paths: vec![path],
    }))
}

pub async fn album_source(pool: &SqlitePool, album_id: i64) -> Result<Option<Source>> {
    let rows = sqlx::query_as::<_, (String, String)>(
        "SELECT a.title, mf.path FROM albums a \
         JOIN tracks t ON t.album_id = a.id \
         JOIN media_files mf ON mf.id = t.preferred_media_file_id AND mf.track_id = t.id \
         WHERE a.id = ? \
         ORDER BY COALESCE(t.disc_number, 1), t.track_number IS NULL, t.track_number, \
                  lower(t.title), t.title, t.id, mf.path \
         LIMIT ?",
    )
    .bind(album_id)
    .bind(MAX_CANDIDATE_FILES)
    .fetch_all(pool)
    .await
    .context("failed to load Album artwork sources")?;

    Ok(source_from_rows(rows, SourceKind::Album))
}

pub async fn artist_source(pool: &SqlitePool, artist_id: i64) -> Result<Option<Source>> {
    let name = sqlx::query_scalar::<_, String>("SELECT name FROM artists WHERE id = ?")
        .bind(artist_id)
        .fetch_optional(pool)
        .await
        .context("failed to load Artist artwork name")?;
    let Some(name) = name else {
        return Ok(None);
    };

    let paths = sqlx::query_scalar::<_, String>(
        "SELECT mf.path FROM tracks t \
         JOIN albums a ON a.id = t.album_id \
         JOIN media_files mf ON mf.id = t.preferred_media_file_id AND mf.track_id = t.id \
         WHERE a.album_artist_id = ? OR EXISTS ( \
           SELECT 1 FROM track_artists ta \
           WHERE ta.track_id = t.id AND ta.artist_id = ? \
         ) \
         ORDER BY lower(a.title), a.title, a.id, COALESCE(t.disc_number, 1), \
                  t.track_number IS NULL, t.track_number, lower(t.title), t.title, t.id, mf.path \
         LIMIT ?",
    )
    .bind(artist_id)
    .bind(artist_id)
    .bind(MAX_CANDIDATE_FILES)
    .fetch_all(pool)
    .await
    .context("failed to load Artist artwork sources")?;

    if paths.is_empty() {
        return Ok(None);
    }
    Ok(Some(Source {
        placeholder_name: name,
        kind: SourceKind::Artist,
        paths,
    }))
}

fn source_from_rows(rows: Vec<(String, String)>, kind: SourceKind) -> Option<Source> {
    let (placeholder_name, _) = rows.first()?;
    Some(Source {
        placeholder_name: placeholder_name.clone(),
        kind,
        paths: rows.into_iter().map(|(_, path)| path).collect(),
    })
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct JobKey {
    root: PathBuf,
    kind: SourceKind,
    paths: Vec<String>,
}

#[derive(Clone)]
enum JobOutcome {
    Ready(Option<Artwork>),
    Busy,
    Failed(String),
}

struct WaiterGuard {
    resolver: Arc<Resolver>,
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        self.resolver.waiters.fetch_sub(1, Ordering::SeqCst);
    }
}

struct Resolver {
    jobs: Mutex<HashMap<JobKey, watch::Receiver<Option<JobOutcome>>>>,
    waiters: AtomicUsize,
}

impl Resolver {
    fn new() -> Self {
        Self {
            jobs: Mutex::new(HashMap::new()),
            waiters: AtomicUsize::new(0),
        }
    }

    fn register_waiter(self: &Arc<Self>) -> Option<WaiterGuard> {
        loop {
            let count = self.waiters.load(Ordering::SeqCst);
            if count >= MAX_TOTAL_WAITERS {
                return None;
            }
            if self
                .waiters
                .compare_exchange(count, count + 1, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return Some(WaiterGuard {
                    resolver: Arc::clone(self),
                });
            }
        }
    }

    async fn load(
        self: &Arc<Self>,
        music_dir: &Path,
        source: &Source,
    ) -> Result<Option<Artwork>, LoadError> {
        if source.paths.len() > MAX_CANDIDATE_FILES as usize {
            return Err(LoadError::Internal(anyhow::anyhow!(
                "artwork source exceeds candidate Media File limit"
            )));
        }
        let _waiter = self.register_waiter().ok_or(LoadError::Busy)?;
        let key = JobKey {
            root: music_dir.to_path_buf(),
            kind: source.kind,
            paths: source.paths.clone(),
        };
        let mut receiver = {
            let mut jobs = self.jobs.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(receiver) = jobs.get(&key) {
                receiver.clone()
            } else {
                if jobs.len() >= MAX_UNIQUE_JOBS {
                    return Err(LoadError::Busy);
                }
                let (sender, receiver) = watch::channel(None);
                jobs.insert(key.clone(), receiver.clone());
                let resolver = Arc::clone(self);
                tokio::spawn(async move {
                    run_job(resolver, key, sender).await;
                });
                receiver
            }
        };

        loop {
            if let Some(outcome) = receiver.borrow_and_update().clone() {
                return match outcome {
                    JobOutcome::Ready(artwork) => Ok(artwork),
                    JobOutcome::Busy => Err(LoadError::Busy),
                    JobOutcome::Failed(message) => {
                        Err(LoadError::Internal(anyhow::anyhow!(message)))
                    }
                };
            }
            if receiver.changed().await.is_err() {
                return Err(LoadError::Internal(anyhow::anyhow!(
                    "artwork resolver job ended without a result"
                )));
            }
        }
    }
}

async fn run_job(resolver: Arc<Resolver>, key: JobKey, sender: watch::Sender<Option<JobOutcome>>) {
    let permit = match tokio::time::timeout(MAX_REQUEST_TIME, PARSER_PERMITS.acquire()).await {
        Ok(Ok(permit)) => permit,
        Ok(Err(_)) | Err(_) => {
            resolver
                .jobs
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&key);
            let _ = sender.send(Some(JobOutcome::Busy));
            return;
        }
    };
    let root = key.root.clone();
    let paths = key.paths.clone();
    let kind = key.kind;
    let joined = tokio::task::spawn_blocking(move || {
        let mut budget = RequestBudget::new(MAX_REQUEST_BYTES, MAX_REQUEST_TIME);
        resolve_with_budget(&root, &paths, kind, &mut budget)
    })
    .await;
    drop(permit);
    resolver
        .jobs
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&key);
    let outcome = match joined {
        Ok(artwork) => JobOutcome::Ready(artwork),
        Err(error) => JobOutcome::Failed(format!("artwork resolution task failed: {error}")),
    };
    let _ = sender.send(Some(outcome));
}

pub async fn load(music_dir: &Path, source: &Source) -> Result<Option<Artwork>, LoadError> {
    RESOLVER.load(music_dir, source).await
}

enum BudgetError {
    Limit,
    Io(io::Error),
}

struct RequestBudget {
    remaining: u64,
    deadline: Instant,
    directory_entries: usize,
    candidates: usize,
    exhausted: bool,
}

impl RequestBudget {
    fn new(max_bytes: u64, max_time: Duration) -> Self {
        Self {
            remaining: max_bytes,
            deadline: Instant::now() + max_time,
            directory_entries: 0,
            candidates: 0,
            exhausted: false,
        }
    }

    fn check(&mut self) -> Result<(), BudgetError> {
        if self.exhausted || Instant::now() >= self.deadline {
            self.exhausted = true;
            return Err(BudgetError::Limit);
        }
        Ok(())
    }

    fn read_from<R: Read>(
        &mut self,
        reader: &mut R,
        buffer: &mut [u8],
    ) -> Result<usize, BudgetError> {
        self.check()?;
        if buffer.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            self.exhausted = true;
            return Err(BudgetError::Limit);
        }
        let allowed = (buffer.len() as u64).min(self.remaining) as usize;
        let read = reader
            .read(&mut buffer[..allowed])
            .map_err(BudgetError::Io)?;
        self.remaining = self.remaining.saturating_sub(read as u64);
        if read < buffer.len() && read == allowed && self.remaining == 0 {
            self.exhausted = true;
        }
        Ok(read)
    }

    fn charge_directory_entry(&mut self) -> Result<(), ()> {
        if self.check().is_err() || self.directory_entries >= MAX_REQUEST_DIRECTORY_ENTRIES {
            return Err(());
        }
        self.directory_entries += 1;
        Ok(())
    }

    fn charge_candidate(&mut self) -> Result<(), ()> {
        if self.check().is_err() || self.candidates >= MAX_REQUEST_CANDIDATES {
            return Err(());
        }
        self.candidates += 1;
        Ok(())
    }
}

/// A Rust-1.88-compatible bounded reader. `Take<File>` only gained `Seek` in
/// Rust 1.89, while Lofty parsers require both `Read` and `Seek`.
struct BoundedFile<'a> {
    file: fs::File,
    position: u64,
    len: u64,
    source_len: u64,
    truncated: Arc<AtomicBool>,
    budget: &'a mut RequestBudget,
}

impl<'a> BoundedFile<'a> {
    fn new(
        file: fs::File,
        limit: u64,
        budget: &'a mut RequestBudget,
        truncated: Arc<AtomicBool>,
    ) -> io::Result<Self> {
        let source_len = file.metadata()?.len();
        let len = source_len.min(limit);
        Ok(Self {
            file,
            position: 0,
            len,
            source_len,
            truncated,
            budget,
        })
    }
}

impl Read for BoundedFile<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let remaining = self.len.saturating_sub(self.position);
        if remaining == 0 {
            if self.source_len > self.len {
                self.truncated.store(true, Ordering::SeqCst);
            }
            return Ok(0);
        }
        let allowed = remaining.min(buffer.len() as u64) as usize;
        let read = self
            .budget
            .read_from(&mut self.file, &mut buffer[..allowed])
            .map_err(|error| match error {
                BudgetError::Limit => {
                    io::Error::new(io::ErrorKind::TimedOut, "artwork budget exhausted")
                }
                BudgetError::Io(error) => error,
            })?;
        self.position += read as u64;
        if self.position == self.len && self.source_len > self.len {
            self.truncated.store(true, Ordering::SeqCst);
        }
        Ok(read)
    }
}

impl Seek for BoundedFile<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.budget
            .check()
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "artwork budget exhausted"))?;
        let next = match position {
            SeekFrom::Start(offset) => i128::from(offset),
            SeekFrom::Current(offset) => i128::from(self.position) + i128::from(offset),
            SeekFrom::End(offset) => i128::from(self.len) + i128::from(offset),
        };
        if next < 0 || next > i128::from(self.len) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek outside bounded artwork input",
            ));
        }
        let next = next as u64;
        self.file.seek(SeekFrom::Start(next))?;
        self.position = next;
        Ok(next)
    }
}

#[cfg(test)]
fn resolve_blocking(music_dir: &Path, paths: &[String], kind: SourceKind) -> Option<Artwork> {
    let mut budget = RequestBudget::new(MAX_REQUEST_BYTES, MAX_REQUEST_TIME);
    resolve_with_budget(music_dir, paths, kind, &mut budget)
}

fn resolve_with_budget(
    music_dir: &Path,
    paths: &[String],
    kind: SourceKind,
    budget: &mut RequestBudget,
) -> Option<Artwork> {
    if paths.len() > MAX_CANDIDATE_FILES as usize {
        return None;
    }
    let music_dir = fs::canonicalize(music_dir).ok()?;
    let mut checked_directories = HashSet::new();

    for relative in paths {
        budget.check().ok()?;
        let Some(relative) = normal_relative_path(relative) else {
            continue;
        };
        let Some(audio_path) = canonical_file_beneath(&music_dir, &music_dir.join(relative)) else {
            continue;
        };
        let Some(directory) = audio_path.parent() else {
            continue;
        };

        if !checked_directories.contains(directory) {
            if checked_directories.len() >= MAX_CANDIDATE_DIRECTORIES {
                continue;
            }
            checked_directories.insert(directory.to_path_buf());
            if let Some(artwork) = local_artwork(&music_dir, directory, kind, budget) {
                return Some(artwork);
            }
        }

        if let Some(artwork) = embedded_artwork(&audio_path, kind, budget) {
            return Some(artwork);
        }
    }
    None
}

fn normal_relative_path(value: &str) -> Option<&Path> {
    if value.len() > MAX_PATH_BYTES {
        return None;
    }
    let path = Path::new(value);
    if path.is_absolute()
        || path.components().count() > MAX_PATH_COMPONENTS
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return None;
    }
    Some(path)
}

fn canonical_file_beneath(music_dir: &Path, path: &Path) -> Option<PathBuf> {
    let canonical = fs::canonicalize(path).ok()?;
    if !canonical.starts_with(music_dir) || !fs::metadata(&canonical).ok()?.is_file() {
        return None;
    }
    Some(canonical)
}

fn local_artwork(
    music_dir: &Path,
    directory: &Path,
    kind: SourceKind,
    budget: &mut RequestBudget,
) -> Option<Artwork> {
    let stems = match kind {
        SourceKind::Artist => ARTIST_LOCAL_STEMS,
        SourceKind::Track | SourceKind::Album => ALBUM_LOCAL_STEMS,
    };
    let mut candidates = Vec::new();
    let mut entries = 0usize;
    let read_dir = fs::read_dir(directory).ok()?;
    for entry in read_dir {
        if budget.charge_directory_entry().is_err() {
            return None;
        }
        entries += 1;
        if entries > MAX_DIRECTORY_ENTRIES {
            return None;
        }
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some((stem, extension)) = name.rsplit_once('.') else {
            continue;
        };
        let stem = stem.to_lowercase();
        let extension = extension.to_lowercase();
        let Some(stem_rank) = stems.iter().position(|candidate| *candidate == stem) else {
            continue;
        };
        let Some(extension_rank) = LOCAL_EXTENSIONS
            .iter()
            .position(|candidate| *candidate == extension)
        else {
            continue;
        };
        if budget.charge_candidate().is_err() {
            return None;
        }
        candidates.push((stem_rank, extension_rank, name.to_lowercase(), entry.path()));
        if candidates.len() > MAX_LOCAL_CANDIDATES {
            return None;
        }
    }
    candidates
        .sort_by(|left, right| (&left.0, &left.1, &left.2).cmp(&(&right.0, &right.1, &right.2)));

    for (_, _, _, candidate) in candidates {
        if budget.check().is_err() {
            return None;
        }
        let Some(path) = canonical_file_beneath(music_dir, &candidate) else {
            continue;
        };
        if let Some(artwork) = read_local_image(&path, budget) {
            return Some(artwork);
        }
    }
    None
}

fn read_local_image(path: &Path, budget: &mut RequestBudget) -> Option<Artwork> {
    let mut file = fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let read = budget.read_from(&mut file, &mut chunk).ok()?;
        if read == 0 {
            break;
        }
        if bytes.len() as u64 + read as u64 > MAX_ARTWORK_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
    artwork_from_bytes(bytes)
}

fn embedded_artwork(path: &Path, kind: SourceKind, budget: &mut RequestBudget) -> Option<Artwork> {
    if budget.check().is_err() {
        return None;
    }
    let file = fs::File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let file_type = lofty::file::FileType::from_path(path)?;
    let truncated = Arc::new(AtomicBool::new(false));
    // Bound parser input as well as response bytes. Formats whose metadata lies
    // beyond this boundary simply use the generated placeholder; audio playback
    // is unaffected. The existing scanner remains the authority on tag validity.
    let reader = BufReader::new(
        BoundedFile::new(file, MAX_PARSER_READ_BYTES, budget, Arc::clone(&truncated)).ok()?,
    );
    let options = ParseOptions::new().read_properties(false);
    let tagged = Probe::with_file_type(reader, file_type)
        .options(options)
        .read()
        .ok()?;
    if truncated.load(Ordering::SeqCst) {
        return None;
    }
    let mut pictures = tagged
        .tags()
        .iter()
        .flat_map(|tag| tag.pictures())
        .collect::<Vec<_>>();
    pictures.sort_by_key(|picture| picture_priority(kind, picture));
    for picture in pictures {
        if picture.data().len() as u64 > MAX_ARTWORK_BYTES {
            continue;
        }
        let bytes = picture.data().to_vec();
        if let Some(artwork) = artwork_from_bytes(bytes) {
            return Some(artwork);
        }
    }
    None
}

fn picture_priority(kind: SourceKind, picture: &Picture) -> u8 {
    match (kind, picture.pic_type()) {
        (SourceKind::Artist, PictureType::LeadArtist | PictureType::Artist | PictureType::Band) => {
            0
        }
        (_, PictureType::CoverFront) => 1,
        _ => 2,
    }
}

fn artwork_from_bytes(bytes: Vec<u8>) -> Option<Artwork> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_ARTWORK_BYTES {
        return None;
    }
    let content_type = image_content_type(&bytes)?;
    Some(Artwork {
        bytes,
        content_type,
    })
}

fn image_content_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else if bytes.starts_with(b"BM") {
        Some("image/bmp")
    } else {
        // In particular, never serve local SVG/HTML as active image content.
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lofty::config::WriteOptions;
    use lofty::file::AudioFile;
    use lofty::picture::MimeType;
    use lofty::tag::{Tag, TagType};

    const GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";

    #[test]
    fn raster_mime_comes_from_bytes_and_active_content_is_rejected() {
        assert_eq!(
            image_content_type(&[0xff, 0xd8, 0xff, 0xd9]),
            Some("image/jpeg")
        );
        assert_eq!(
            image_content_type(b"\x89PNG\r\n\x1a\nrest"),
            Some("image/png")
        );
        assert_eq!(image_content_type(GIF), Some("image/gif"));
        assert_eq!(
            image_content_type(b"RIFF\x04\x00\x00\x00WEBP"),
            Some("image/webp")
        );
        assert_eq!(image_content_type(b"BMrest"), Some("image/bmp"));
        assert_eq!(
            image_content_type(b"<svg xmlns=\"http://www.w3.org/2000/svg\">"),
            None
        );
        assert_eq!(image_content_type(b"<html>"), None);
        assert_eq!(image_content_type(b""), None);
    }

    #[test]
    fn local_artwork_is_deterministic_and_leaves_library_files_unchanged() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let audio = root.join("song.flac");
        let cover = root.join("cover.jpg");
        let folder = root.join("folder.png");
        fs::write(&audio, b"not needed when a sidecar exists").unwrap();
        fs::write(&cover, [0xff, 0xd8, 0xff, 0xd9]).unwrap();
        fs::write(&folder, b"\x89PNG\r\n\x1a\nfolder").unwrap();
        let before = fs::read(&audio).unwrap();
        let source = Source {
            placeholder_name: "Album".into(),
            kind: SourceKind::Album,
            paths: vec!["song.flac".into()],
        };

        let artwork = resolve_blocking(root, &source.paths, source.kind).unwrap();
        assert_eq!(artwork.content_type, "image/jpeg");
        assert_eq!(artwork.bytes, [0xff, 0xd8, 0xff, 0xd9]);
        assert_eq!(fs::read(&audio).unwrap(), before);
        assert_eq!(fs::read(&cover).unwrap(), [0xff, 0xd8, 0xff, 0xd9]);
    }

    #[test]
    fn embedded_front_cover_is_extracted_without_modifying_the_media_file() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("song.flac");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/track.flac");
        fs::copy(fixture, &path).unwrap();
        let mut tagged = lofty::read_from_path(&path).unwrap();
        tagged.clear();
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.push_picture(
            Picture::unchecked(GIF.to_vec())
                .pic_type(PictureType::CoverFront)
                .mime_type(MimeType::Gif)
                .build(),
        );
        tagged.insert_tag(tag);
        tagged.save_to_path(&path, WriteOptions::default()).unwrap();
        let before = fs::read(&path).unwrap();

        let mut budget = RequestBudget::new(MAX_REQUEST_BYTES, MAX_REQUEST_TIME);
        let artwork = embedded_artwork(&path, SourceKind::Album, &mut budget).unwrap();
        assert_eq!(artwork.content_type, "image/gif");
        assert_eq!(artwork.bytes, GIF);
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn bounded_reader_supports_parser_seeks_without_exceeding_its_limit() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("bounded.bin");
        fs::write(&path, b"abcdefgh").unwrap();
        let file = fs::File::open(&path).unwrap();
        let mut budget = RequestBudget::new(MAX_REQUEST_BYTES, MAX_REQUEST_TIME);
        let truncated = Arc::new(AtomicBool::new(false));
        let reader = BoundedFile::new(file, 4, &mut budget, truncated).unwrap();
        let mut reader = BufReader::new(reader);

        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"abcd");

        reader.seek(SeekFrom::Start(1)).unwrap();
        let mut pair = [0; 2];
        reader.read_exact(&mut pair).unwrap();
        assert_eq!(&pair, b"bc");

        reader.seek(SeekFrom::End(-2)).unwrap();
        bytes.clear();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"cd");
        assert!(reader.seek(SeekFrom::Start(5)).is_err());
        assert!(reader.seek(SeekFrom::Current(-5)).is_err());
    }

    #[test]
    fn parent_paths_are_not_resolved() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("music");
        fs::create_dir(&root).unwrap();
        fs::write(temp.path().join("cover.jpg"), [0xff, 0xd8, 0xff, 0xd9]).unwrap();
        assert!(normal_relative_path("../cover.jpg").is_none());
        assert!(normal_relative_path("/cover.jpg").is_none());
        assert!(resolve_blocking(&root, &["../cover.jpg".into()], SourceKind::Album).is_none());
    }

    #[test]
    fn aggregate_actual_reads_and_deadline_are_enforced() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("cover.jpg");
        fs::write(&path, [0xff, 0xd8, 0xff, 0xd9]).unwrap();
        let mut budget = RequestBudget::new(3, MAX_REQUEST_TIME);
        assert!(read_local_image(&path, &mut budget).is_none());
        assert_eq!(budget.remaining, 0);
        assert!(budget.exhausted);

        let mut expired = RequestBudget::new(1024, Duration::from_millis(0));
        assert!(read_local_image(&path, &mut expired).is_none());
        assert!(expired.exhausted);
    }

    #[test]
    fn aggregate_budget_is_not_reset_between_media_files() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("music");
        fs::create_dir_all(root.join("first")).unwrap();
        fs::create_dir_all(root.join("second")).unwrap();
        fs::write(root.join("first/song.flac"), b"not audio").unwrap();
        fs::write(root.join("second/song.flac"), b"not audio").unwrap();
        fs::write(root.join("first/cover.jpg"), b"NOPE").unwrap();
        fs::write(root.join("second/cover.jpg"), [0xff, 0xd8, 0xff, 0xd9]).unwrap();
        let mut budget = RequestBudget::new(6, MAX_REQUEST_TIME);
        assert!(
            resolve_with_budget(
                &root,
                &["first/song.flac".into(), "second/song.flac".into()],
                SourceKind::Album,
                &mut budget
            )
            .is_none()
        );
        assert_eq!(budget.remaining, 0);
        assert!(budget.exhausted);
    }

    #[test]
    fn directory_enumeration_overflow_discards_sidecars() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("music");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("song.flac"), b"audio").unwrap();
        fs::write(root.join("cover.jpg"), [0xff, 0xd8, 0xff, 0xd9]).unwrap();
        for index in 0..MAX_DIRECTORY_ENTRIES {
            fs::write(root.join(format!("note-{index}.txt")), b"x").unwrap();
        }
        let mut budget = RequestBudget::new(MAX_REQUEST_BYTES, MAX_REQUEST_TIME);
        assert!(local_artwork(&root, &root, SourceKind::Album, &mut budget).is_none());
        assert!(
            resolve_with_budget(
                &root,
                &["song.flac".into()],
                SourceKind::Album,
                &mut RequestBudget::new(MAX_REQUEST_BYTES, MAX_REQUEST_TIME)
            )
            .is_none()
        );
    }

    fn test_source(paths: Vec<String>) -> Source {
        Source {
            placeholder_name: "Album".into(),
            kind: SourceKind::Album,
            paths,
        }
    }

    #[tokio::test]
    async fn saturated_waiters_or_job_queue_returns_busy() {
        let resolver = Arc::new(Resolver::new());
        let mut waiters = Vec::new();
        for _ in 0..MAX_TOTAL_WAITERS {
            waiters.push(resolver.register_waiter().unwrap());
        }
        let source = test_source(vec!["song.flac".into()]);
        assert!(matches!(
            resolver.load(Path::new("/music"), &source).await,
            Err(LoadError::Busy)
        ));
        drop(waiters);

        let (sender, receiver) = watch::channel(None);
        {
            let mut jobs = resolver.jobs.lock().unwrap();
            for index in 0..MAX_UNIQUE_JOBS {
                jobs.insert(
                    JobKey {
                        root: PathBuf::from("/music"),
                        kind: SourceKind::Album,
                        paths: vec![format!("song-{index}.flac")],
                    },
                    receiver.clone(),
                );
            }
        }
        assert!(matches!(
            resolver.load(Path::new("/music"), &source).await,
            Err(LoadError::Busy)
        ));
        let _ = sender.send(None);
    }

    #[tokio::test]
    async fn identical_requests_coalesce_on_one_pending_job() {
        let resolver = Arc::new(Resolver::new());
        let key = JobKey {
            root: PathBuf::from("/music"),
            kind: SourceKind::Album,
            paths: vec!["song.flac".into()],
        };
        let (sender, receiver) = watch::channel(None);
        resolver.jobs.lock().unwrap().insert(key, receiver);

        let first_resolver = Arc::clone(&resolver);
        let first = tokio::spawn(async move {
            first_resolver
                .load(Path::new("/music"), &test_source(vec!["song.flac".into()]))
                .await
        });
        let second_resolver = Arc::clone(&resolver);
        let second = tokio::spawn(async move {
            second_resolver
                .load(Path::new("/music"), &test_source(vec!["song.flac".into()]))
                .await
        });
        tokio::task::yield_now().await;
        assert_eq!(resolver.jobs.lock().unwrap().len(), 1);
        assert_eq!(resolver.waiters.load(Ordering::SeqCst), 2);

        let expected = Artwork {
            bytes: vec![0xff, 0xd8, 0xff, 0xd9],
            content_type: "image/jpeg",
        };
        let _ = sender.send(Some(JobOutcome::Ready(Some(expected.clone()))));
        assert_eq!(first.await.unwrap().unwrap(), Some(expected.clone()));
        assert_eq!(second.await.unwrap().unwrap(), Some(expected));
        assert_eq!(resolver.waiters.load(Ordering::SeqCst), 0);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_outside_the_library_are_not_served() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("music");
        fs::create_dir(&root).unwrap();
        let outside = temp.path().join("outside.flac");
        fs::write(&outside, b"outside").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("linked.flac")).unwrap();
        assert!(resolve_blocking(&root, &["linked.flac".into()], SourceKind::Album).is_none());
    }
}
