//! Tabulated data of ISO/IEC 11172-3 Annex B and ISO/IEC 13818-3 Annex B
//! that is not defined by a formula: scale-factor band boundaries, the
//! preemphasis table, scale-factor length tables and the aliasing-reduction
//! coefficients c_i.

/// Boundaries of the 22 long-block scale-factor bands, per sampling
/// frequency (order of `FrameHeader::rate_table_index`). Band `b` covers
/// lines `LONG[r][b]..LONG[r][b + 1]`; band 21 has no transmitted scale factor.
pub(crate) const SFB_LONG: [[u16; 23]; 9] = [
    // 44.1 kHz
    [
        0, 4, 8, 12, 16, 20, 24, 30, 36, 44, 52, 62, 74, 90, 110, 134, 162, 196, 238, 288, 342,
        418, 576,
    ],
    // 48 kHz
    [
        0, 4, 8, 12, 16, 20, 24, 30, 36, 42, 50, 60, 72, 88, 106, 128, 156, 190, 230, 276, 330,
        384, 576,
    ],
    // 32 kHz
    [
        0, 4, 8, 12, 16, 20, 24, 30, 36, 44, 54, 66, 82, 102, 126, 156, 194, 240, 296, 364, 448,
        550, 576,
    ],
    // 22.05 kHz
    [
        0, 6, 12, 18, 24, 30, 36, 44, 54, 66, 80, 96, 116, 140, 168, 200, 238, 284, 336, 396, 464,
        522, 576,
    ],
    // 24 kHz
    [
        0, 6, 12, 18, 24, 30, 36, 44, 54, 66, 80, 96, 114, 136, 162, 194, 232, 278, 332, 394, 464,
        540, 576,
    ],
    // 16 kHz
    [
        0, 6, 12, 18, 24, 30, 36, 44, 54, 66, 80, 96, 116, 140, 168, 200, 238, 284, 336, 396, 464,
        522, 576,
    ],
    // 11.025 kHz
    [
        0, 6, 12, 18, 24, 30, 36, 44, 54, 66, 80, 96, 116, 140, 168, 200, 238, 284, 336, 396, 464,
        522, 576,
    ],
    // 12 kHz
    [
        0, 6, 12, 18, 24, 30, 36, 44, 54, 66, 80, 96, 116, 140, 168, 200, 238, 284, 336, 396, 464,
        522, 576,
    ],
    // 8 kHz
    [
        0, 12, 24, 36, 48, 60, 72, 88, 108, 132, 160, 192, 232, 280, 336, 400, 476, 566, 568, 570,
        572, 574, 576,
    ],
];

/// Boundaries of the 13 short-block scale-factor bands within one window
/// (192 lines), per sampling frequency. Band 12 has no transmitted scale factor.
pub(crate) const SFB_SHORT: [[u16; 14]; 9] = [
    // 44.1 kHz
    [0, 4, 8, 12, 16, 22, 30, 40, 52, 66, 84, 106, 136, 192],
    // 48 kHz
    [0, 4, 8, 12, 16, 22, 28, 38, 50, 64, 80, 100, 126, 192],
    // 32 kHz
    [0, 4, 8, 12, 16, 22, 30, 42, 58, 78, 104, 138, 180, 192],
    // 22.05 kHz
    [0, 4, 8, 12, 18, 24, 32, 42, 56, 74, 100, 132, 174, 192],
    // 24 kHz
    [0, 4, 8, 12, 18, 26, 36, 48, 62, 80, 104, 136, 180, 192],
    // 16 kHz
    [0, 4, 8, 12, 18, 26, 36, 48, 62, 80, 104, 134, 174, 192],
    // 11.025 kHz
    [0, 4, 8, 12, 18, 26, 36, 48, 62, 80, 104, 134, 174, 192],
    // 12 kHz
    [0, 4, 8, 12, 18, 26, 36, 48, 62, 80, 104, 134, 174, 192],
    // 8 kHz
    [0, 8, 16, 24, 36, 52, 72, 96, 124, 160, 162, 164, 166, 192],
];

/// Preemphasis added to long-block scale factors when `preflag` is set.
pub(crate) const PRETAB: [u8; 22] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 3, 2, 0,
];

/// MPEG-1 `scalefac_compress` to `(slen1, slen2)`.
pub(crate) const SLEN: [(u8, u8); 16] = [
    (0, 0),
    (0, 1),
    (0, 2),
    (0, 3),
    (3, 0),
    (1, 1),
    (1, 2),
    (1, 3),
    (2, 1),
    (2, 2),
    (2, 3),
    (3, 1),
    (3, 2),
    (3, 3),
    (4, 2),
    (4, 3),
];

/// ISO/IEC 13818-3: scale factors per partition, indexed by the
/// `scalefac_compress` range (0..3 normal, 3..6 intensity-stereo right
/// channel), then block kind (long, short, mixed). Short and mixed counts
/// are in short-window units (three per band).
pub(crate) const NR_OF_SFB: [[[u8; 4]; 3]; 6] = [
    [[6, 5, 5, 5], [9, 9, 9, 9], [6, 9, 9, 9]],
    [[6, 5, 7, 3], [9, 9, 12, 6], [6, 9, 12, 6]],
    [[11, 10, 0, 0], [18, 18, 0, 0], [15, 18, 0, 0]],
    [[7, 7, 7, 0], [12, 12, 12, 0], [6, 15, 12, 0]],
    [[6, 6, 6, 3], [12, 9, 9, 6], [6, 12, 9, 6]],
    [[8, 8, 5, 0], [15, 12, 9, 0], [6, 18, 9, 0]],
];

/// Aliasing-reduction coefficients c_i (table 3-B.9). The butterfly
/// coefficients cs_i and ca_i are computed from these.
pub(crate) const ALIAS_C: [f64; 8] = [
    -0.6, -0.535, -0.33, -0.185, -0.095, -0.041, -0.0142, -0.0037,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn band_tables_are_increasing_and_complete() {
        for (r, long) in SFB_LONG.iter().enumerate() {
            assert!(
                long.windows(2).all(|w| w[0] < w[1]),
                "long table {r} increases"
            );
            assert_eq!(long[22], 576);
        }
        for (r, short) in SFB_SHORT.iter().enumerate() {
            assert!(
                short.windows(2).all(|w| w[0] < w[1]),
                "short table {r} increases"
            );
            assert_eq!(short[13], 192);
        }
    }

    #[test]
    fn lsf_partitions_cover_every_band() {
        for (i, kinds) in NR_OF_SFB.iter().enumerate() {
            let sum = |k: usize| kinds[k].iter().map(|&n| u32::from(n)).sum::<u32>();
            assert_eq!(sum(0), 21, "long, table {i}");
            assert_eq!(sum(1), 36, "short, table {i}");
            assert_eq!(sum(2), 33, "mixed, table {i}: 6 long + 9 short bands x 3");
        }
    }

    /// FNV-1a over every Huffman code, the synthesis window and the band
    /// tables. The data was checked against the ISO compliance streams;
    /// this pins it, so an edited entry anywhere is caught without them.
    #[test]
    fn the_standard_tables_are_pinned_by_digest() {
        use crate::tables_data::{
            COUNT1_A, COUNT1_B, SYNTH_WINDOW, TABLE_1, TABLE_2, TABLE_3, TABLE_5, TABLE_6, TABLE_7,
            TABLE_8, TABLE_9, TABLE_10, TABLE_11, TABLE_12, TABLE_13, TABLE_15, TABLE_16, TABLE_24,
        };
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        let mut eat = |bytes: &[u8]| {
            for &b in bytes {
                hash = (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
            }
        };
        let codes: [&[(u32, u8, u8)]; 17] = [
            &TABLE_1, &TABLE_2, &TABLE_3, &TABLE_5, &TABLE_6, &TABLE_7, &TABLE_8, &TABLE_9,
            &TABLE_10, &TABLE_11, &TABLE_12, &TABLE_13, &TABLE_15, &TABLE_16, &TABLE_24, &COUNT1_A,
            &COUNT1_B,
        ];
        for table in codes {
            for &(code, len, value) in table {
                eat(&code.to_le_bytes());
                eat(&[len, value]);
            }
        }
        for value in SYNTH_WINDOW {
            eat(&value.to_bits().to_le_bytes());
        }
        for row in SFB_LONG {
            for edge in row {
                eat(&edge.to_le_bytes());
            }
        }
        for row in SFB_SHORT {
            for edge in row {
                eat(&edge.to_le_bytes());
            }
        }
        eat(&PRETAB);
        assert_eq!(hash, 0x0f98_1204_e5cc_53cb, "table digest {hash:#018x}");
    }
}
