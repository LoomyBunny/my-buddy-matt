//! Read-only identifier Tags. ID3 frames are read directly because Lofty's
//! FrameList deduplicates repeated TXXX descriptions. Vorbis uses Lofty's
//! format-specific iterator to preserve key case and comment order.

use anyhow::{Context, Result, anyhow, bail};
use lofty::config::ParseOptions;
use lofty::file::{AudioFile, FileType, TaggedFile, TaggedFileExt};
use lofty::flac::FlacFile;
use lofty::ogg::tag::VorbisComments;
use lofty::ogg::{OpusFile, SpeexFile, VorbisFile};
use lofty::tag::{ItemKey, ItemValue, Tag, TagType};
use std::fs;
use std::path::Path;

const UFID_OWNER: &str = "http://musicbrainz.org";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IdentifierKind {
    Recording,
    ReleaseTrack,
    Release,
    ReleaseGroup,
    Artist,
    ReleaseArtist,
    Work,
    Isrc,
    Barcode,
    AcoustId,
    AcoustIdFingerprint,
    CatalogNumber,
}

impl IdentifierKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Recording => "recording",
            Self::ReleaseTrack => "release_track",
            Self::Release => "release",
            Self::ReleaseGroup => "release_group",
            Self::Artist => "artist",
            Self::ReleaseArtist => "release_artist",
            Self::Work => "work",
            Self::Isrc => "isrc",
            Self::Barcode => "barcode",
            Self::AcoustId => "acoustid",
            Self::AcoustIdFingerprint => "acoustid_fingerprint",
            Self::CatalogNumber => "catalog_number",
        }
    }

    pub fn is_mbid(self) -> bool {
        matches!(
            self,
            Self::Recording
                | Self::ReleaseTrack
                | Self::Release
                | Self::ReleaseGroup
                | Self::Artist
                | Self::ReleaseArtist
                | Self::Work
                | Self::AcoustId
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagObservation {
    pub tag_format: String,
    pub namespace: String,
    pub key: String,
    pub value: String,
    pub value_hex: String,
    pub identifier_kind: IdentifierKind,
    pub value_order: usize,
    pub is_valid: bool,
    pub validation_error: Option<String>,
}

pub fn extract_identifier_observations(
    path: &Path,
    file_type: FileType,
    tagged_file: &TaggedFile,
) -> Result<Vec<TagObservation>> {
    let bytes = fs::read(path)
        .with_context(|| format!("could not read identifier Tags from {}", path.display()))?;
    let mut observations = Vec::new();
    let id3_offset = find_id3_header(&bytes, file_type);
    if let Some(offset) = id3_offset {
        parse_id3_tag(&bytes, offset, &mut observations)
            .with_context(|| format!("could not preserve ID3 frames in {}", path.display()))?;
    }
    match file_type {
        FileType::Flac => {
            let parsed = FlacFile::read_from(&mut fs::File::open(path)?, ParseOptions::new())?;
            if let Some(comments) = parsed.vorbis_comments() {
                collect_vorbis(comments, &mut observations);
            }
        }
        FileType::Vorbis => {
            let parsed = VorbisFile::read_from(&mut fs::File::open(path)?, ParseOptions::new())?;
            collect_vorbis(parsed.vorbis_comments(), &mut observations);
        }
        FileType::Opus => {
            let parsed = OpusFile::read_from(&mut fs::File::open(path)?, ParseOptions::new())?;
            collect_vorbis(parsed.vorbis_comments(), &mut observations);
        }
        FileType::Speex => {
            let parsed = SpeexFile::read_from(&mut fs::File::open(path)?, ParseOptions::new())?;
            collect_vorbis(parsed.vorbis_comments(), &mut observations);
        }
        _ => {}
    }
    let specific = id3_offset.is_some()
        || matches!(
            file_type,
            FileType::Flac | FileType::Vorbis | FileType::Opus | FileType::Speex
        );
    if !specific {
        for tag in tagged_file.tags() {
            collect_generic(tag, &mut observations);
        }
    }
    Ok(observations)
}

fn collect_vorbis(comments: &VorbisComments, output: &mut Vec<TagObservation>) {
    for (key, value) in comments.items() {
        let Some(kind) = vorbis_kind(key) else {
            continue;
        };
        push(
            output,
            "VorbisComments",
            "VorbisComments",
            key,
            value.as_bytes(),
            String::from_utf8_lossy(value.as_bytes()).into_owned(),
            kind,
        );
    }
}

fn vorbis_kind(key: &str) -> Option<IdentifierKind> {
    Some(match key.to_ascii_uppercase().as_str() {
        "MUSICBRAINZ_TRACKID" => IdentifierKind::Recording,
        "MUSICBRAINZ_RELEASETRACKID" => IdentifierKind::ReleaseTrack,
        "MUSICBRAINZ_ALBUMID" => IdentifierKind::Release,
        "MUSICBRAINZ_RELEASEGROUPID" => IdentifierKind::ReleaseGroup,
        "MUSICBRAINZ_ARTISTID" => IdentifierKind::Artist,
        "MUSICBRAINZ_ALBUMARTISTID" => IdentifierKind::ReleaseArtist,
        "MUSICBRAINZ_WORKID" => IdentifierKind::Work,
        "ISRC" => IdentifierKind::Isrc,
        "BARCODE" => IdentifierKind::Barcode,
        "ACOUSTID_ID" => IdentifierKind::AcoustId,
        "ACOUSTID_FINGERPRINT" => IdentifierKind::AcoustIdFingerprint,
        "CATALOGNUMBER" => IdentifierKind::CatalogNumber,
        _ => return None,
    })
}

fn collect_generic(tag: &Tag, output: &mut Vec<TagObservation>) {
    let format = match tag.tag_type() {
        TagType::Id3v2 => "ID3v2".to_string(),
        other => format!("{other:?}"),
    };
    for item in tag.items() {
        let Some(kind) = generic_kind(item.key()) else {
            continue;
        };
        let mapped = item.key().map_key(tag.tag_type()).unwrap_or("UNKNOWN");
        let (namespace, key) = if tag.tag_type() == TagType::Id3v2 {
            if kind == IdentifierKind::Recording {
                ("UFID".to_string(), UFID_OWNER.to_string())
            } else {
                ("TXXX".to_string(), mapped.to_string())
            }
        } else {
            (format!("{:?}", tag.tag_type()), mapped.to_string())
        };
        match item.value() {
            ItemValue::Text(value) | ItemValue::Locator(value) => push(
                output,
                &format,
                &namespace,
                &key,
                value.as_bytes(),
                value.clone(),
                kind,
            ),
            ItemValue::Binary(value) => push(
                output,
                &format,
                &namespace,
                &key,
                value,
                String::from_utf8_lossy(value).into_owned(),
                kind,
            ),
        }
    }
}

fn generic_kind(key: ItemKey) -> Option<IdentifierKind> {
    Some(match key {
        ItemKey::MusicBrainzRecordingId => IdentifierKind::Recording,
        ItemKey::MusicBrainzTrackId => IdentifierKind::ReleaseTrack,
        ItemKey::MusicBrainzReleaseId => IdentifierKind::Release,
        ItemKey::MusicBrainzReleaseGroupId => IdentifierKind::ReleaseGroup,
        ItemKey::MusicBrainzArtistId => IdentifierKind::Artist,
        ItemKey::MusicBrainzReleaseArtistId => IdentifierKind::ReleaseArtist,
        ItemKey::MusicBrainzWorkId => IdentifierKind::Work,
        ItemKey::Isrc => IdentifierKind::Isrc,
        ItemKey::Barcode => IdentifierKind::Barcode,
        ItemKey::AcoustId => IdentifierKind::AcoustId,
        ItemKey::AcoustIdFingerprint => IdentifierKind::AcoustIdFingerprint,
        ItemKey::CatalogNumber => IdentifierKind::CatalogNumber,
        _ => return None,
    })
}

fn push(
    output: &mut Vec<TagObservation>,
    format: &str,
    namespace: &str,
    key: &str,
    raw: &[u8],
    value: String,
    kind: IdentifierKind,
) {
    let error = validate_identifier(kind, &value).err();
    output.push(TagObservation {
        tag_format: format.to_string(),
        namespace: namespace.to_string(),
        key: key.to_string(),
        value,
        value_hex: hex(raw),
        identifier_kind: kind,
        value_order: output.len(),
        is_valid: error.is_none(),
        validation_error: error,
    });
}

pub fn validate_identifier(kind: IdentifierKind, value: &str) -> Result<(), String> {
    if kind.is_mbid() {
        return validate_uuid(value);
    }
    match kind {
        IdentifierKind::Isrc => {
            let normalized = value.replace('-', "");
            let b = normalized.as_bytes();
            if b.len() == 12
                && b[..2].iter().all(u8::is_ascii_alphabetic)
                && b[2..5].iter().all(u8::is_ascii_alphanumeric)
                && b[5..].iter().all(u8::is_ascii_digit)
            {
                Ok(())
            } else {
                Err(format!("malformed ISRC {value:?}"))
            }
        }
        IdentifierKind::Barcode => {
            if matches!(value.len(), 8 | 12 | 13 | 14) && value.bytes().all(|b| b.is_ascii_digit())
            {
                Ok(())
            } else {
                Err(format!("malformed barcode {value:?}"))
            }
        }
        IdentifierKind::AcoustIdFingerprint | IdentifierKind::CatalogNumber => {
            if value.trim().is_empty() {
                Err(format!("empty {}", kind.as_str()))
            } else {
                Ok(())
            }
        }
        _ => validate_uuid(value),
    }
}

fn validate_uuid(value: &str) -> Result<(), String> {
    let b = value.as_bytes();
    if b.len() == 36
        && [8, 13, 18, 23].into_iter().all(|i| b[i] == b'-')
        && b.iter()
            .enumerate()
            .all(|(i, byte)| [8, 13, 18, 23].contains(&i) || byte.is_ascii_hexdigit())
    {
        Ok(())
    } else {
        Err(format!(
            "malformed UUID {value:?}; expected 8-4-4-4-12 hexadecimal form"
        ))
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn find_id3_header(bytes: &[u8], file_type: FileType) -> Option<usize> {
    if bytes.starts_with(b"ID3") && valid_id3_header(bytes, 0) {
        return Some(0);
    }
    if !matches!(file_type, FileType::Aiff | FileType::Wav | FileType::Aac) {
        return None;
    }
    bytes
        .windows(10)
        .enumerate()
        .find(|(offset, window)| window.starts_with(b"ID3") && valid_id3_header(bytes, *offset))
        .map(|(offset, _)| offset)
}

fn valid_id3_header(bytes: &[u8], offset: usize) -> bool {
    let Some(header) = bytes.get(offset..offset + 10) else {
        return false;
    };
    if &header[..3] != b"ID3" || !(2..=4).contains(&header[3]) {
        return false;
    }
    offset + 10 + syncsafe(&header[6..10]) as usize <= bytes.len()
}

fn parse_id3_tag(bytes: &[u8], offset: usize, output: &mut Vec<TagObservation>) -> Result<()> {
    let header = bytes
        .get(offset..offset + 10)
        .ok_or_else(|| anyhow!("truncated ID3 header"))?;
    if &header[..3] != b"ID3" {
        bail!("missing ID3 signature")
    }
    let major = header[3];
    if !(2..=4).contains(&major) {
        bail!("unsupported ID3v2.{major} tag")
    }
    let flags = header[5];
    let end = offset + 10 + syncsafe(&header[6..10]) as usize;
    if end > bytes.len() {
        bail!("ID3 tag extends beyond Media File")
    }
    let raw = &bytes[offset + 10..end];
    let unsynchronized;
    let mut data = raw;
    if flags & 0x80 != 0 {
        unsynchronized = deunsynchronize(raw);
        data = &unsynchronized;
    }
    let mut cursor = extended_header_len(data, major, flags)?;
    while cursor < data.len() {
        let header_len = if major == 2 { 6 } else { 10 };
        if cursor + header_len > data.len() {
            break;
        }
        let frame_header = &data[cursor..cursor + header_len];
        if frame_header.iter().all(|byte| *byte == 0) {
            break;
        }
        let id_len = if major == 2 { 3 } else { 4 };
        let id = std::str::from_utf8(&frame_header[..id_len])
            .context("non-ASCII ID3 frame identifier")?;
        if !id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            break;
        }
        let size_at = cursor + id_len;
        let size = if major == 2 {
            be_uint(&data[size_at..size_at + 3]) as usize
        } else if major == 3 {
            be_uint(&data[size_at..size_at + 4]) as usize
        } else {
            syncsafe(&data[size_at..size_at + 4]) as usize
        };
        let start = cursor + header_len;
        let frame_end = start
            .checked_add(size)
            .ok_or_else(|| anyhow!("ID3 frame size overflow"))?;
        if frame_end > data.len() {
            bail!("ID3 frame {id} extends beyond tag data")
        }
        let mut content = &data[start..frame_end];
        if major == 4 && frame_header[9] & 0x01 != 0 {
            if content.len() < 4 {
                bail!("truncated ID3 data-length indicator")
            }
            content = &content[4..];
        }
        match id {
            "TXXX" | "TXX" => parse_txxx(content, output)?,
            "UFID" | "UFI" => parse_ufid(content, output),
            "TSRC" | "TSC" => parse_text(id, content, output)?,
            _ => {}
        }
        cursor = frame_end;
    }
    Ok(())
}

fn extended_header_len(data: &[u8], major: u8, flags: u8) -> Result<usize> {
    if flags & 0x40 == 0 {
        return Ok(0);
    }
    if data.len() < 4 {
        bail!("truncated ID3 extended header")
    }
    let length = if major == 3 {
        4 + be_uint(&data[..4]) as usize
    } else {
        syncsafe(&data[..4]) as usize
    };
    if length > data.len() {
        bail!("ID3 extended header exceeds tag data")
    }
    Ok(length)
}

fn parse_txxx(content: &[u8], output: &mut Vec<TagObservation>) -> Result<()> {
    let Some((&encoding, payload)) = content.split_first() else {
        return Ok(());
    };
    let (description, values) = split_terminator(payload, encoding)?;
    let description = decode_text(encoding, description);
    let Some(kind) = id3_kind(&description) else {
        return Ok(());
    };
    for raw in split_values(values, encoding) {
        push(
            output,
            "ID3v2",
            "TXXX",
            &description,
            raw,
            decode_text(encoding, raw),
            kind,
        );
    }
    Ok(())
}

fn id3_kind(description: &str) -> Option<IdentifierKind> {
    Some(match description.to_ascii_lowercase().as_str() {
        "musicbrainz artist id" => IdentifierKind::Artist,
        "musicbrainz album artist id" => IdentifierKind::ReleaseArtist,
        "musicbrainz release group id" => IdentifierKind::ReleaseGroup,
        "musicbrainz album id" => IdentifierKind::Release,
        "musicbrainz release track id" => IdentifierKind::ReleaseTrack,
        "musicbrainz work id" => IdentifierKind::Work,
        "acoustid id" => IdentifierKind::AcoustId,
        "acoustid fingerprint" => IdentifierKind::AcoustIdFingerprint,
        "barcode" => IdentifierKind::Barcode,
        "catalognumber" => IdentifierKind::CatalogNumber,
        _ => return None,
    })
}

fn parse_ufid(content: &[u8], output: &mut Vec<TagObservation>) {
    let end = content
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(content.len());
    if String::from_utf8_lossy(&content[..end]) != UFID_OWNER {
        return;
    }
    let identifier = content.get(end + 1..).unwrap_or_default();
    push(
        output,
        "ID3v2",
        "UFID",
        UFID_OWNER,
        identifier,
        String::from_utf8_lossy(identifier).into_owned(),
        IdentifierKind::Recording,
    );
}

fn parse_text(id: &str, content: &[u8], output: &mut Vec<TagObservation>) -> Result<()> {
    let Some((&encoding, payload)) = content.split_first() else {
        push(
            output,
            "ID3v2",
            id,
            id,
            &[],
            String::new(),
            IdentifierKind::Isrc,
        );
        return Ok(());
    };
    for raw in split_values(payload, encoding) {
        push(
            output,
            "ID3v2",
            id,
            id,
            raw,
            decode_text(encoding, raw),
            IdentifierKind::Isrc,
        );
    }
    Ok(())
}

fn split_terminator(payload: &[u8], encoding: u8) -> Result<(&[u8], &[u8])> {
    if matches!(encoding, 1 | 2) {
        let mut index = 0;
        while index + 1 < payload.len() {
            if payload[index] == 0 && payload[index + 1] == 0 {
                return Ok((&payload[..index], &payload[index + 2..]));
            }
            index += 2;
        }
    } else if let Some(index) = payload.iter().position(|byte| *byte == 0) {
        return Ok((&payload[..index], &payload[index + 1..]));
    }
    bail!("unterminated ID3 text description")
}

fn split_values(payload: &[u8], encoding: u8) -> Vec<&[u8]> {
    if matches!(encoding, 1 | 2) {
        let mut values = Vec::new();
        let mut start = 0;
        let mut index = 0;
        while index + 1 < payload.len() {
            if payload[index] == 0 && payload[index + 1] == 0 {
                values.push(&payload[start..index]);
                start = index + 2;
            }
            index += 2;
        }
        values.push(&payload[start..]);
        values
    } else {
        payload.split(|byte| *byte == 0).collect()
    }
}

fn decode_text(encoding: u8, bytes: &[u8]) -> String {
    match encoding {
        0 => bytes.iter().map(|byte| char::from(*byte)).collect(),
        1 => {
            let (little, payload) = match bytes {
                [0xff, 0xfe, rest @ ..] => (true, rest),
                [0xfe, 0xff, rest @ ..] => (false, rest),
                _ => (false, bytes),
            };
            decode_utf16(payload, little)
        }
        2 => decode_utf16(bytes, false),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn decode_utf16(bytes: &[u8], little: bool) -> String {
    let units = bytes.as_chunks::<2>().0.iter().map(|pair| {
        if little {
            u16::from_le_bytes([pair[0], pair[1]])
        } else {
            u16::from_be_bytes([pair[0], pair[1]])
        }
    });
    char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

fn deunsynchronize(bytes: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        output.push(bytes[index]);
        if bytes[index] == 0xff
            && index + 2 < bytes.len()
            && bytes[index + 1] == 0
            && bytes[index + 2] != 0
        {
            index += 1;
        }
        index += 1;
    }
    output
}

fn syncsafe(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0, |value, byte| (value << 7) | u32::from(byte & 0x7f))
}

fn be_uint(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0, |value, byte| (value << 8) | u32::from(*byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recording_and_release_track_are_distinct() {
        assert_eq!(
            vorbis_kind("musicbrainz_trackid"),
            Some(IdentifierKind::Recording)
        );
        assert_eq!(
            vorbis_kind("MUSICBRAINZ_RELEASETRACKID"),
            Some(IdentifierKind::ReleaseTrack)
        );
    }

    #[test]
    fn validation_rejects_malformed_identifiers() {
        assert!(validate_identifier(IdentifierKind::Recording, "not-a-uuid").is_err());
        assert!(validate_identifier(IdentifierKind::Isrc, "USRC-1-23-45678").is_ok());
        assert!(validate_identifier(IdentifierKind::Barcode, "123").is_err());
    }

    fn test_frame(id: &str, content: &[u8]) -> Vec<u8> {
        let mut frame = Vec::new();
        frame.extend_from_slice(id.as_bytes());
        let size = content.len() as u32;
        frame.extend_from_slice(&[
            ((size >> 21) & 0x7f) as u8,
            ((size >> 14) & 0x7f) as u8,
            ((size >> 7) & 0x7f) as u8,
            (size & 0x7f) as u8,
            0,
            0,
        ]);
        frame.extend_from_slice(content);
        frame
    }

    fn test_txxx(description: &str, value: &str) -> Vec<u8> {
        let mut content = vec![3];
        content.extend_from_slice(description.as_bytes());
        content.push(0);
        content.extend_from_slice(value.as_bytes());
        test_frame("TXXX", &content)
    }

    fn test_tag(frames: Vec<Vec<u8>>) -> Vec<u8> {
        let content: Vec<u8> = frames.into_iter().flatten().collect();
        let size = content.len() as u32;
        let mut tag = vec![b'I', b'D', b'3', 4, 0, 0];
        tag.extend_from_slice(&[
            ((size >> 21) & 0x7f) as u8,
            ((size >> 14) & 0x7f) as u8,
            ((size >> 7) & 0x7f) as u8,
            (size & 0x7f) as u8,
        ]);
        tag.extend_from_slice(&content);
        tag
    }

    #[test]
    fn id3_preserves_duplicate_frames_and_null_separated_artist_order() {
        const A: &str = "44444444-4444-4444-8444-444444444444";
        const B: &str = "55555555-5555-4555-8555-555555555555";
        let bytes = test_tag(vec![
            test_txxx("MusicBrainz Artist Id", A),
            test_txxx("MusicBrainz Artist Id", B),
            test_txxx("MusicBrainz Artist Id", &format!("{A}\0{B}")),
            test_txxx("MusicBrainz Album Id", "malformed"),
        ]);
        let mut observations = Vec::new();
        parse_id3_tag(&bytes, 0, &mut observations).unwrap();
        let values: Vec<&str> = observations
            .iter()
            .map(|observation| observation.value.as_str())
            .collect();
        assert_eq!(
            values,
            vec![A, B, A, B, "malformed"],
            "duplicates and order are retained"
        );
        assert_eq!(observations[0].value_order, 0);
        assert_eq!(observations[3].value_order, 3);
        assert!(!observations[4].is_valid);
        assert!(observations[4].validation_error.is_some());
    }
}
