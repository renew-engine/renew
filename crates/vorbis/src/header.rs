//! The three header packets (specification sections 4.2 and 5).

use crate::bits::{BitReader, ilog};
use crate::codebook::{Budget, Codebook, MAX_EXPANDED_VALUES, MAX_TABLE_VALUES};
use crate::error::{Header, VorbisError};
use crate::floor::Floor;
use crate::residue::Residue;

/// The most codebook entries one setup header may declare over all its
/// codebooks. The largest codebooks real encoders write have a few
/// thousand entries. With the caps on explicitly listed values (2^21) and
/// on expanded lattice values (2^21), this bounds what a hostile setup
/// header can make the decoder allocate to about 30 MiB of tables.
pub const MAX_CODEBOOK_ENTRIES: u32 = 1 << 20;

/// What the identification header says about a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VorbisInfo {
    /// Channels, 1 to 255, in the Vorbis order (see the crate docs).
    pub channels: u16,
    /// Frames per second.
    pub sample_rate: u32,
    /// The encoder's upper bitrate bound in bits per second; 0 or less
    /// when not given.
    pub bitrate_maximum: i32,
    /// The encoder's average bitrate in bits per second; 0 or less when
    /// not given.
    pub bitrate_nominal: i32,
    /// The encoder's lower bitrate bound in bits per second; 0 or less
    /// when not given.
    pub bitrate_minimum: i32,
    /// The short block size in samples (64 to 8192).
    pub blocksize_short: u16,
    /// The long block size in samples (64 to 8192, at least the short).
    pub blocksize_long: u16,
}

/// The comment header: who encoded the stream and its `KEY=value` tags.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Comments {
    /// The encoder's vendor string.
    pub vendor: String,
    /// The user comments as stored, normally `KEY=value`. Bytes that are
    /// not UTF-8 are replaced.
    pub entries: Vec<String>,
}

impl Comments {
    /// The value of the first comment whose key matches `key`, ignoring
    /// ASCII case.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.iter().find_map(|entry| {
            let (name, value) = entry.split_once('=')?;
            name.eq_ignore_ascii_case(key).then_some(value)
        })
    }

    /// The values of every comment whose key matches `key`, ignoring
    /// ASCII case, in stored order.
    pub fn get_all<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.entries.iter().filter_map(move |entry| {
            let (name, value) = entry.split_once('=')?;
            name.eq_ignore_ascii_case(key).then_some(value)
        })
    }
}

/// Check the common header start: packet type and `vorbis`.
fn signature(packet: &[u8], kind: u8, header: Header) -> Result<&[u8], VorbisError> {
    match packet {
        [first, b'v', b'o', b'r', b'b', b'i', b's', rest @ ..] if *first == kind => Ok(rest),
        _ => Err(VorbisError::BadSignature { header }),
    }
}

/// Parse the identification header.
pub(crate) fn identification(packet: &[u8]) -> Result<VorbisInfo, VorbisError> {
    let header = Header::Identification;
    let body = signature(packet, 1, header)?;
    let truncated = VorbisError::HeaderTruncated { header };
    let mut r = BitReader::new(body);
    let version = r.read(32).ok_or(truncated)?;
    let channels = r.read(8).ok_or(truncated)?;
    let sample_rate = r.read(32).ok_or(truncated)?;
    let bitrate_maximum = r.read(32).ok_or(truncated)? as i32;
    let bitrate_nominal = r.read(32).ok_or(truncated)? as i32;
    let bitrate_minimum = r.read(32).ok_or(truncated)? as i32;
    let short = r.read(4).ok_or(truncated)?;
    let long = r.read(4).ok_or(truncated)?;
    let framing = r.flag().ok_or(truncated)?;
    if version != 0 {
        return Err(VorbisError::UnsupportedVersion { version });
    }
    if channels == 0 {
        return Err(VorbisError::NoChannels);
    }
    if sample_rate == 0 {
        return Err(VorbisError::ZeroSampleRate);
    }
    if !(6..=13).contains(&short) || !(6..=13).contains(&long) || short > long {
        return Err(VorbisError::BlockSizes {
            short: 1_u32.checked_shl(short).unwrap_or(0),
            long: 1_u32.checked_shl(long).unwrap_or(0),
        });
    }
    if !framing {
        return Err(VorbisError::FramingBit { header });
    }
    Ok(VorbisInfo {
        channels: channels as u16,
        sample_rate,
        bitrate_maximum,
        bitrate_nominal,
        bitrate_minimum,
        blocksize_short: 1 << short,
        blocksize_long: 1 << long,
    })
}

/// Reads the byte-aligned fields of the comment header.
struct Fields<'a> {
    rest: &'a [u8],
}

impl<'a> Fields<'a> {
    const TRUNCATED: VorbisError = VorbisError::HeaderTruncated {
        header: Header::Comment,
    };

    fn take(&mut self, len: usize) -> Result<&'a [u8], VorbisError> {
        let (head, tail) = self.rest.split_at_checked(len).ok_or(Self::TRUNCATED)?;
        self.rest = tail;
        Ok(head)
    }

    fn length(&mut self) -> Result<usize, VorbisError> {
        let (bytes, tail) = self.rest.split_first_chunk::<4>().ok_or(Self::TRUNCATED)?;
        self.rest = tail;
        Ok(u32::from_le_bytes(*bytes) as usize)
    }

    fn string(&mut self) -> Result<String, VorbisError> {
        let len = self.length()?;
        Ok(String::from_utf8_lossy(self.take(len)?).into_owned())
    }
}

/// Parse the comment header.
pub(crate) fn comments(packet: &[u8]) -> Result<Comments, VorbisError> {
    let header = Header::Comment;
    let mut fields = Fields {
        rest: signature(packet, 3, header)?,
    };
    let vendor = fields.string()?;
    let count = fields.length()?;
    let mut entries = Vec::new();
    for _ in 0..count {
        entries.push(fields.string()?);
    }
    match fields.take(1)? {
        [framing] if framing & 1 == 1 => Ok(Comments { vendor, entries }),
        _ => Err(VorbisError::FramingBit { header }),
    }
}

/// One channel mapping (mapping type 0).
#[derive(Debug, Clone)]
pub(crate) struct Mapping {
    /// Coupling steps as (magnitude, angle) channels.
    pub(crate) coupling: Vec<(u8, u8)>,
    /// The submap of each channel.
    pub(crate) mux: Vec<u8>,
    /// Floor and residue of each submap.
    pub(crate) submaps: Vec<(u8, u8)>,
    /// The channels of each submap, ascending.
    pub(crate) submap_channels: Vec<Vec<u8>>,
}

/// One mode.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Mode {
    pub(crate) long: bool,
    pub(crate) mapping: u8,
}

/// The decoded setup header.
#[derive(Debug, Clone)]
pub(crate) struct Setup {
    pub(crate) books: Vec<Codebook>,
    pub(crate) floors: Vec<Floor>,
    pub(crate) residues: Vec<Residue>,
    pub(crate) mappings: Vec<Mapping>,
    pub(crate) modes: Vec<Mode>,
}

/// Parse the setup header for a stream described by `info`.
pub(crate) fn setup(packet: &[u8], info: &VorbisInfo) -> Result<Setup, VorbisError> {
    let header = Header::Setup;
    let body = signature(packet, 5, header)?;
    let truncated = VorbisError::HeaderTruncated { header };
    let mut r = BitReader::new(body);

    let book_count = r.read(8).ok_or(truncated)? + 1;
    let mut budget = Budget {
        entries: u64::from(MAX_CODEBOOK_ENTRIES),
        values: MAX_EXPANDED_VALUES,
        tables: MAX_TABLE_VALUES,
    };
    let mut books = Vec::with_capacity(book_count as usize);
    for book in 0..book_count {
        books.push(Codebook::read(&mut r, book as u16, &mut budget)?);
    }

    let time_count = r.read(6).ok_or(truncated)? + 1;
    for _ in 0..time_count {
        if r.read(16).ok_or(truncated)? != 0 {
            return Err(VorbisError::TimeDomainTransform);
        }
    }

    let blocksizes = [
        usize::from(info.blocksize_short),
        usize::from(info.blocksize_long),
    ];
    let floor_count = r.read(6).ok_or(truncated)? + 1;
    let mut floors = Vec::with_capacity(floor_count as usize);
    for floor in 0..floor_count {
        floors.push(Floor::read(&mut r, floor as u8, &books, blocksizes)?);
    }

    let residue_count = r.read(6).ok_or(truncated)? + 1;
    let mut residues = Vec::with_capacity(residue_count as usize);
    for residue in 0..residue_count {
        residues.push(Residue::read(&mut r, residue as u8, &books)?);
    }

    let channels = u32::from(info.channels);
    let mapping_count = r.read(6).ok_or(truncated)? + 1;
    let mut mappings = Vec::with_capacity(mapping_count as usize);
    for index in 0..mapping_count {
        let index = index as u8;
        let bad = |reason| VorbisError::InvalidMapping {
            mapping: index,
            reason,
        };
        if r.read(16).ok_or(truncated)? != 0 {
            return Err(bad("a mapping type other than 0 is reserved"));
        }
        let submap_count = if r.flag().ok_or(truncated)? {
            r.read(4).ok_or(truncated)? + 1
        } else {
            1
        };
        let mut coupling = Vec::new();
        if r.flag().ok_or(truncated)? {
            let steps = r.read(8).ok_or(truncated)? + 1;
            let bits = ilog(channels - 1);
            for _ in 0..steps {
                let magnitude = r.read(bits).ok_or(truncated)?;
                let angle = r.read(bits).ok_or(truncated)?;
                if magnitude == angle || magnitude >= channels || angle >= channels {
                    return Err(bad("a coupling step names a missing or repeated channel"));
                }
                coupling.push((magnitude as u8, angle as u8));
            }
        }
        if r.read(2).ok_or(truncated)? != 0 {
            return Err(bad("the reserved field is not zero"));
        }
        let mut mux = vec![0_u8; channels as usize];
        if submap_count > 1 {
            for slot in &mut mux {
                let submap = r.read(4).ok_or(truncated)?;
                if submap >= submap_count {
                    return Err(bad("a channel is assigned a missing submap"));
                }
                *slot = submap as u8;
            }
        }
        let mut submaps = Vec::with_capacity(submap_count as usize);
        for _ in 0..submap_count {
            r.read(8).ok_or(truncated)?;
            let floor = r.read(8).ok_or(truncated)?;
            if floor >= floor_count {
                return Err(bad("a submap names a missing floor"));
            }
            let residue = r.read(8).ok_or(truncated)?;
            if residue >= residue_count {
                return Err(bad("a submap names a missing residue"));
            }
            submaps.push((floor as u8, residue as u8));
        }
        let submap_channels = (0..submap_count as u8)
            .map(|submap| {
                (0..channels as u8)
                    .filter(|&c| mux[usize::from(c)] == submap)
                    .collect()
            })
            .collect();
        mappings.push(Mapping {
            coupling,
            mux,
            submaps,
            submap_channels,
        });
    }

    let mode_count = r.read(6).ok_or(truncated)? + 1;
    let mut modes = Vec::with_capacity(mode_count as usize);
    for index in 0..mode_count {
        let bad = |reason| VorbisError::InvalidMode {
            mode: index as u8,
            reason,
        };
        let long = r.flag().ok_or(truncated)?;
        let window = r.read(16).ok_or(truncated)?;
        let transform = r.read(16).ok_or(truncated)?;
        let mapping = r.read(8).ok_or(truncated)?;
        if window != 0 || transform != 0 {
            return Err(bad("a window or transform type other than 0"));
        }
        if mapping >= mapping_count {
            return Err(bad("the mode names a missing mapping"));
        }
        modes.push(Mode {
            long,
            mapping: mapping as u8,
        });
    }
    if !r.flag().ok_or(truncated)? {
        return Err(VorbisError::FramingBit { header });
    }
    Ok(Setup {
        books,
        floors,
        residues,
        mappings,
        modes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identification_fields_and_checks() {
        let mut packet = vec![1];
        packet.extend_from_slice(b"vorbis");
        packet.extend_from_slice(&0_u32.to_le_bytes());
        packet.push(2);
        packet.extend_from_slice(&44_100_u32.to_le_bytes());
        packet.extend_from_slice(&0_i32.to_le_bytes());
        packet.extend_from_slice(&128_000_i32.to_le_bytes());
        packet.extend_from_slice(&0_i32.to_le_bytes());
        packet.push(0xb8); // short 2^8, long 2^11
        packet.push(1);
        let info = identification(&packet).unwrap();
        assert_eq!(info.channels, 2);
        assert_eq!(info.sample_rate, 44_100);
        assert_eq!(info.bitrate_nominal, 128_000);
        assert_eq!((info.blocksize_short, info.blocksize_long), (256, 2048));

        let mut mute = packet.clone();
        mute[11] = 0;
        assert_eq!(identification(&mute), Err(VorbisError::NoChannels));
        mute[11] = 2;
        mute[12..16].fill(0);
        assert_eq!(identification(&mute), Err(VorbisError::ZeroSampleRate));
        let mut swapped = packet.clone();
        swapped[28] = 0x8b;
        assert_eq!(
            identification(&swapped),
            Err(VorbisError::BlockSizes {
                short: 2048,
                long: 256
            })
        );
        let mut unframed = packet.clone();
        unframed[29] = 0;
        assert_eq!(
            identification(&unframed),
            Err(VorbisError::FramingBit {
                header: Header::Identification
            })
        );
        assert_eq!(
            identification(&packet[..20]),
            Err(VorbisError::HeaderTruncated {
                header: Header::Identification
            })
        );
        assert_eq!(
            identification(b"\x01vorbiz"),
            Err(VorbisError::BadSignature {
                header: Header::Identification
            })
        );
    }

    #[test]
    fn comments_parse_and_look_up_case_insensitively() {
        let mut packet = vec![3];
        packet.extend_from_slice(b"vorbis");
        packet.extend_from_slice(&4_u32.to_le_bytes());
        packet.extend_from_slice(b"test");
        packet.extend_from_slice(&4_u32.to_le_bytes());
        for entry in ["TITLE=Song", "loopstart=4410", "invalid", "Title=Song=2"] {
            packet.extend_from_slice(&(entry.len() as u32).to_le_bytes());
            packet.extend_from_slice(entry.as_bytes());
        }
        packet.push(1);
        let comments = comments(&packet).unwrap();
        assert_eq!(comments.vendor, "test");
        assert_eq!(comments.get("title"), Some("Song"));
        assert_eq!(
            comments.get_all("title").collect::<Vec<_>>(),
            ["Song", "Song=2"]
        );
        assert_eq!(comments.get("LOOPSTART"), Some("4410"));
        assert_eq!(comments.get("ARTIST"), None);
        // A count far beyond the bytes present is refused, not allocated.
        let mut hostile = packet[..15].to_vec();
        hostile.extend_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(
            super::comments(&hostile),
            Err(VorbisError::HeaderTruncated {
                header: Header::Comment
            })
        );
    }
}
