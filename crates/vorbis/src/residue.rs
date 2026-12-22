//! Residues (specification section 8): the fine spectral detail, coded
//! as classified partitions of vector-quantised values.

use crate::bits::BitReader;
use crate::codebook::Codebook;
use crate::error::{Header, VorbisError};

/// One residue configuration of the setup header.
#[derive(Debug, Clone)]
pub(crate) struct Residue {
    kind: u16,
    begin: u32,
    end: u32,
    partition_size: u32,
    classifications: u32,
    classbook: u8,
    /// For each classification, the book of each of the eight passes.
    books: Vec<[Option<u8>; 8]>,
}

/// Working memory for residue decoding, sized once for the stream.
pub(crate) struct ResidueScratch {
    /// Partition classifications, one row per vector.
    classes: Vec<u8>,
    /// The interleaved vector of a type 2 residue.
    interleaved: Vec<f32>,
}

impl ResidueScratch {
    pub(crate) fn new() -> Self {
        Self {
            classes: Vec::new(),
            interleaved: Vec::new(),
        }
    }

    /// Make room for any packet of `residue` with `channels` vectors of
    /// at most `half_block` values.
    pub(crate) fn reserve(&mut self, residue: &Residue, channels: usize, half_block: usize) {
        let (vectors, size) = if residue.kind == 2 {
            (1, half_block * channels)
        } else {
            (channels, half_block)
        };
        let partitions = size / residue.partition_size as usize;
        let classes = vectors * partitions;
        if self.classes.len() < classes {
            self.classes.resize(classes, 0);
        }
        if residue.kind == 2 && self.interleaved.len() < size {
            self.interleaved.resize(size, 0.0);
        }
    }
}

fn bad(residue: u8, reason: &'static str) -> VorbisError {
    VorbisError::InvalidResidue { residue, reason }
}

const TRUNCATED: VorbisError = VorbisError::HeaderTruncated {
    header: Header::Setup,
};

impl Residue {
    /// Read one residue configuration.
    pub(crate) fn read(
        reader: &mut BitReader<'_>,
        index: u8,
        books: &[Codebook],
    ) -> Result<Self, VorbisError> {
        let kind = reader.read(16).ok_or(TRUNCATED)? as u16;
        if kind > 2 {
            return Err(bad(index, "a residue type above 2 is reserved"));
        }
        let begin = reader.read(24).ok_or(TRUNCATED)?;
        let end = reader.read(24).ok_or(TRUNCATED)?;
        let partition_size = reader.read(24).ok_or(TRUNCATED)? + 1;
        let classifications = reader.read(6).ok_or(TRUNCATED)? + 1;
        let classbook = reader.read(8).ok_or(TRUNCATED)? as u8;
        let Some(class_book) = books.get(usize::from(classbook)) else {
            return Err(bad(
                index,
                "the classification book is beyond the last codebook",
            ));
        };
        if class_book.dimensions == 0 {
            return Err(bad(index, "the classification book has no dimensions"));
        }
        // classifications ^ dimensions must not exceed the entries.
        let mut words: u64 = 1;
        for _ in 0..class_book.dimensions {
            words = words.saturating_mul(u64::from(classifications));
            if words > u64::from(class_book.entries) {
                return Err(bad(
                    index,
                    "the classification book cannot code every classification",
                ));
            }
        }
        let mut cascade = Vec::with_capacity(classifications as usize);
        for _ in 0..classifications {
            let low = reader.read(3).ok_or(TRUNCATED)?;
            let high = if reader.flag().ok_or(TRUNCATED)? {
                reader.read(5).ok_or(TRUNCATED)?
            } else {
                0
            };
            cascade.push(high * 8 + low);
        }
        let mut list = Vec::with_capacity(classifications as usize);
        for bits in cascade {
            let mut passes = [None; 8];
            for (pass, slot) in passes.iter_mut().enumerate() {
                if bits & (1 << pass) == 0 {
                    continue;
                }
                let book = reader.read(8).ok_or(TRUNCATED)? as u8;
                match books.get(usize::from(book)) {
                    None => return Err(bad(index, "a residue book beyond the last codebook")),
                    Some(b) if !b.has_lookup() => {
                        return Err(bad(index, "a residue book has no vector lookup"));
                    }
                    Some(_) => *slot = Some(book),
                }
            }
            list.push(passes);
        }
        Ok(Self {
            kind,
            begin,
            end,
            partition_size,
            classifications,
            classbook,
            books: list,
        })
    }

    /// Decode this residue for the channels of one submap into the first
    /// `n` values of their spectra. Channel `c`'s spectrum starts at
    /// `c * stride` in `spectra`; `skip[c]` marks a channel whose floor
    /// is unused. Every listed spectrum is zeroed first; end-of-packet
    /// leaves what was decoded up to that point (section 8.6.2).
    pub(crate) fn decode(
        &self,
        reader: &mut BitReader<'_>,
        books: &[Codebook],
        spectra: &mut [f32],
        stride: usize,
        channels: &[u8],
        skip: &[bool],
        n: usize,
        scratch: &mut ResidueScratch,
    ) {
        for &c in channels {
            let start = usize::from(c) * stride;
            if let Some(spectrum) = spectra.get_mut(start..start + n) {
                spectrum.fill(0.0);
            }
        }
        let Some(classbook) = books.get(usize::from(self.classbook)) else {
            return;
        };
        if self.kind == 2 {
            if channels
                .iter()
                .all(|&c| skip.get(usize::from(c)) != Some(&false))
            {
                return;
            }
            let ch = channels.len();
            let size = n * ch;
            let Some(vector) = scratch.interleaved.get_mut(..size) else {
                return;
            };
            vector.fill(0.0);
            self.decode_partitions(
                reader,
                books,
                classbook,
                vector,
                &[0],
                &[false],
                size,
                &mut scratch.classes,
            );
            for (j, &c) in channels.iter().enumerate() {
                let start = usize::from(c) * stride;
                let Some(spectrum) = spectra.get_mut(start..start + n) else {
                    continue;
                };
                for (i, value) in spectrum.iter_mut().enumerate() {
                    *value = vector[i * ch + j];
                }
            }
            return;
        }
        // Types 0 and 1 decode each channel as its own vector.
        let mut offsets = [0_usize; 256];
        let mut flags = [true; 256];
        for (j, &c) in channels.iter().enumerate().take(256) {
            offsets[j] = usize::from(c) * stride;
            flags[j] = skip.get(usize::from(c)) != Some(&false);
        }
        let count = channels.len().min(256);
        self.decode_partitions(
            reader,
            books,
            classbook,
            spectra,
            &offsets[..count],
            &flags[..count],
            n,
            &mut scratch.classes,
        );
    }

    /// The decode loop shared by all three types (section 8.6.2), over
    /// vectors of `size` values starting at `offsets` in `data`.
    fn decode_partitions(
        &self,
        reader: &mut BitReader<'_>,
        books: &[Codebook],
        classbook: &Codebook,
        data: &mut [f32],
        offsets: &[usize],
        skip: &[bool],
        size: usize,
        classes: &mut [u8],
    ) {
        let begin = (self.begin as usize).min(size);
        let end = (self.end as usize).min(size);
        let psize = self.partition_size as usize;
        let partitions = end.saturating_sub(begin) / psize;
        if partitions == 0 {
            return;
        }
        let per_word = classbook.dimensions;
        // Classifications a codeword carries past the last partition are
        // read but never used, so a row holds one per partition.
        let stride = partitions;
        if classes.len() < stride * offsets.len() {
            return;
        }
        for pass in 0..8 {
            let mut partition = 0;
            while partition < partitions {
                if pass == 0 {
                    for (j, &skipped) in skip.iter().enumerate() {
                        if skipped {
                            continue;
                        }
                        let Some(word) = classbook.decode_scalar(reader) else {
                            return;
                        };
                        let row = &mut classes[j * stride..(j + 1) * stride];
                        expand_classword(
                            word,
                            self.classifications,
                            per_word,
                            &mut row[partition..],
                        );
                    }
                }
                for _ in 0..per_word {
                    if partition >= partitions {
                        break;
                    }
                    for (j, &base) in offsets.iter().enumerate() {
                        if skip[j] {
                            continue;
                        }
                        let class = usize::from(classes[j * stride + partition]);
                        let Some(book) = self.books.get(class).and_then(|b| b[pass]) else {
                            continue;
                        };
                        let Some(book) = books.get(usize::from(book)) else {
                            return;
                        };
                        let offset = base + begin + partition * psize;
                        let Some(target) = data.get_mut(offset..offset + psize) else {
                            return;
                        };
                        let ok = if self.kind == 0 {
                            decode_interleaved(reader, book, target)
                        } else {
                            decode_sequential(reader, book, target)
                        };
                        if !ok {
                            return;
                        }
                    }
                    partition += 1;
                }
            }
        }
    }
}

/// Spread a classification codeword over the partitions it covers: the
/// first of `per_word` partitions takes the most significant base
/// `classifications` digit. Only the digits for partitions in `row` are
/// computed, so a codebook of many dimensions costs no more than the
/// partitions left.
fn expand_classword(word: u32, classifications: u32, per_word: usize, row: &mut [u8]) {
    let count = per_word.min(row.len());
    if classifications <= 1 {
        row[..count].fill(0);
        return;
    }
    for (i, slot) in row[..count].iter_mut().enumerate() {
        // Digit `i` from the top is `word / classifications^(per_word-1-i)`
        // modulo `classifications`; a power past the word is zero.
        let power = u32::try_from(per_word - 1 - i)
            .ok()
            .and_then(|exponent| u64::from(classifications).checked_pow(exponent));
        *slot = match power {
            Some(power) if power <= u64::from(word) => {
                ((u64::from(word) / power) % u64::from(classifications)) as u8
            }
            _ => 0,
        };
    }
}

/// Residue type 0 partition decode (section 8.6.3).
fn decode_interleaved(reader: &mut BitReader<'_>, book: &Codebook, target: &mut [f32]) -> bool {
    let dims = book.dimensions;
    let step = target.len() / dims;
    for i in 0..step {
        // `step * dims` fits the partition, so every value has a place.
        let ok = book.decode_vector(reader, dims, |j, value| {
            if let Some(slot) = target.get_mut(i + j * step) {
                *slot += value;
            }
        });
        if !ok {
            return false;
        }
    }
    true
}

/// Residue type 1 (and 2) partition decode (section 8.6.4); values past
/// the partition from a book whose dimension does not divide it are
/// dropped.
fn decode_sequential(reader: &mut BitReader<'_>, book: &Codebook, target: &mut [f32]) -> bool {
    let mut i = 0;
    while i < target.len() {
        let ok = book.decode_vector(reader, target.len() - i, |j, value| {
            if let Some(slot) = target.get_mut(i + j) {
                *slot += value;
            }
        });
        if !ok {
            return false;
        }
        i += book.dimensions.max(1);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codebook::{Budget, MAX_EXPANDED_VALUES, MAX_TABLE_VALUES};
    use crate::testutil::BitWriter;

    /// A four-dimensional book of two entries (codewords `0` and `1`)
    /// whose vectors are [0, 1, 2, 3] and [4, 5, 6, 7].
    fn book() -> Codebook {
        let mut w = BitWriter::new();
        w.write(0x56_4342, 24);
        w.write(4, 16);
        w.write(2, 24);
        w.write(0, 1);
        w.write(0, 1);
        w.write(0, 5);
        w.write(0, 5);
        w.write(2, 4); // explicit values
        w.write(0, 32); // minimum 0
        w.write((788 << 21) | 1, 32); // delta 1
        w.write(2, 4); // three bits per value
        w.write(0, 1);
        for value in 0..8 {
            w.write(value, 3);
        }
        let mut budget = Budget {
            entries: 1 << 20,
            values: MAX_EXPANDED_VALUES,
            tables: MAX_TABLE_VALUES,
        };
        Codebook::read(&mut BitReader::new(&w.bytes), 0, &mut budget).unwrap()
    }

    #[test]
    fn residue_0_interleaves_and_residue_1_does_not() {
        // The example of section 8.3: a partition of eight read with a
        // four-dimensional book is [0 2 4 6], [1 3 5 7] in type 0.
        let book = book();
        let mut stream = BitWriter::new();
        stream.write(0, 1);
        stream.write(1, 1);
        let mut target = [0.0_f32; 8];
        assert!(decode_interleaved(
            &mut BitReader::new(&stream.bytes),
            &book,
            &mut target
        ));
        assert_eq!(target, [0.0, 4.0, 1.0, 5.0, 2.0, 6.0, 3.0, 7.0]);
        let mut target = [0.0_f32; 8];
        assert!(decode_sequential(
            &mut BitReader::new(&stream.bytes),
            &book,
            &mut target
        ));
        assert_eq!(target, [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]);
        // Values accumulate across passes, and end-of-packet stops cleanly.
        assert!(decode_sequential(
            &mut BitReader::new(&stream.bytes),
            &book,
            &mut target
        ));
        assert_eq!(target[7], 14.0);
        assert!(!decode_sequential(
            &mut BitReader::new(&[]),
            &book,
            &mut target
        ));
    }

    #[test]
    fn the_high_digits_of_a_classification_word_describe_the_first_partitions() {
        // 0212 in base 3. Only three of the four partitions fit this row.
        let mut row = [9; 3];
        expand_classword(23, 3, 4, &mut row);
        assert_eq!(row, [0, 2, 1]);
    }

    fn configuration(
        kind: u32,
        class_count: u32,
        books: &[Codebook],
    ) -> Result<Residue, VorbisError> {
        let mut w = BitWriter::new();
        w.write(kind, 16);
        w.write(0, 24);
        w.write(8, 24);
        w.write(7, 24);
        w.write(class_count - 1, 6);
        w.write(0, 8);
        w.write(1, 4); // classifier 0 uses book 1 on pass 0
        w.write(1, 8);
        Residue::read(&mut BitReader::new(&w.bytes), 3, books)
    }

    #[test]
    fn reserved_types_and_unsuitable_class_or_vector_books_are_refused() {
        let mut w = BitWriter::new();
        w.write(0x56_4342, 24);
        w.write(1, 16);
        w.write(1, 24);
        w.write(0, 7);
        w.write(0, 4);
        let scalar = Codebook::read(
            &mut BitReader::new(&w.bytes),
            0,
            &mut Budget {
                entries: 1,
                values: 0,
                tables: 0,
            },
        )
        .unwrap();
        let mut books = [book(), scalar];
        let invalid = |books: &[Codebook], kind, n, reason: &str| {
            let error = configuration(kind, n, books).unwrap_err();
            assert!(
                matches!(error,VorbisError::InvalidResidue{residue:3,reason:msg} if msg.contains(reason)),
                "{error}"
            );
        };
        invalid(&books, 3, 1, "reserved");
        invalid(&books, 0, 1, "no vector lookup");
        invalid(&books, 1, 2, "cannot code every classification");
        books[0].dimensions = 0;
        invalid(&books, 2, 1, "no dimensions");
    }

    #[test]
    fn incomplete_packets_contribute_only_the_complete_residue_vectors() {
        let books = [book(), book()];
        let config = configuration(0, 1, &books).unwrap();
        let mut scratch = ResidueScratch::new();
        scratch.reserve(&config, 1, 8);
        let mut result = [9.0; 8];
        let mut bits = BitReader::new(&[0x80]);
        assert!(bits.consume(6));
        config.decode(
            &mut bits,
            &books,
            &mut result,
            8,
            &[0],
            &[false],
            8,
            &mut scratch,
        );
        assert_eq!(result, [4., 0., 5., 0., 6., 0., 7., 0.]);
    }

    #[test]
    fn missing_work_buffers_or_books_do_not_leak_a_previous_spectrum() {
        let books = [book(), book()];
        for kind in [0, 2] {
            let config = configuration(kind, 1, &books).unwrap();
            let mut scratch = ResidueScratch::new();
            let mut data = [9.; 8];
            config.decode(
                &mut BitReader::new(&[0]),
                &books,
                &mut data,
                8,
                &[0],
                &[false],
                8,
                &mut scratch,
            );
            assert_eq!(data, [0.; 8]);
            scratch.reserve(&config, 2, 8);
            scratch.reserve(&config, 1, 4); // A later short block must not shrink the workspace.
            for n in 0..=2 {
                data.fill(9.);
                // Only the first channel has a destination. With all books,
                // its first partition is still readable.
                config.decode(
                    &mut BitReader::new(&[0]),
                    &books[..n],
                    &mut data,
                    8,
                    &[0, 1],
                    &[false, false],
                    8,
                    &mut scratch,
                );
                let want = match (kind, n) {
                    (0, 2) => [0., 0., 1., 1., 2., 2., 3., 3.],
                    (2, 2) => [0., 2., 0., 2., 0., 0., 0., 0.],
                    _ => [0.; 8],
                };
                assert_eq!(data, want);
            }
        }
    }
}
