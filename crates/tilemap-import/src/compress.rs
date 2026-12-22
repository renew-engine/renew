//! zlib and gzip frames around deflate, for compressed tile layer data.
//!
//! The deflate stream itself is decoded by `renew_png::inflate`, with the output capped at the
//! size the layer's dimensions call for, so a small document cannot ask for a large allocation.
//! Everything around it is checked here: the zlib header and its Adler-32 trailer, the gzip
//! header (with its optional fields and header checksum) and its CRC-32 and size trailer.

use core::fmt;
use renew_png::inflate::{InflateError, inflate};

/// How tile data is compressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Method {
    /// A zlib stream (RFC 1950).
    Zlib,
    /// A gzip member (RFC 1952).
    Gzip,
}

impl Method {
    /// The name Tiled writes for it.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Zlib => "zlib",
            Self::Gzip => "gzip",
        }
    }
}

/// What was wrong with compressed tile data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompressionFault {
    /// The data ends before its frame does.
    Truncated,
    /// The zlib header names another method, an impossible window, or fails its check bits.
    BadZlibHeader,
    /// The zlib stream asks for a preset dictionary, which tile data never has.
    PresetDictionary,
    /// The gzip magic number or method is wrong, or reserved flag bits are set.
    BadGzipHeader,
    /// The gzip header checksum does not match the header.
    HeaderChecksum,
    /// The deflate stream inside is malformed, or decodes to more than the layer holds.
    Deflate(InflateError),
    /// The checksum in the trailer does not match the decoded data (Adler-32 for zlib, CRC-32
    /// for gzip).
    Checksum {
        /// The checksum the trailer states.
        stated: u32,
        /// The checksum of what was decoded.
        computed: u32,
    },
    /// The gzip trailer states another decoded size.
    Size {
        /// The size the trailer states (modulo 2^32).
        stated: u32,
        /// The size decoded.
        decoded: u64,
    },
}

impl fmt::Display for CompressionFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("the data ends inside its frame"),
            Self::BadZlibHeader => f.write_str("the zlib header is not a deflate header"),
            Self::PresetDictionary => f.write_str("the zlib stream needs a preset dictionary"),
            Self::BadGzipHeader => f.write_str("the gzip header is not a deflate member header"),
            Self::HeaderChecksum => f.write_str("the gzip header checksum does not match"),
            Self::Deflate(e) => write!(f, "the deflate stream is malformed: {e:?}"),
            Self::Checksum { stated, computed } => write!(
                f,
                "the trailer checksum {stated:#010x} does not match the data's {computed:#010x}"
            ),
            Self::Size { stated, decoded } => write!(
                f,
                "the trailer states {stated} bytes, {decoded} were decoded"
            ),
        }
    }
}

/// The CRC-32 table (IEEE polynomial, reflected), built at compile time.
const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut n: u32 = 0;
    while n < 256 {
        let mut c = n;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[n as usize] = c;
        n += 1;
    }
    table
};

/// CRC-32 as gzip uses it.
pub(crate) fn crc32(bytes: &[u8]) -> u32 {
    let mut c = u32::MAX;
    for &b in bytes {
        c = CRC_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

/// Adler-32 as zlib uses it.
pub(crate) fn adler32(bytes: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let (mut a, mut b) = (1u32, 0u32);
    // 5552 bytes is the most that can be summed before `b` could overflow.
    for block in bytes.chunks(5552) {
        for &x in block {
            a += u32::from(x);
            b += a;
        }
        a %= MOD;
        b %= MOD;
    }
    (b << 16) | a
}

fn word_le(bytes: &[u8], at: usize) -> Result<u32, CompressionFault> {
    let b = bytes.get(at..at + 4).ok_or(CompressionFault::Truncated)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Decode compressed tile data, allowing at most `limit` bytes of output.
pub(crate) fn decompress(
    method: Method,
    bytes: &[u8],
    limit: usize,
) -> Result<Vec<u8>, CompressionFault> {
    match method {
        Method::Zlib => zlib(bytes, limit),
        Method::Gzip => gzip(bytes, limit),
    }
}

fn zlib(bytes: &[u8], limit: usize) -> Result<Vec<u8>, CompressionFault> {
    if bytes.len() < 6 {
        return Err(CompressionFault::Truncated);
    }
    let (cmf, flg) = (bytes[0], bytes[1]);
    if cmf & 0x0F != 8 || cmf >> 4 > 7 || (u16::from(cmf) << 8 | u16::from(flg)) % 31 != 0 {
        return Err(CompressionFault::BadZlibHeader);
    }
    if flg & 0x20 != 0 {
        return Err(CompressionFault::PresetDictionary);
    }
    let end = bytes.len() - 4;
    let out = inflate(&bytes[2..end], limit).map_err(CompressionFault::Deflate)?;
    let b = &bytes[end..];
    let stated = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    let computed = adler32(&out);
    if stated != computed {
        return Err(CompressionFault::Checksum { stated, computed });
    }
    Ok(out)
}

fn gzip(bytes: &[u8], limit: usize) -> Result<Vec<u8>, CompressionFault> {
    const FHCRC: u8 = 0x02;
    const FEXTRA: u8 = 0x04;
    const FNAME: u8 = 0x08;
    const FCOMMENT: u8 = 0x10;
    if bytes.len() < 18 {
        return Err(CompressionFault::Truncated);
    }
    let flags = bytes[3];
    if bytes[0] != 0x1F || bytes[1] != 0x8B || bytes[2] != 8 || flags & 0xE0 != 0 {
        return Err(CompressionFault::BadGzipHeader);
    }
    // The trailer is the last eight bytes; the header may not reach into it.
    let body_end = bytes.len() - 8;
    let mut at = 10;
    if flags & FEXTRA != 0 {
        let len = bytes.get(at..at + 2).ok_or(CompressionFault::Truncated)?;
        at += 2 + usize::from(u16::from_le_bytes([len[0], len[1]]));
    }
    for flag in [FNAME, FCOMMENT] {
        if flags & flag != 0 {
            let rest = bytes.get(at..body_end).ok_or(CompressionFault::Truncated)?;
            let zero = rest
                .iter()
                .position(|&b| b == 0)
                .ok_or(CompressionFault::Truncated)?;
            at += zero + 1;
        }
    }
    if flags & FHCRC != 0 {
        let stored = bytes.get(at..at + 2).ok_or(CompressionFault::Truncated)?;
        let stated = u16::from_le_bytes([stored[0], stored[1]]);
        if (crc32(&bytes[..at]) & 0xFFFF) as u16 != stated {
            return Err(CompressionFault::HeaderChecksum);
        }
        at += 2;
    }
    let body = bytes.get(at..body_end).ok_or(CompressionFault::Truncated)?;
    let out = inflate(body, limit).map_err(CompressionFault::Deflate)?;
    let stated = word_le(bytes, body_end)?;
    let computed = crc32(&out);
    if stated != computed {
        return Err(CompressionFault::Checksum { stated, computed });
    }
    let stated_size = word_le(bytes, body_end + 4)?;
    if u64::from(stated_size) != out.len() as u64 & 0xFFFF_FFFF {
        return Err(CompressionFault::Size {
            stated: stated_size,
            decoded: out.len() as u64,
        });
    }
    Ok(out)
}

/// A gzip member around `raw`, for tests: the deflate stream comes from the zlib compressor.
#[cfg(test)]
pub(crate) fn gzip_for_test(raw: &[u8], name: Option<&str>, header_crc: bool) -> Vec<u8> {
    let zlib = renew_png::write::zlib_compress(raw);
    let deflate = &zlib[2..zlib.len() - 4];
    let mut flags = 0;
    if name.is_some() {
        flags |= 0x08;
    }
    if header_crc {
        flags |= 0x02;
    }
    let mut out = vec![0x1F, 0x8B, 8, flags, 0, 0, 0, 0, 0, 255];
    if let Some(n) = name {
        out.extend_from_slice(n.as_bytes());
        out.push(0);
    }
    if header_crc {
        let c = (crc32(&out) & 0xFFFF) as u16;
        out.extend_from_slice(&c.to_le_bytes());
    }
    out.extend_from_slice(deflate);
    out.extend_from_slice(&crc32(raw).to_le_bytes());
    out.extend_from_slice(&u32::try_from(raw.len()).unwrap_or(u32::MAX).to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksums_match_known_values() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        assert_eq!(adler32(&[]), 1);
    }

    #[test]
    fn zlib_and_gzip_round_trip() {
        let raw: Vec<u8> = (0..400u32).flat_map(|i| (i % 7).to_le_bytes()).collect();
        let z = renew_png::write::zlib_compress(&raw);
        assert_eq!(decompress(Method::Zlib, &z, raw.len()), Ok(raw.clone()));
        for (name, hcrc) in [(None, false), (Some("layer.bin"), true)] {
            let g = gzip_for_test(&raw, name, hcrc);
            assert_eq!(decompress(Method::Gzip, &g, raw.len()), Ok(raw.clone()));
        }
    }

    #[test]
    fn every_frame_fault_is_named() {
        let raw = vec![3u8; 64];
        let z = renew_png::write::zlib_compress(&raw);
        let mut bad = z.clone();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        assert!(matches!(
            decompress(Method::Zlib, &bad, 64),
            Err(CompressionFault::Checksum { .. })
        ));
        let mut header = z.clone();
        header[0] = 0x79;
        assert_eq!(
            decompress(Method::Zlib, &header, 64),
            Err(CompressionFault::BadZlibHeader)
        );
        // 0x78 0xBB: check bits valid with the dictionary flag set.
        let mut dict = z.clone();
        dict[0] = 0x78;
        dict[1] = 0xBB;
        assert_eq!(
            decompress(Method::Zlib, &dict, 64),
            Err(CompressionFault::PresetDictionary)
        );
        assert_eq!(
            decompress(Method::Zlib, &z[..4], 64),
            Err(CompressionFault::Truncated)
        );
        assert!(matches!(
            decompress(Method::Zlib, &z, 63),
            Err(CompressionFault::Deflate(InflateError::TooLarge { .. }))
        ));

        let g = gzip_for_test(&raw, Some("n"), true);
        let mut magic = g.clone();
        magic[1] = 0;
        assert_eq!(
            decompress(Method::Gzip, &magic, 64),
            Err(CompressionFault::BadGzipHeader)
        );
        let mut hcrc = g.clone();
        hcrc[10] = b'm';
        assert_eq!(
            decompress(Method::Gzip, &hcrc, 64),
            Err(CompressionFault::HeaderChecksum)
        );
        let n = g.len();
        let mut crc = g.clone();
        crc[n - 8] ^= 1;
        assert!(matches!(
            decompress(Method::Gzip, &crc, 64),
            Err(CompressionFault::Checksum { .. })
        ));
        let mut size = g.clone();
        size[n - 4] ^= 1;
        assert_eq!(
            decompress(Method::Gzip, &size, 64),
            Err(CompressionFault::Size {
                stated: 65,
                decoded: 64
            })
        );
        assert_eq!(
            decompress(Method::Gzip, &g[..12], 64),
            Err(CompressionFault::Truncated)
        );
    }
}
