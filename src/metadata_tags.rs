//! Read-only identifier Tags. ID3 frames are read directly because Lofty's
//! FrameList deduplicates repeated TXXX descriptions. Vorbis uses Lofty's
//! format-specific iterator to preserve key case and comment order.

use anyhow::{Result, anyhow, bail};
use lofty::file::{FileType, TaggedFile, TaggedFileExt};
use lofty::tag::{ItemKey, ItemValue, Tag, TagType};
use std::borrow::Cow;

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
    /// Diagnostic only: encoded frame bytes whose identifier could not be decoded safely.
    Unparsed,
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
            Self::Unparsed => "unparsed",
        }
    }

    #[allow(clippy::should_implement_trait)] // Centralize the Tag-kind mapping beside as_str.
    pub fn from_str(value: &str) -> Option<Self> {
        Some(match value {
            "recording" => Self::Recording,
            "release_track" => Self::ReleaseTrack,
            "release" => Self::Release,
            "release_group" => Self::ReleaseGroup,
            "artist" => Self::Artist,
            "release_artist" => Self::ReleaseArtist,
            "work" => Self::Work,
            "isrc" => Self::Isrc,
            "barcode" => Self::Barcode,
            "acoustid" => Self::AcoustId,
            "acoustid_fingerprint" => Self::AcoustIdFingerprint,
            "catalog_number" => Self::CatalogNumber,
            "unparsed" => Self::Unparsed,
            _ => return None,
        })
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

pub struct TagImport {
    pub observations: Vec<TagObservation>,
    pub complete: bool,
}

pub fn extract_identifier_observations(
    bytes: &[u8],
    file_type: FileType,
    tagged_file: &TaggedFile,
) -> Result<TagImport> {
    let mut observations = Vec::new();
    let mut complete = true;
    let id3_offset = find_id3_header(bytes, file_type);
    if let Some(offset) = id3_offset {
        match parse_id3_tag(bytes, offset, &mut observations) {
            Ok(frame_complete) => complete &= frame_complete,
            Err(error) => {
                complete = false;
                tracing::warn!(%error, "ID3 identifier import continued after a malformed frame");
            }
        }
    }
    match file_type {
        FileType::Flac => {
            if let Err(error) = collect_flac_comments(bytes, id3_offset, &mut observations) {
                complete = false;
                tracing::warn!(%error, "continuing after malformed FLAC Vorbis comments");
            }
        }
        FileType::Vorbis | FileType::Opus | FileType::Speex => {
            if let Err(error) = collect_ogg_comments(file_type, bytes, &mut observations) {
                complete = false;
                tracing::warn!(%error, "continuing after malformed Ogg Vorbis comments");
            }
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
    Ok(TagImport {
        observations,
        complete,
    })
}

fn collect_flac_comments(
    bytes: &[u8],
    id3_offset: Option<usize>,
    output: &mut Vec<TagObservation>,
) -> Result<()> {
    let search_start = id3_offset
        .map(|offset| offset + 10 + syncsafe(&bytes[offset + 6..offset + 10]) as usize)
        .unwrap_or(0);
    let relative = bytes
        .get(search_start..)
        .unwrap_or_default()
        .windows(4)
        .position(|window| window == b"fLaC")
        .ok_or_else(|| anyhow!("missing FLAC signature"))?;
    let mut cursor = search_start + relative + 4;
    loop {
        let header = bytes
            .get(cursor..cursor + 4)
            .ok_or_else(|| anyhow!("truncated FLAC metadata header"))?;
        let last = header[0] & 0x80 != 0;
        let block_type = header[0] & 0x7f;
        let length = be_uint(&header[1..4]) as usize;
        let start = cursor + 4;
        let end = start
            .checked_add(length)
            .ok_or_else(|| anyhow!("FLAC metadata length overflow"))?;
        let payload = bytes
            .get(start..end)
            .ok_or_else(|| anyhow!("truncated FLAC metadata block"))?;
        if block_type == 4 {
            return parse_vorbis_payload(payload, output);
        }
        cursor = end;
        if last {
            return Ok(());
        }
    }
}

fn collect_ogg_comments(
    file_type: FileType,
    bytes: &[u8],
    output: &mut Vec<TagObservation>,
) -> Result<()> {
    let packets = ogg_packets(bytes)?;
    match file_type {
        FileType::Vorbis => {
            if let Some(packet) = packets
                .iter()
                .find(|packet| packet.starts_with(b"\x03vorbis"))
            {
                return parse_vorbis_payload(&packet[7..], output);
            }
        }
        FileType::Opus => {
            if let Some(packet) = packets
                .iter()
                .find(|packet| packet.starts_with(b"OpusTags"))
            {
                return parse_vorbis_payload(&packet[8..], output);
            }
        }
        FileType::Speex => {
            if let Some(index) = packets
                .iter()
                .position(|packet| packet.starts_with(b"Speex   "))
                && let Some(packet) = packets.get(index + 1)
            {
                return parse_vorbis_payload(packet, output);
            }
        }
        _ => {}
    }
    Ok(())
}

fn ogg_packets(bytes: &[u8]) -> Result<Vec<Vec<u8>>> {
    let mut packets = Vec::new();
    let mut current = Vec::new();
    let mut cursor = 0;
    while cursor < bytes.len() {
        if cursor + 27 > bytes.len() || &bytes[cursor..cursor + 4] != b"OggS" {
            bail!("invalid Ogg page header")
        }
        let segment_count = bytes[cursor + 26] as usize;
        let table = cursor + 27;
        let mut payload = table + segment_count;
        if payload > bytes.len() {
            bail!("truncated Ogg segment table")
        }
        for index in 0..segment_count {
            let length = bytes[table + index] as usize;
            let end = payload + length;
            if end > bytes.len() {
                bail!("truncated Ogg packet data")
            }
            current.extend_from_slice(&bytes[payload..end]);
            payload = end;
            if length < 255 {
                packets.push(std::mem::take(&mut current));
            }
        }
        cursor = payload;
    }
    Ok(packets)
}

fn parse_vorbis_payload(payload: &[u8], output: &mut Vec<TagObservation>) -> Result<()> {
    let mut cursor = 0;
    let vendor_length = read_u32le(payload, &mut cursor)? as usize;
    cursor = cursor
        .checked_add(vendor_length)
        .ok_or_else(|| anyhow!("Vorbis vendor length overflow"))?;
    if cursor > payload.len() {
        bail!("truncated Vorbis vendor")
    }
    let count = read_u32le(payload, &mut cursor)?;
    for _ in 0..count {
        let length = read_u32le(payload, &mut cursor)? as usize;
        let end = cursor
            .checked_add(length)
            .ok_or_else(|| anyhow!("Vorbis comment length overflow"))?;
        let comment = payload
            .get(cursor..end)
            .ok_or_else(|| anyhow!("truncated Vorbis comment"))?;
        cursor = end;
        collect_vorbis_comment(comment, output);
    }
    Ok(())
}

fn read_u32le(payload: &[u8], cursor: &mut usize) -> Result<u32> {
    let bytes = payload
        .get(*cursor..*cursor + 4)
        .ok_or_else(|| anyhow!("truncated Vorbis integer"))?;
    *cursor += 4;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn collect_vorbis_comment(comment: &[u8], output: &mut Vec<TagObservation>) {
    let Some(separator) = comment.iter().position(|byte| *byte == b'=') else {
        tracing::warn!("ignoring Vorbis comment without a key/value separator");
        return;
    };
    let Ok(key) = std::str::from_utf8(&comment[..separator]) else {
        tracing::warn!("ignoring non-UTF-8 Vorbis key");
        return;
    };
    let Some(kind) = vorbis_kind(key) else {
        return;
    };
    let value = &comment[separator + 1..];
    push(
        output,
        "VorbisComments",
        "VorbisComments",
        key,
        value,
        String::from_utf8_lossy(value).into_owned(),
        kind,
    );
    if std::str::from_utf8(value).is_err()
        && let Some(observation) = output.last_mut()
    {
        observation.is_valid = false;
        observation.validation_error =
            Some("non-UTF-8 Vorbis value; original bytes preserved in value_hex".into());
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

fn push_unparsed(output: &mut Vec<TagObservation>, frame: &str, raw: &[u8], error: &str) {
    output.push(TagObservation {
        tag_format: "ID3v2".into(),
        namespace: frame.into(),
        key: frame.into(),
        value: String::from_utf8_lossy(raw).into_owned(),
        value_hex: hex(raw),
        identifier_kind: IdentifierKind::Unparsed,
        value_order: output.len(),
        is_valid: false,
        validation_error: Some(error.to_string()),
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
        IdentifierKind::Unparsed => Err("encoded frame requires an unparsed diagnostic".into()),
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

fn supported_identifier_frame(id: &str) -> bool {
    matches!(id, "TXXX" | "TXX" | "UFID" | "UFI" | "TSRC" | "TSC")
}

fn parse_id3_tag(bytes: &[u8], offset: usize, output: &mut Vec<TagObservation>) -> Result<bool> {
    let mut complete = true;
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
    if major != 4 && flags & 0x80 != 0 {
        // ID3v2.3 applies unsynchronisation at tag level. ID3v2.4 sizes are
        // read first and each frame is reversed exactly once below.
        unsynchronized = deunsynchronize(raw);
        data = &unsynchronized;
    }
    let mut cursor = extended_header_len(data, major, flags)?;
    while cursor < data.len() {
        let header_len = if major == 2 { 6 } else { 10 };
        if cursor + header_len > data.len() {
            complete = false;
            break;
        }
        let frame_header = &data[cursor..cursor + header_len];
        if frame_header.iter().all(|byte| *byte == 0) {
            break;
        }
        let id_len = if major == 2 { 3 } else { 4 };
        let Ok(id) = std::str::from_utf8(&frame_header[..id_len]) else {
            complete = false;
            tracing::warn!("stopping ID3 import at a non-ASCII frame identifier");
            break;
        };
        if !id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            complete = false;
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
        if !supported_identifier_frame(id) {
            // APIC and unrelated frames are never cached or rendered, including
            // when compressed or encrypted. Only their encoded size is skipped.
            cursor = frame_end;
            continue;
        }
        let content = &data[start..frame_end];
        let format_flags = if major == 2 {
            0
        } else {
            frame_header[header_len - 1]
        };
        let content = match prepare_frame_content(
            major,
            format_flags,
            content,
            major == 4 && flags & 0x80 != 0,
        ) {
            Ok(content) => content,
            Err(error) => {
                complete = false;
                let diagnostic = error.to_string();
                push_unparsed(output, id, content, &diagnostic);
                tracing::warn!(%error, frame = id, "preserving unsupported ID3 frame as a diagnostic");
                cursor = frame_end;
                continue;
            }
        };
        let result = match id {
            "TXXX" | "TXX" => parse_txxx(&content, output),
            "UFID" | "UFI" => {
                parse_ufid(&content, output);
                Ok(())
            }
            "TSRC" | "TSC" => parse_text(id, &content, output),
            _ => Ok(()),
        };
        if let Err(error) = result {
            complete = false;
            tracing::warn!(%error, frame = id, "continuing after malformed ID3 frame content");
        }
        cursor = frame_end;
    }
    Ok(complete)
}

fn prepare_frame_content(
    major: u8,
    format_flags: u8,
    content: &[u8],
    tag_unsynchronised: bool,
) -> Result<Cow<'_, [u8]>> {
    // ID3v2.4 reverses unsynchronisation once for the complete frame payload,
    // then interprets group/data-length fields. Encoded frame sizes were already
    // consumed by the caller, so subsequent frame offsets remain correct.
    let content = if major == 4 && (tag_unsynchronised || format_flags & 0x02 != 0) {
        Cow::Owned(deunsynchronize(content))
    } else {
        Cow::Borrowed(content)
    };
    let mut offset = 0;
    if major == 4 {
        if format_flags & 0x40 != 0 {
            offset += 1; // Group identifier.
        }
        if format_flags & 0x08 != 0 || format_flags & 0x04 != 0 {
            bail!("compressed or encrypted ID3v2.4 frame requires a diagnostic, not misdecoding")
        }
        if format_flags & 0x01 != 0 {
            offset += 4; // Data-length indicator.
        }
    } else if major == 3 {
        if format_flags & 0x20 != 0 {
            offset += 1; // Group identifier.
        }
        if format_flags & 0x80 != 0 || format_flags & 0x40 != 0 {
            bail!("compressed or encrypted ID3v2.3 frame requires a diagnostic, not misdecoding")
        }
    }
    if offset > content.len() {
        bail!("truncated ID3 frame-format fields")
    }
    match content {
        Cow::Owned(bytes) => Ok(Cow::Owned(bytes[offset..].to_vec())),
        Cow::Borrowed(bytes) => Ok(Cow::Borrowed(&bytes[offset..])),
    }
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
    let (description, values) = match split_terminator(payload, encoding) {
        Ok(parts) => parts,
        Err(error) => {
            let text = decode_text(encoding, payload);
            if let Some((description, kind)) = id3_kind_prefix(&text) {
                let raw_value = payload;
                push(
                    output,
                    "ID3v2",
                    "TXXX",
                    description,
                    raw_value,
                    decode_text(encoding, raw_value),
                    kind,
                );
                if let Some(observation) = output.last_mut() {
                    observation.is_valid = false;
                    observation.validation_error =
                        Some(format!("malformed TXXX terminator: {error}"));
                }
            } else {
                tracing::warn!(%error, "ignoring unrelated malformed TXXX frame");
            }
            return Ok(());
        }
    };
    let values = split_values(values, encoding);
    let byte_order = utf16_byte_order(encoding, description).or_else(|| {
        values
            .first()
            .and_then(|value| utf16_byte_order(encoding, value))
    });
    let description = decode_text_with_order(encoding, description, byte_order);
    let Some(kind) = id3_kind(&description) else {
        return Ok(());
    };
    for raw in values {
        push(
            output,
            "ID3v2",
            "TXXX",
            &description,
            raw,
            decode_text_with_order(encoding, raw, byte_order),
            kind,
        );
    }
    Ok(())
}

const ID3_DESCRIPTIONS: &[&str] = &[
    "MusicBrainz Artist Id",
    "MusicBrainz Album Artist Id",
    "MusicBrainz Release Group Id",
    "MusicBrainz Album Id",
    "MusicBrainz Release Track Id",
    "MusicBrainz Work Id",
    "Acoustid Id",
    "Acoustid Fingerprint",
    "BARCODE",
    "CATALOGNUMBER",
];

fn id3_kind_prefix(text: &str) -> Option<(&str, IdentifierKind)> {
    ID3_DESCRIPTIONS
        .iter()
        .find(|description| text.starts_with(**description))
        .map(|description| {
            (
                *description,
                id3_kind(description).expect("known ID3 description"),
            )
        })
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
    let terminator = content.iter().position(|byte| *byte == 0);
    let end = terminator.unwrap_or(content.len());
    if terminator.is_none() && content.starts_with(UFID_OWNER.as_bytes()) {
        push(
            output,
            "ID3v2",
            "UFID",
            UFID_OWNER,
            content,
            String::from_utf8_lossy(content).into_owned(),
            IdentifierKind::Recording,
        );
        if let Some(observation) = output.last_mut() {
            observation.is_valid = false;
            observation.validation_error = Some("missing UFID owner terminator".into());
        }
        return;
    }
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
    let values = split_values(payload, encoding);
    let byte_order = values
        .first()
        .and_then(|value| utf16_byte_order(encoding, value));
    for raw in values {
        push(
            output,
            "ID3v2",
            id,
            id,
            raw,
            decode_text_with_order(encoding, raw, byte_order),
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
    let mut values = if matches!(encoding, 1 | 2) {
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
    };
    // One terminator ends the value; it does not declare another empty value.
    // A second terminator still preserves a real empty, malformed declaration.
    let terminated = if matches!(encoding, 1 | 2) {
        payload.ends_with(&[0, 0])
    } else {
        payload.ends_with(&[0])
    };
    if terminated && values.last().is_some_and(|value| value.is_empty()) {
        values.pop();
    }
    values
}

fn decode_text(encoding: u8, bytes: &[u8]) -> String {
    decode_text_with_order(encoding, bytes, None)
}

fn utf16_byte_order(encoding: u8, bytes: &[u8]) -> Option<bool> {
    if encoding != 1 {
        return None;
    }
    match bytes {
        [0xff, 0xfe, ..] => Some(true),
        [0xfe, 0xff, ..] => Some(false),
        _ => None,
    }
}

fn decode_text_with_order(encoding: u8, bytes: &[u8], little: Option<bool>) -> String {
    match encoding {
        0 => bytes.iter().map(|byte| char::from(*byte)).collect(),
        1 => {
            let (little, payload) = match bytes {
                [0xff, 0xfe, rest @ ..] => (true, rest),
                [0xfe, 0xff, rest @ ..] => (false, rest),
                _ => (little.unwrap_or(false), bytes),
            };
            decode_utf16(payload, little)
        }
        2 => decode_utf16(bytes, false),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn decode_utf16(bytes: &[u8], little: bool) -> String {
    let (chunks, remainder) = bytes.as_chunks::<2>();
    let units = chunks.iter().map(|pair| {
        if little {
            u16::from_le_bytes([pair[0], pair[1]])
        } else {
            u16::from_be_bytes([pair[0], pair[1]])
        }
    });
    let mut decoded: String = char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    if !remainder.is_empty() {
        // Never silently discard an unmatched byte and accidentally validate a
        // well-formed identifier. The raw slice remains available in value_hex.
        decoded.push(char::REPLACEMENT_CHARACTER);
    }
    decoded
}

fn deunsynchronize(bytes: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        output.push(bytes[index]);
        if bytes[index] == 0xff && index + 1 < bytes.len() && bytes[index + 1] == 0 {
            // Unsynchronisation inserts 00 after FF, including FF 00 00 -> FF 00.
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

    #[test]
    fn one_terminator_does_not_invent_an_empty_identifier() {
        const ID: &str = "44444444-4444-4444-8444-444444444444";
        assert_eq!(split_values(format!("{ID}\0").as_bytes(), 3).len(), 1);
        let terminated_twice = format!("{ID}\0\0");
        let twice = split_values(terminated_twice.as_bytes(), 3);
        assert_eq!(
            twice.len(),
            2,
            "a real second empty value remains diagnostic"
        );
        assert!(twice[1].is_empty());

        let mut utf16 = vec![0xff, 0xfe];
        for unit in ID.encode_utf16() {
            utf16.extend_from_slice(&unit.to_le_bytes());
        }
        utf16.extend_from_slice(&[0, 0]);
        let values = split_values(&utf16, 1);
        assert_eq!(values.len(), 1);
        assert_eq!(decode_text(1, values[0]), ID);
    }

    #[test]
    fn unsynchronisation_and_frame_flags_are_decoded() {
        assert_eq!(
            deunsynchronize(&[0xff, 0, 0, 0xff, 0, 1]),
            vec![0xff, 0, 0xff, 1]
        );
        let content = [9, 0, 0, 0, 100, 0xff, 0, 0];
        let prepared = prepare_frame_content(4, 0x40 | 0x01 | 0x02, &content, false).unwrap();
        assert_eq!(&prepared[..], &[0xff, 0]);
        assert!(prepare_frame_content(4, 0x08, &content, false).is_err());
        let grouped = prepare_frame_content(3, 0x20, &[7, 1, 2], false).unwrap();
        assert_eq!(&grouped[..], &[1, 2]);
    }

    #[test]
    fn vorbis_non_utf8_values_keep_original_bytes_and_diagnostics() {
        const A: &str = "44444444-4444-4444-8444-444444444444";
        let mut payload = Vec::new();
        payload.extend_from_slice(&0u32.to_le_bytes()); // Empty vendor.
        payload.extend_from_slice(&2u32.to_le_bytes());
        for comment in [
            format!("MUSICBRAINZ_ARTISTID={A}").into_bytes(),
            b"MUSICBRAINZ_WORKID=bad\xff".to_vec(),
        ] {
            payload.extend_from_slice(&(comment.len() as u32).to_le_bytes());
            payload.extend_from_slice(&comment);
        }
        let mut observations = Vec::new();
        parse_vorbis_payload(&payload, &mut observations).unwrap();
        assert_eq!(observations.len(), 2);
        assert!(observations[0].is_valid);
        assert!(!observations[1].is_valid);
        assert!(observations[1].value_hex.ends_with("ff"));
        assert!(
            observations[1]
                .validation_error
                .as_deref()
                .unwrap()
                .contains("non-UTF-8")
        );
    }

    #[test]
    fn unsupported_frame_encoding_preserves_raw_diagnostic_and_later_evidence() {
        const TRACK: &str = "33333333-3333-4333-8333-333333333333";
        let mut compressed = test_txxx("MusicBrainz Album Id", "encoded");
        compressed[9] = 0x08; // ID3v2.4 compression flag.
        let raw_content = compressed[10..].to_vec();
        let bytes = test_tag(vec![
            compressed,
            test_txxx("MusicBrainz Release Track Id", TRACK),
        ]);
        let mut observations = Vec::new();
        parse_id3_tag(&bytes, 0, &mut observations).unwrap();
        assert_eq!(observations.len(), 2);
        assert_eq!(observations[0].identifier_kind, IdentifierKind::Unparsed);
        assert!(!observations[0].is_valid);
        assert_eq!(observations[0].value_hex, hex(&raw_content));
        assert!(
            observations[0]
                .validation_error
                .as_deref()
                .unwrap()
                .contains("compressed or encrypted")
        );
        assert_eq!(
            observations[1].identifier_kind,
            IdentifierKind::ReleaseTrack
        );
        assert_eq!(observations[1].value, TRACK);
        assert!(observations[1].is_valid);
    }

    fn unsynchronised(bytes: &[u8]) -> Vec<u8> {
        let mut output = Vec::new();
        for byte in bytes {
            output.push(*byte);
            if *byte == 0xff {
                output.push(0);
            }
        }
        output
    }

    #[test]
    fn tag_and_frame_unsynchronisation_is_applied_once_at_frame_layer() {
        let mut content = UFID_OWNER.as_bytes().to_vec();
        content.push(0);
        content.extend_from_slice(&[0xff, 0, 0]);
        let encoded = unsynchronised(&content);
        let mut frame = test_frame("UFID", &encoded);
        frame[9] |= 0x02;
        let mut bytes = test_tag(vec![frame]);
        bytes[5] = 0x80;
        let mut observations = Vec::new();
        parse_id3_tag(&bytes, 0, &mut observations).unwrap();
        assert_eq!(observations.len(), 1);
        assert_eq!(observations[0].value_hex, hex(&[0xff, 0, 0]));
    }

    fn utf16le(text: &str, bom: bool) -> Vec<u8> {
        let mut bytes = Vec::new();
        if bom {
            bytes.extend_from_slice(&[0xff, 0xfe]);
        }
        for unit in text.encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn utf16_values_inherit_description_byte_order() {
        const A: &str = "44444444-4444-4444-8444-444444444444";
        const B: &str = "55555555-5555-4555-8555-555555555555";
        let mut content = vec![1];
        content.extend_from_slice(&utf16le("MusicBrainz Artist Id", true));
        content.extend_from_slice(&[0, 0]);
        content.extend_from_slice(&utf16le(A, false));
        content.extend_from_slice(&[0, 0]);
        content.extend_from_slice(&utf16le(B, false));
        content.extend_from_slice(&[0, 0]);
        let bytes = test_tag(vec![test_frame("TXXX", &content)]);
        let mut observations = Vec::new();
        parse_id3_tag(&bytes, 0, &mut observations).unwrap();
        let values: Vec<&str> = observations
            .iter()
            .map(|observation| observation.value.as_str())
            .collect();
        assert_eq!(values, vec![A, B]);
    }

    #[test]
    fn odd_utf16_and_unterminated_ufid_are_diagnostics() {
        const ID: &str = "44444444-4444-4444-8444-444444444444";
        let mut content = vec![1];
        content.extend_from_slice(&utf16le("MusicBrainz Artist Id", true));
        content.extend_from_slice(&[0, 0]);
        content.extend_from_slice(&utf16le(ID, false));
        content.push(0x41);
        let bytes = test_tag(vec![test_frame("TXXX", &content)]);
        let mut observations = Vec::new();
        parse_id3_tag(&bytes, 0, &mut observations).unwrap();
        assert!(!observations[0].is_valid);
        assert!(observations[0].value.contains(char::REPLACEMENT_CHARACTER));

        let mut observations = Vec::new();
        parse_ufid(format!("{UFID_OWNER}{ID}").as_bytes(), &mut observations);
        assert_eq!(observations.len(), 1);
        assert!(!observations[0].is_valid);
        assert!(
            observations[0]
                .validation_error
                .as_deref()
                .unwrap()
                .contains("terminator")
        );
    }

    #[test]
    fn apic_and_unrelated_frames_are_not_cached_as_identity_evidence() {
        const TRACK: &str = "33333333-3333-4333-8333-333333333333";
        let mut apic = test_frame("APIC", b"SECRET-IMAGE-BYTES");
        apic[9] = 0x08;
        let mut unrelated = test_txxx("Unrelated", "encoded");
        unrelated[9] = 0x08;
        let bytes = test_tag(vec![
            apic,
            unrelated,
            test_txxx("MusicBrainz Release Track Id", TRACK),
        ]);
        let mut observations = Vec::new();
        parse_id3_tag(&bytes, 0, &mut observations).unwrap();
        assert_eq!(observations.len(), 2);
        assert!(observations.iter().all(|observation| {
            observation.identifier_kind != IdentifierKind::Unparsed
                || observation.namespace == "TXXX"
        }));
        assert!(!observations.iter().any(|observation| {
            observation.value.contains("SECRET-IMAGE-BYTES")
                || observation.value_hex.contains(&hex(b"SECRET-IMAGE-BYTES"))
        }));
        assert_eq!(observations[1].value, TRACK);
        assert!(observations[1].is_valid);
    }
}
