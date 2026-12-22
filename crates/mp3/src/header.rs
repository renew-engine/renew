//! The 32-bit frame header (ISO/IEC 11172-3 clause 2.4.2.3, extended by
//! ISO/IEC 13818-3 for the lower sampling frequencies and by the common
//! MPEG-2.5 extension for 8, 11.025 and 12 kHz).

/// The MPEG audio version of a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MpegVersion {
    /// ISO/IEC 11172-3: 32, 44.1 and 48 kHz, two granules per frame.
    Mpeg1,
    /// ISO/IEC 13818-3 lower sampling frequencies: 16, 22.05 and 24 kHz.
    Mpeg2,
    /// The MPEG-2.5 extension: 8, 11.025 and 12 kHz.
    Mpeg25,
}

/// The channel mode field of a frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ChannelMode {
    /// Two independent channels.
    Stereo,
    /// Two channels with mid-side and/or intensity stereo (see `mode_extension`).
    JointStereo,
    /// Two unrelated channels, decoded as stereo.
    DualChannel,
    /// One channel.
    Mono,
}

/// A parsed Layer III frame header.
// The flags mirror the header's one-bit fields.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    /// MPEG version.
    pub version: MpegVersion,
    /// Whether a 16-bit CRC follows the header.
    pub protected: bool,
    /// Bitrate in kbit/s; 0 for a free-format stream.
    pub bitrate_kbps: u32,
    /// Sampling frequency in Hz.
    pub sample_rate: u32,
    /// Whether the frame carries one padding byte.
    pub padding: bool,
    /// The private bit, ignored by decoding.
    pub private: bool,
    /// Channel mode.
    pub channel_mode: ChannelMode,
    /// Joint-stereo tools in use: bit 0 intensity stereo, bit 1 mid-side stereo.
    pub mode_extension: u8,
    /// The copyright bit.
    pub copyright: bool,
    /// The original/copy bit.
    pub original: bool,
    /// De-emphasis the encoder asked for: 0 none, 1 50/15 microseconds,
    /// 2 reserved, 3 CCITT J.17. Not applied by the decoder.
    pub emphasis: u8,
}

const BITRATES_V1: [u32; 15] = [
    0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
];
const BITRATES_V2: [u32; 15] = [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
const RATES: [[u32; 3]; 3] = [
    [44_100, 48_000, 32_000],
    [22_050, 24_000, 16_000],
    [11_025, 12_000, 8_000],
];

/// The MPEG audio layer (1, 2 or 3) a syntactically valid header names, if any.
pub(crate) fn mpeg_layer(bytes: [u8; 4]) -> Option<u8> {
    if bytes[0] != 0xFF || bytes[1] & 0xE0 != 0xE0 || (bytes[1] >> 3) & 3 == 1 {
        return None;
    }
    if bytes[2] >> 4 == 15 || (bytes[2] >> 2) & 3 == 3 {
        return None;
    }
    match (bytes[1] >> 1) & 3 {
        1 => Some(3),
        2 => Some(2),
        3 => Some(1),
        _ => None,
    }
}

impl FrameHeader {
    /// Parses four header bytes. Returns `None` unless they are a valid
    /// Layer III header (sync word, no reserved version, sampling
    /// frequency or bitrate). The reserved emphasis value is accepted, as
    /// decoding does not use the field.
    #[must_use]
    pub fn parse(bytes: [u8; 4]) -> Option<Self> {
        if mpeg_layer(bytes) != Some(3) {
            return None;
        }
        let version = match (bytes[1] >> 3) & 3 {
            3 => MpegVersion::Mpeg1,
            2 => MpegVersion::Mpeg2,
            _ => MpegVersion::Mpeg25,
        };
        let bitrate_index = usize::from(bytes[2] >> 4);
        let rate_index = usize::from((bytes[2] >> 2) & 3);
        let (bitrate_kbps, sample_rate) = match version {
            MpegVersion::Mpeg1 => (BITRATES_V1[bitrate_index], RATES[0][rate_index]),
            MpegVersion::Mpeg2 => (BITRATES_V2[bitrate_index], RATES[1][rate_index]),
            MpegVersion::Mpeg25 => (BITRATES_V2[bitrate_index], RATES[2][rate_index]),
        };
        let channel_mode = match bytes[3] >> 6 {
            0 => ChannelMode::Stereo,
            1 => ChannelMode::JointStereo,
            2 => ChannelMode::DualChannel,
            _ => ChannelMode::Mono,
        };
        Some(Self {
            version,
            protected: bytes[1] & 1 == 0,
            bitrate_kbps,
            sample_rate,
            padding: bytes[2] & 2 != 0,
            private: bytes[2] & 1 != 0,
            channel_mode,
            mode_extension: (bytes[3] >> 4) & 3,
            copyright: bytes[3] & 8 != 0,
            original: bytes[3] & 4 != 0,
            emphasis: bytes[3] & 3,
        })
    }

    /// Output channels: 1 for mono, 2 otherwise.
    #[must_use]
    pub fn channels(&self) -> u16 {
        if self.channel_mode == ChannelMode::Mono {
            1
        } else {
            2
        }
    }

    /// PCM frames one frame decodes to: 1152 for MPEG-1, 576 otherwise.
    #[must_use]
    pub fn samples_per_frame(&self) -> usize {
        576 * self.granules()
    }

    /// Granules per frame: 2 for MPEG-1, 1 otherwise.
    #[must_use]
    pub fn granules(&self) -> usize {
        if self.version == MpegVersion::Mpeg1 {
            2
        } else {
            1
        }
    }

    /// Whether the stream is free format (bitrate index 0).
    #[must_use]
    pub fn is_free_format(&self) -> bool {
        self.bitrate_kbps == 0
    }

    /// Frame length in bytes including the header, or `None` for free
    /// format, where the length comes from the distance between frames.
    #[must_use]
    pub fn frame_bytes(&self) -> Option<usize> {
        if self.is_free_format() {
            return None;
        }
        let per_kbps: u32 = if self.version == MpegVersion::Mpeg1 {
            144_000
        } else {
            72_000
        };
        let bytes = per_kbps * self.bitrate_kbps / self.sample_rate + u32::from(self.padding);
        usize::try_from(bytes).ok()
    }

    /// Bytes of side information after the header (and CRC).
    #[must_use]
    pub fn side_info_bytes(&self) -> usize {
        match (self.version == MpegVersion::Mpeg1, self.channels()) {
            (true, 1) => 17,
            (true, _) => 32,
            (false, 1) => 9,
            (false, _) => 17,
        }
    }

    /// Index into the scale-factor band tables: 0..9 in the order
    /// 44.1, 48, 32, 22.05, 24, 16, 11.025, 12, 8 kHz.
    pub(crate) fn rate_table_index(&self) -> usize {
        let base = match self.version {
            MpegVersion::Mpeg1 => 0,
            MpegVersion::Mpeg2 => 3,
            MpegVersion::Mpeg25 => 6,
        };
        let within = match self.sample_rate {
            44_100 | 22_050 | 11_025 => 0,
            48_000 | 24_000 | 12_000 => 1,
            _ => 2,
        };
        base + within
    }

    /// Whether intensity stereo is on in this frame.
    pub(crate) fn intensity_stereo(&self) -> bool {
        self.channel_mode == ChannelMode::JointStereo && self.mode_extension & 1 != 0
    }

    /// Whether mid-side stereo is on in this frame.
    pub(crate) fn mid_side_stereo(&self) -> bool {
        self.channel_mode == ChannelMode::JointStereo && self.mode_extension & 2 != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_common_header() {
        // MPEG-1 Layer III, no CRC, 128 kbit/s, 44.1 kHz, joint stereo with mid-side.
        let h = FrameHeader::parse([0xFF, 0xFB, 0x90, 0x64]).expect("valid header");
        assert_eq!(h.version, MpegVersion::Mpeg1);
        assert!(!h.protected);
        assert_eq!(h.bitrate_kbps, 128);
        assert_eq!(h.sample_rate, 44_100);
        assert_eq!(h.channel_mode, ChannelMode::JointStereo);
        assert_eq!(h.mode_extension, 2);
        assert_eq!(h.frame_bytes(), Some(417));
        assert_eq!(h.samples_per_frame(), 1152);
        assert_eq!(h.side_info_bytes(), 32);
    }

    #[test]
    fn lower_sampling_frequencies_and_padding() {
        // MPEG-2, 64 kbit/s, 22.05 kHz, padded, mono.
        let h = FrameHeader::parse([0xFF, 0xF3, 0x82, 0xC0]).expect("valid header");
        assert_eq!(h.version, MpegVersion::Mpeg2);
        assert_eq!(h.sample_rate, 22_050);
        assert_eq!(h.frame_bytes(), Some(72_000 * 64 / 22_050 + 1));
        assert_eq!(h.samples_per_frame(), 576);
        assert_eq!(h.side_info_bytes(), 9);
        // MPEG-2.5 at 8 kHz.
        let h = FrameHeader::parse([0xFF, 0xE3, 0x18, 0xC0]).expect("valid header");
        assert_eq!(h.version, MpegVersion::Mpeg25);
        assert_eq!(h.sample_rate, 8_000);
        assert_eq!(h.rate_table_index(), 8);
    }

    #[test]
    fn rejects_reserved_fields_and_other_layers() {
        assert!(
            FrameHeader::parse([0xFF, 0xFB, 0xF0, 0x64]).is_none(),
            "bitrate 15"
        );
        assert!(
            FrameHeader::parse([0xFF, 0xFB, 0x9C, 0x64]).is_none(),
            "rate 3"
        );
        assert!(
            FrameHeader::parse([0xFF, 0xEB, 0x90, 0x64]).is_none(),
            "version 01"
        );
        assert_eq!(
            FrameHeader::parse([0xFF, 0xFB, 0x90, 0x66]).map(|h| h.emphasis),
            Some(2)
        );
        assert!(
            FrameHeader::parse([0xFF, 0xFD, 0x90, 0x64]).is_none(),
            "layer II"
        );
        assert_eq!(mpeg_layer([0xFF, 0xFD, 0x90, 0x64]), Some(2));
        assert!(
            FrameHeader::parse([0xFE, 0xFB, 0x90, 0x64]).is_none(),
            "sync"
        );
        let free = FrameHeader::parse([0xFF, 0xFB, 0x00, 0x64]).expect("free format is valid");
        assert!(free.is_free_format());
        assert_eq!(free.frame_bytes(), None);
    }
}
