//! Huffman decoding of Layer III spectral values. The code tables of
//! ISO/IEC 11172-3 table 3-B.7 are turned into binary decoding trees at
//! compile time.

use crate::bits::BitReader;
use crate::tables_data::{
    COUNT1_A, COUNT1_B, TABLE_1, TABLE_2, TABLE_3, TABLE_5, TABLE_6, TABLE_7, TABLE_8, TABLE_9,
    TABLE_10, TABLE_11, TABLE_12, TABLE_13, TABLE_15, TABLE_16, TABLE_24,
};

/// Marks a tree slot as a leaf; the low byte is the decoded value.
const LEAF: u16 = 0x8000;

/// Builds a decoding tree: node `n` has children `tree[n][bit]`, each either
/// `LEAF | value` or the index of another node. The root is node 0, so a
/// slot left at 0 would mark an unused code; every table of the standard is
/// complete (see the tests), so no slot is left at 0. `N` is the number of
/// internal nodes, one less than the number of codes for a complete code;
/// a table that did not fit would fail to compile.
const fn build<const N: usize>(codes: &[(u32, u8, u8)]) -> [[u16; 2]; N] {
    let mut nodes = [[0u16; 2]; N];
    let mut used = 1usize;
    let mut i = 0;
    while i < codes.len() {
        let (code, len, value) = codes[i];
        let mut node = 0usize;
        let mut bit_index = len as u32;
        while bit_index > 1 {
            bit_index -= 1;
            let bit = ((code >> bit_index) & 1) as usize;
            if nodes[node][bit] == 0 {
                nodes[node][bit] = used as u16;
                used += 1;
            }
            node = nodes[node][bit] as usize;
        }
        nodes[node][(code & 1) as usize] = LEAF | value as u16;
        i += 1;
    }
    nodes
}

macro_rules! tree {
    ($name:ident, $codes:ident) => {
        static $name: [[u16; 2]; $codes.len() - 1] = build(&$codes);
    };
}

tree!(TREE_1, TABLE_1);
tree!(TREE_2, TABLE_2);
tree!(TREE_3, TABLE_3);
tree!(TREE_5, TABLE_5);
tree!(TREE_6, TABLE_6);
tree!(TREE_7, TABLE_7);
tree!(TREE_8, TABLE_8);
tree!(TREE_9, TABLE_9);
tree!(TREE_10, TABLE_10);
tree!(TREE_11, TABLE_11);
tree!(TREE_12, TABLE_12);
tree!(TREE_13, TABLE_13);
tree!(TREE_15, TABLE_15);
tree!(TREE_16, TABLE_16);
tree!(TREE_24, TABLE_24);
tree!(TREE_A, COUNT1_A);
tree!(TREE_B, COUNT1_B);

/// What a `table_select` value means for a big-values region.
#[derive(Clone, Copy)]
pub(crate) enum BigTable {
    /// Table 0: every value in the region is zero and no bits are read.
    Zero,
    /// A code table and the number of linbits for escaped values of 15.
    Codes(&'static [[u16; 2]], u32),
    /// Tables 4 and 14 are not defined.
    Forbidden,
}

/// The big-values table for a `table_select` value (0..32).
pub(crate) fn big_table(select: u8) -> BigTable {
    match select {
        0 => BigTable::Zero,
        1 => BigTable::Codes(&TREE_1, 0),
        2 => BigTable::Codes(&TREE_2, 0),
        3 => BigTable::Codes(&TREE_3, 0),
        5 => BigTable::Codes(&TREE_5, 0),
        6 => BigTable::Codes(&TREE_6, 0),
        7 => BigTable::Codes(&TREE_7, 0),
        8 => BigTable::Codes(&TREE_8, 0),
        9 => BigTable::Codes(&TREE_9, 0),
        10 => BigTable::Codes(&TREE_10, 0),
        11 => BigTable::Codes(&TREE_11, 0),
        12 => BigTable::Codes(&TREE_12, 0),
        13 => BigTable::Codes(&TREE_13, 0),
        15 => BigTable::Codes(&TREE_15, 0),
        16 => BigTable::Codes(&TREE_16, 1),
        17 => BigTable::Codes(&TREE_16, 2),
        18 => BigTable::Codes(&TREE_16, 3),
        19 => BigTable::Codes(&TREE_16, 4),
        20 => BigTable::Codes(&TREE_16, 6),
        21 => BigTable::Codes(&TREE_16, 8),
        22 => BigTable::Codes(&TREE_16, 10),
        23 => BigTable::Codes(&TREE_16, 13),
        24 => BigTable::Codes(&TREE_24, 4),
        25 => BigTable::Codes(&TREE_24, 5),
        26 => BigTable::Codes(&TREE_24, 6),
        27 => BigTable::Codes(&TREE_24, 7),
        28 => BigTable::Codes(&TREE_24, 8),
        29 => BigTable::Codes(&TREE_24, 9),
        30 => BigTable::Codes(&TREE_24, 11),
        31 => BigTable::Codes(&TREE_24, 13),
        _ => BigTable::Forbidden,
    }
}

/// The count1 (quadruple) tree: table A or table B.
pub(crate) fn count1_tree(table_b: bool) -> &'static [[u16; 2]] {
    if table_b { &TREE_B } else { &TREE_A }
}

/// Decodes one symbol by walking `tree`. Codes are at most 19 bits, well
/// inside the 57 valid bits one peek provides.
#[inline]
pub(crate) fn decode(reader: &mut BitReader<'_>, tree: &[[u16; 2]]) -> u8 {
    let bits = reader.peek64();
    let mut node = 0usize;
    let mut used = 0usize;
    while used < 32 {
        let bit = ((bits >> (63 - used)) & 1) as usize;
        used += 1;
        let Some(next) = tree.get(node).map(|pair| pair[bit]) else {
            break;
        };
        if next & LEAF != 0 {
            reader.skip(used);
            return (next & 0xFF) as u8;
        }
        node = usize::from(next);
    }
    // Unreachable with the complete tables built above; consume what was
    // examined so a damaged stream still advances.
    reader.skip(used);
    0
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    type Codes = &'static [(u32, u8, u8)];

    pub(crate) const ALL: [(&str, Codes); 17] = [
        ("1", &TABLE_1),
        ("2", &TABLE_2),
        ("3", &TABLE_3),
        ("5", &TABLE_5),
        ("6", &TABLE_6),
        ("7", &TABLE_7),
        ("8", &TABLE_8),
        ("9", &TABLE_9),
        ("10", &TABLE_10),
        ("11", &TABLE_11),
        ("12", &TABLE_12),
        ("13", &TABLE_13),
        ("15", &TABLE_15),
        ("16", &TABLE_16),
        ("24", &TABLE_24),
        ("A", &COUNT1_A),
        ("B", &COUNT1_B),
    ];

    #[test]
    fn every_table_is_prefix_free_and_complete() {
        for (name, codes) in ALL {
            // Kraft sum in units of 2^-19 (the longest code is 19 bits).
            let kraft: u64 = codes.iter().map(|&(_, len, _)| 1u64 << (19 - len)).sum();
            assert_eq!(kraft, 1 << 19, "table {name} is complete");
            for (i, &(a, la, _)) in codes.iter().enumerate() {
                assert!((1..=19).contains(&la), "table {name}: code length {la}");
                assert!(a < (1 << la), "table {name}: code fits its length");
                for &(b, lb, _) in &codes[i + 1..] {
                    let l = la.min(lb);
                    assert_ne!(
                        a >> (la - l),
                        b >> (lb - l),
                        "table {name}: one code is a prefix of another"
                    );
                }
            }
            let mut values: Vec<u8> = codes.iter().map(|c| c.2).collect();
            values.sort_unstable();
            values.dedup();
            assert_eq!(
                values.len(),
                codes.len(),
                "table {name}: every value appears once"
            );
        }
    }

    #[test]
    fn trees_decode_every_code() {
        let trees: [&[[u16; 2]]; 17] = [
            &TREE_1, &TREE_2, &TREE_3, &TREE_5, &TREE_6, &TREE_7, &TREE_8, &TREE_9, &TREE_10,
            &TREE_11, &TREE_12, &TREE_13, &TREE_15, &TREE_16, &TREE_24, &TREE_A, &TREE_B,
        ];
        for ((name, codes), tree) in ALL.iter().zip(trees) {
            for &(code, len, value) in *codes {
                // Place the code at the top of a 4-byte buffer, followed by ones.
                let word = (code << (32 - len)) | ((1u32 << (32 - len)) - 1);
                let bytes = word.to_be_bytes();
                let mut reader = BitReader::new(&bytes);
                assert_eq!(
                    decode(&mut reader, tree),
                    value,
                    "table {name} code {code:b}"
                );
                assert_eq!(reader.position(), usize::from(len), "table {name} length");
            }
        }
    }

    #[test]
    fn table_selection_matches_the_standard() {
        assert!(matches!(big_table(0), BigTable::Zero));
        assert!(matches!(big_table(4), BigTable::Forbidden));
        assert!(matches!(big_table(14), BigTable::Forbidden));
        let linbits = [1, 2, 3, 4, 6, 8, 10, 13, 4, 5, 6, 7, 8, 9, 11, 13];
        for (select, expected) in (16u8..32).zip(linbits) {
            assert!(
                matches!(big_table(select), BigTable::Codes(_, l) if l == expected),
                "linbits of table {select}"
            );
        }
    }
}

#[test]
fn a_shared_prefix_reuses_its_branch_and_broken_paths_still_advance() {
    let table = build::<2>(&[(0, 1, 7), (2, 2, 8), (3, 2, 9)]);
    assert_eq!(table, [[LEAF | 7, 1], [LEAF | 8, LEAF | 9]]);
    let mut bits = BitReader::new(&[0x80]);
    assert_eq!(decode(&mut bits, &table[..1]), 0);
    assert_eq!(bits.position(), 2);
    assert_eq!(decode(&mut bits, &table), 7);
    assert_eq!(bits.position(), 3);
}
