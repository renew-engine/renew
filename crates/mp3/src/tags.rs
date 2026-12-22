//! Metadata around and inside the audio: ID3v2 tags (skipped wherever
//! they appear), ID3v1 and APEv2 tags at the end (skipped), and the
//! Xing/Info, LAME and VBRI headers that fill the first frame of many files.

use crate::frame::side_info_range;
use crate::header::FrameHeader;

/// Length of the ID3v2 tag that starts at `bytes`, header to footer.
pub(crate) fn id3v2_len(bytes: &[u8]) -> Option<u64> {
    id3v2_size(bytes, *b"ID3").map(|(size, footer)| 10 + size + if footer { 10 } else { 0 })
}

/// Length of the ID3v2 tag whose footer ("3DI") is the 10 bytes given.
pub(crate) fn id3v2_footer_len(footer: &[u8]) -> Option<u64> {
    id3v2_size(footer, *b"3DI").map(|(size, _)| 20 + size)
}

fn id3v2_size(bytes: &[u8], magic: [u8; 3]) -> Option<(u64, bool)> {
    let b = bytes.get(..10)?;
    if b[..3] != magic || b[3] == 0xFF || b[4] == 0xFF || b[6..10].iter().any(|&x| x & 0x80 != 0) {
        return None;
    }
    let size = b[6..10]
        .iter()
        .fold(0u64, |acc, &x| (acc << 7) | u64::from(x));
    Some((size, b[5] & 0x10 != 0))
}

/// Whether the 128 bytes given are an ID3v1 tag.
pub(crate) fn is_id3v1(tail: &[u8]) -> bool {
    tail.len() == 128 && tail.starts_with(b"TAG")
}

/// Length of the APEv2 tag whose 32-byte footer is given, header included.
pub(crate) fn apev2_len(footer: &[u8]) -> Option<u64> {
    let f = footer.get(..32)?;
    if &f[..8] != b"APETAGEX" {
        return None;
    }
    let size = u64::from(u32::from_le_bytes([f[12], f[13], f[14], f[15]]));
    let flags = u32::from_le_bytes([f[20], f[21], f[22], f[23]]);
    let header = if flags & (1 << 31) != 0 { 32 } else { 0 };
    (size >= 32).then_some(size + header)
}

/// What an information frame (Xing/Info or VBRI) says about the stream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct InfoTag {
    /// Audio frames in the stream, not counting the information frame.
    pub frames: Option<u32>,
    /// Bytes of audio in the stream.
    pub bytes: Option<u32>,
    /// Whether the stream is variable bitrate ("Xing" or VBRI, not "Info").
    pub vbr: bool,
    /// Encoder delay and padding in samples, from a LAME tag.
    pub gapless: Option<(u16, u16)>,
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    let b = bytes.get(at..at + 4)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// Reads the Xing/Info (with an optional LAME extension) or VBRI header of
/// `frame`, a complete frame. Returns `None` for an ordinary audio frame.
pub(crate) fn parse_info_frame(header: &FrameHeader, frame: &[u8]) -> Option<InfoTag> {
    let at = side_info_range(header).end;
    match frame.get(at..at + 4) {
        Some(b"Xing" | b"Info") => Some(parse_xing(frame, at)),
        _ if frame.get(36..40) == Some(b"VBRI") => Some(InfoTag {
            frames: be32(frame, 36 + 14),
            bytes: be32(frame, 36 + 10),
            vbr: true,
            gapless: None,
        }),
        _ => None,
    }
}

fn parse_xing(frame: &[u8], at: usize) -> InfoTag {
    let mut tag = InfoTag {
        vbr: frame.get(at..at + 4) == Some(b"Xing"),
        ..InfoTag::default()
    };
    let flags = be32(frame, at + 4).unwrap_or(0);
    let mut p = at + 8;
    if flags & 1 != 0 {
        tag.frames = be32(frame, p);
        p += 4;
    }
    if flags & 2 != 0 {
        tag.bytes = be32(frame, p);
        p += 4;
    }
    if flags & 4 != 0 {
        // Seek table of 100 entries; exact seeking uses the frame index.
        p += 100;
    }
    if flags & 8 != 0 {
        p += 4;
    }
    // LAME extension: a 9-byte encoder name, then fixed fields; the delay
    // and padding are two 12-bit numbers at offset 21.
    if let Some(ext) = frame.get(p..p + 24)
        && ext[..4].iter().all(u8::is_ascii_alphanumeric)
    {
        let delay = (u16::from(ext[21]) << 4) | u16::from(ext[22] >> 4);
        let padding = (u16::from(ext[22] & 0x0F) << 8) | u16::from(ext[23]);
        tag.gapless = Some((delay, padding));
    }
    tag
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id3v2_sizes_are_syncsafe() {
        let tag = [b'I', b'D', b'3', 4, 0, 0x10, 0, 0, 0x02, 0x01];
        assert_eq!(id3v2_len(&tag), Some(10 + 257 + 10));
        let no_footer = [b'I', b'D', b'3', 3, 0, 0, 0, 0, 0, 5];
        assert_eq!(id3v2_len(&no_footer), Some(15));
        let bad = [b'I', b'D', b'3', 3, 0, 0, 0x80, 0, 0, 5];
        assert_eq!(id3v2_len(&bad), None);
        let footer = [b'3', b'D', b'I', 4, 0, 0x10, 0, 0, 0, 7];
        assert_eq!(id3v2_footer_len(&footer), Some(27));
    }

    #[test]
    fn ape_footer_length() {
        let mut footer = [0u8; 32];
        footer[..8].copy_from_slice(b"APETAGEX");
        footer[12] = 100;
        assert_eq!(apev2_len(&footer), Some(100));
        footer[23] = 0x80;
        assert_eq!(apev2_len(&footer), Some(132));
    }

    #[test]
    fn xing_and_lame_fields() {
        let header = FrameHeader::parse([0xFF, 0xFB, 0x90, 0x64]).expect("header");
        let mut frame = vec![0u8; 417];
        let at = 36;
        frame[at..at + 4].copy_from_slice(b"Info");
        frame[at + 7] = 0x0F;
        frame[at + 8..at + 12].copy_from_slice(&1000u32.to_be_bytes());
        frame[at + 12..at + 16].copy_from_slice(&417_000u32.to_be_bytes());
        let lame = at + 8 + 8 + 100 + 4;
        frame[lame..lame + 9].copy_from_slice(b"LAME3.100");
        // delay 576 (0x240), padding 1234 (0x4D2)
        frame[lame + 21..lame + 24].copy_from_slice(&[0x24, 0x04, 0xD2]);
        let tag = parse_info_frame(&header, &frame).expect("info frame");
        assert_eq!(tag.frames, Some(1000));
        assert_eq!(tag.bytes, Some(417_000));
        assert!(!tag.vbr);
        assert_eq!(tag.gapless, Some((576, 1234)));
    }
}

#[test]
fn a_xing_tag_can_omit_frame_count_and_encoder_name() {
    let tag = parse_xing(b"Xing\0\0\0\x02\0\0\x01\x80", 0);
    assert!(tag.vbr);
    assert_eq!(tag.frames, None);
    assert_eq!(tag.bytes, Some(384));
    assert_eq!(tag.gapless, None);
}
