//! Behaviour of the public decoder over files assembled in code: colour
//! models, subsampling, restart recovery, strict mode, and every way a
//! header or a scan can be wrong.

use crate::build::{Image, Sink, flat, flat_tables, level, segment};
use crate::{
    Coding, DensityUnit, Error, Layout, Limits, Options, SourceColor, decode, decode_with,
    read_info,
};

/// An Adobe APP14 segment naming `transform`.
fn adobe(transform: u8) -> Vec<u8> {
    let mut body = b"Adobe".to_vec();
    body.extend_from_slice(&[0, 100, 0, 0, 0, 0, transform]);
    segment(0xEE, &body)
}

/// A JFIF APP0 segment with a density.
fn jfif(units: u8, x: u16, y: u16) -> Vec<u8> {
    let mut body = b"JFIF\0".to_vec();
    body.extend_from_slice(&[1, 1, units]);
    body.extend_from_slice(&x.to_be_bytes());
    body.extend_from_slice(&y.to_be_bytes());
    body.extend_from_slice(&[0, 0]);
    segment(0xE0, &body)
}

/// A file of one 8x8 block per component, each a flat `levels[component]`.
fn flat_file(image: &Image, levels: &[i32]) -> Vec<u8> {
    image.file(&|component, _, _| flat(level(levels[component])))
}

fn pixel(bytes: &[u8], width: usize, x: usize, y: usize, channels: usize) -> Vec<u8> {
    let at = (y * width + x) * channels;
    bytes[at..at + channels].to_vec()
}

#[test]
fn rgb_is_recognised_by_the_adobe_marker_and_by_component_names() {
    let mut image = Image::colour(8, 8);
    image.before = vec![adobe(0)];
    let decoded = decode(&flat_file(&image, &[10, 200, 90])).expect("decodes");
    assert_eq!(decoded.info.color, SourceColor::Rgb);
    assert_eq!(decoded.layout, Layout::Rgb8);
    assert_eq!(pixel(&decoded.pixels, 8, 3, 3, 3), [10, 200, 90]);

    // Components named R, G and B with no JFIF marker are RGB as well...
    let mut named = Image::colour(8, 8);
    for (comp, name) in named.comps.iter_mut().zip(*b"RGB") {
        comp.id = name;
    }
    let decoded = decode(&flat_file(&named, &[10, 200, 90])).expect("decodes");
    assert_eq!(decoded.info.color, SourceColor::Rgb);
    assert_eq!(pixel(&decoded.pixels, 8, 0, 0, 3), [10, 200, 90]);

    // ...but a JFIF marker says the file is YCbCr whatever the names are.
    named.before = vec![jfif(1, 72, 72)];
    let decoded = decode(&flat_file(&named, &[100, 128, 128])).expect("decodes");
    assert_eq!(decoded.info.color, SourceColor::YCbCr);
    assert_eq!(pixel(&decoded.pixels, 8, 0, 0, 3), [100, 100, 100]);
}

#[test]
fn ycbcr_colour_follows_the_jfif_equations() {
    let image = Image::colour(8, 8);
    // Pure red in full-range BT.601 is (76, 85, 255).
    let decoded = decode(&flat_file(&image, &[76, 85, 255])).expect("decodes");
    assert_eq!(decoded.info.color, SourceColor::YCbCr);
    let red = pixel(&decoded.pixels, 8, 4, 4, 3);
    assert!(red[0] >= 254 && red[1] <= 1 && red[2] <= 1, "{red:?}");
}

#[test]
fn four_components_are_ink_or_inverted_ink_by_the_adobe_marker() {
    let mut image = Image::new(8, 8, &[(1, 1); 4]);
    // Adobe files store inverted inks: the stored value is how much light
    // gets through, and black scales the other three.
    image.before = vec![adobe(0)];
    let decoded = decode(&flat_file(&image, &[200, 100, 50, 128])).expect("decodes");
    assert_eq!(decoded.info.color, SourceColor::Cmyk);
    assert_eq!(pixel(&decoded.pixels, 8, 2, 2, 3), [100, 50, 25]);

    // Without the marker the stored values are inks, and are inverted.
    image.before.clear();
    let decoded = decode(&flat_file(&image, &[55, 155, 205, 127])).expect("decodes");
    assert_eq!(decoded.info.color, SourceColor::Cmyk);
    assert_eq!(pixel(&decoded.pixels, 8, 2, 2, 3), [100, 50, 25]);

    // YCCK is YCbCr with the ink channel on top.
    image.before = vec![adobe(2)];
    let decoded = decode(&flat_file(&image, &[128, 128, 128, 255])).expect("decodes");
    assert_eq!(decoded.info.color, SourceColor::Ycck);
    assert_eq!(pixel(&decoded.pixels, 8, 0, 0, 3), [127, 127, 127]);
    let decoded = decode(&flat_file(&image, &[128, 128, 128, 128])).expect("decodes");
    assert_eq!(pixel(&decoded.pixels, 8, 0, 0, 3), [64, 64, 64]);
}

#[test]
fn twelve_bit_rgb_spans_the_sixteen_bit_range() {
    let mut image = Image::colour(8, 8);
    image.marker = 0xC1;
    image.precision = 12;
    image.before = vec![adobe(0)];
    let level12 = |sample: i32| (sample - 2048) * 8;
    let bytes = image.file(&|component, _, _| flat(level12([0, 2048, 4095][component])));
    let decoded = decode(&bytes).expect("decodes");
    assert_eq!(decoded.layout, Layout::Rgb16);
    assert_eq!(decoded.info.coding, Coding::ExtendedSequential);
    let sample = |at: usize| u16::from_le_bytes([decoded.pixels[at], decoded.pixels[at + 1]]);
    assert_eq!((sample(0), sample(2), sample(4)), (0, 0x8008, 0xFFFF));
}

#[test]
fn chroma_halved_only_vertically_blends_between_its_rows() {
    // Luma 1x2, chroma 1x1: the chroma planes are 8 wide and 16 tall for a
    // 32-row picture, and each output row blends two chroma rows.
    let image = Image::new(8, 32, &[(1, 2), (1, 1), (1, 1)]);
    let bytes = image.file(&|component, _, row| match component {
        1 => flat(level(if row == 0 { 60 } else { 200 })),
        _ => flat(0),
    });
    let decoded = decode(&bytes).expect("decodes");
    let blue: Vec<u8> = (0..32)
        .map(|y| pixel(&decoded.pixels, 8, 0, y, 3)[2])
        .collect();
    assert!(blue.windows(2).all(|pair| pair[0] <= pair[1]), "{blue:?}");
    assert!(blue[0] < blue[31], "{blue:?}");
    for y in 0..32 {
        let row = &decoded.pixels[y * 24..(y + 1) * 24];
        assert!(
            row.chunks(3).all(|p| p == &row[..3]),
            "row {y} is not uniform"
        );
    }
}

/// A 32x8 grey frame of four MCUs with a restart marker after each, whose
/// MCU `n` is the flat level `50 * (n + 1)`, as the split-up entropy data.
fn restart_file() -> (Image, Vec<Vec<u8>>) {
    let mut image = Image::grey(32, 8);
    image.restart = 1;
    let data = image.scan_data(&|_, column, _| flat(level(50 * (column as i32 + 1))));
    // Split on the restart markers.
    let mut parts = vec![Vec::new()];
    let mut at = 0;
    while at < data.len() {
        if data[at] == 0xFF && (0xD0..=0xD7).contains(&data[at + 1]) {
            parts.push(Vec::new());
            at += 2;
        } else {
            parts.last_mut().expect("a part").push(data[at]);
            at += 1;
        }
    }
    (image, parts)
}

/// The file made of `parts` separated by the given restart markers.
fn restart_assembled(image: &Image, parts: &[&[u8]], markers: &[u8]) -> Vec<u8> {
    let mut out = image.head();
    out.extend_from_slice(&image.sos(0, 63, 0));
    for (index, part) in parts.iter().enumerate() {
        out.extend_from_slice(part);
        if let Some(marker) = markers.get(index) {
            out.extend_from_slice(&[0xFF, *marker]);
        }
    }
    out
}

fn strip(decoded: &crate::Decoded, mcu: usize) -> u8 {
    decoded.pixels[mcu * 8 + 3]
}

#[test]
fn restart_markers_let_decoding_resume_after_damage() {
    let (image, p) = restart_file();
    assert_eq!(p.len(), 4);
    let mut whole = restart_assembled(&image, &[&p[0], &p[1], &p[2], &p[3]], &[0xD0, 0xD1, 0xD2]);
    whole.extend_from_slice(&[0xFF, 0xD9]);
    let clean = decode(&whole).expect("decodes");
    assert!(!clean.damaged && !clean.truncated);
    assert_eq!(
        (0..4).map(|n| strip(&clean, n)).collect::<Vec<_>>(),
        [50, 100, 150, 200]
    );
    assert_eq!(clean.info.restart_interval, 1);

    // A code that names nothing in the second interval costs that interval
    // and no more.
    let mut hole = Sink::default();
    hole.nothing();
    hole.align();
    let mut file = restart_assembled(
        &image,
        &[&p[0], &hole.bytes, &p[2], &p[3]],
        &[0xD0, 0xD1, 0xD2],
    );
    file.extend_from_slice(&[0xFF, 0xD9]);
    let damaged = decode(&file).expect("decodes");
    assert!(damaged.damaged && !damaged.truncated);
    assert_eq!(
        (0..4).map(|n| strip(&damaged, n)).collect::<Vec<_>>(),
        [50, 128, 150, 200]
    );
    assert_eq!(
        decode_with(
            &file,
            &Options {
                strict: true,
                ..Options::default()
            }
        ),
        Err(Error::Damaged {
            at: image.head().len() + 2
        })
    );

    // An interval that vanished along with its marker is noticed from the
    // numbering of the marker that follows.
    let mut file = restart_assembled(&image, &[&p[0], &p[2], &p[3]], &[0xD0, 0xD2]);
    file.extend_from_slice(&[0xFF, 0xD9]);
    let skipped = decode(&file).expect("decodes");
    assert!(skipped.damaged);
    assert_eq!(strip(&skipped, 0), 50);
    assert_eq!(
        strip(&skipped, 2),
        128,
        "the interval after the gap is lost"
    );
    assert_eq!(strip(&skipped, 3), 200);

    // A marker whose number says the rest of the picture is gone ends it.
    let mut file = restart_assembled(&image, &[&p[0], &p[3]], &[0xD3]);
    file.extend_from_slice(&[0xFF, 0xD9]);
    let gone = decode(&file).expect("decodes");
    assert!(gone.damaged);
    assert_eq!(strip(&gone, 0), 50);
    assert_eq!(strip(&gone, 3), 128);
}

#[test]
fn an_interval_boundary_without_a_restart_marker_is_damage_or_truncation() {
    let (image, p) = restart_file();
    // The file simply ends where the first marker should be.
    let cut = restart_assembled(&image, &[&p[0]], &[]);
    let decoded = decode(&cut).expect("decodes");
    assert!(decoded.truncated && !decoded.damaged);
    assert_eq!(strip(&decoded, 0), 50);
    assert_eq!(strip(&decoded, 1), 128);
    assert_eq!(
        decode_with(
            &cut,
            &Options {
                strict: true,
                ..Options::default()
            }
        ),
        Err(Error::Truncated { at: cut.len() })
    );

    // A marker that is not a restart marker is where decoding stops.
    let mut other = restart_assembled(&image, &[&p[0]], &[0xD8]);
    other.extend_from_slice(&[0xFF, 0xD9]);
    let decoded = decode(&other).expect("decodes");
    assert!(decoded.damaged && !decoded.truncated);
    assert_eq!(strip(&decoded, 1), 128);

    // Cut short in the middle of the second interval.
    let half = &p[1][..p[1].len() / 2];
    let cut = restart_assembled(&image, &[&p[0], half], &[0xD0]);
    let decoded = decode(&cut).expect("decodes");
    assert!(decoded.truncated);
    assert_eq!(strip(&decoded, 0), 50);

    // Damage in the last interval with nothing after it.
    let mut hole = Sink::default();
    hole.nothing();
    let cut = restart_assembled(
        &image,
        &[&p[0], &p[1], &p[2], &hole.bytes],
        &[0xD0, 0xD1, 0xD2],
    );
    let decoded = decode(&cut).expect("decodes");
    assert!(decoded.damaged || decoded.truncated);
    assert_eq!(strip(&decoded, 2), 150);
}

#[test]
fn fill_bytes_before_a_marker_are_skipped() {
    let image = Image::grey(8, 8);
    let mut bytes = image.head();
    bytes.extend_from_slice(&image.sos(0, 63, 0));
    bytes.extend_from_slice(&image.scan_data(&|_, _, _| flat(level(77))));
    bytes.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xD9]);
    let decoded = decode(&bytes).expect("decodes");
    assert!(!decoded.truncated && !decoded.damaged);
    assert_eq!(decoded.pixels[0], 77);
}

#[test]
fn stray_markers_between_segments_are_passed_over() {
    let image = Image::grey(8, 8);
    let mut with_strays = vec![0xFF, 0xD8, 0xFF, 0xD8, 0xFF, 0xD3, 0xFF, 0x01];
    with_strays.extend_from_slice(&image.file(&|_, _, _| flat(level(90)))[2..]);
    let decoded = decode(&with_strays).expect("decodes");
    assert_eq!(decoded.pixels[0], 90);
}

/// The parts of a valid 8x8 grey progressive file, so a test can swap one.
fn progressive_parts() -> (Image, Vec<u8>) {
    let mut image = Image::grey(8, 8);
    image.marker = 0xC2;
    let mut head = image.head();
    head.extend_from_slice(&image.sos(0, 0, 0));
    (image, head)
}

#[test]
fn bad_headers_are_named() {
    let grey = Image::grey(8, 8);
    let good = grey.file(&|_, _, _| flat(0));
    assert!(decode(&good).is_ok());

    let rebuilt = |extra: &[Vec<u8>]| -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        for part in extra {
            out.extend_from_slice(part);
        }
        out
    };
    // A segment length below two cannot hold its own length field.
    assert!(matches!(
        decode(&rebuilt(&[vec![0xFF, 0xE0, 0, 1]])),
        Err(Error::BadSegment { marker: 0xE0, .. })
    ));
    // A restart interval is exactly two bytes.
    assert!(matches!(
        decode(&rebuilt(&[segment(0xDD, &[0, 1, 2])])),
        Err(Error::BadSegment { marker: 0xDD, .. })
    ));
    // A marker without its length, and a segment longer than the file.
    assert!(matches!(
        decode(&[0xFF, 0xD8, 0xFF, 0xE0, 0]),
        Err(Error::Truncated { .. })
    ));
    assert!(matches!(
        decode(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 40, 1, 2]),
        Err(Error::Truncated { .. })
    ));

    let frame = |body: &[u8]| rebuilt(&[segment(0xC0, body)]);
    let component = |id: u8, sampling: u8, tq: u8| [id, sampling, tq];
    let one = |height: u16, width: u16, spec: [u8; 3]| {
        let mut body = vec![8];
        body.extend_from_slice(&height.to_be_bytes());
        body.extend_from_slice(&width.to_be_bytes());
        body.push(1);
        body.extend_from_slice(&spec);
        body
    };
    let bad = |what: &'static str| Err(Error::BadFrame { what });
    assert_eq!(
        decode(&frame(&[8, 0, 8])),
        bad("header shorter than six bytes")
    );
    let mut precision = one(8, 8, component(1, 0x11, 0));
    precision[0] = 4;
    assert_eq!(decode(&frame(&precision)), bad("sample precision"));
    precision[0] = 16;
    assert_eq!(
        decode(&frame(&precision)),
        Err(Error::UnsupportedPrecision { bits: 16 })
    );
    let mut two = one(8, 8, component(1, 0x11, 0));
    two[5] = 2;
    assert_eq!(
        decode(&frame(&two)),
        bad("component count is not 1, 3 or 4")
    );
    let mut long = one(8, 8, component(1, 0x11, 0));
    long.push(0);
    assert_eq!(
        decode(&frame(&long)),
        bad("length does not match the component count")
    );
    assert_eq!(
        decode(&frame(&one(8, 8, component(1, 0x51, 0)))),
        bad("sampling factor outside 1..=4")
    );
    assert_eq!(
        decode(&frame(&one(8, 8, component(1, 0x15, 0)))),
        bad("sampling factor outside 1..=4")
    );
    assert_eq!(
        decode(&frame(&one(8, 8, component(1, 0x11, 4)))),
        bad("quantisation table slot above 3")
    );
    let mut same = vec![8, 0, 8, 0, 8, 3];
    same.extend_from_slice(&[1, 0x11, 0, 2, 0x11, 0, 1, 0x11, 0]);
    assert_eq!(
        decode(&frame(&same)),
        bad("two components share an identifier")
    );
    // Two frame headers.
    let mut twice = grey.head();
    twice.extend_from_slice(&grey.frame());
    assert_eq!(decode(&twice), Err(Error::DuplicateFrame));
}

#[test]
fn bad_tables_are_named() {
    let grey = Image::grey(8, 8);
    let with = |segments: &[Vec<u8>]| -> Result<crate::Decoded, Error> {
        let mut out = vec![0xFF, 0xD8];
        for part in segments {
            out.extend_from_slice(part);
        }
        out.extend_from_slice(&grey.frame());
        out.extend_from_slice(&flat_tables());
        out.extend_from_slice(&grey.sos(0, 63, 0));
        out.extend_from_slice(&grey.scan_data(&|_, _, _| flat(level(100))));
        out.extend_from_slice(&[0xFF, 0xD9]);
        decode(&out)
    };
    // A sixteen-bit table is read, a table slot or precision out of range
    // and a table cut short are not.
    let mut wide = vec![0x10];
    for _ in 0..64 {
        wide.extend_from_slice(&1u16.to_be_bytes());
    }
    let wide_ok = with(&[segment(0xDB, &wide)]).expect("a sixteen-bit table");
    assert_eq!(wide_ok.pixels[0], 100);
    for body in [
        {
            let mut v = vec![0x04];
            v.extend_from_slice(&[1; 64]);
            v
        },
        {
            let mut v = vec![0x20];
            v.extend_from_slice(&[1; 64]);
            v
        },
        {
            let mut v = vec![0x00];
            v.extend_from_slice(&[1; 63]);
            v
        },
    ] {
        assert!(matches!(
            with(&[segment(0xDB, &body)]),
            Err(Error::BadQuantTable { .. })
        ));
    }
    // Huffman tables: a class past AC, a slot past 3, a cut-short list.
    for head in [0x20u8, 0x04] {
        let mut body = vec![head];
        body.extend_from_slice(&[0; 16]);
        assert!(matches!(
            with(&[segment(0xC4, &body)]),
            Err(Error::BadHuffmanTable { .. })
        ));
    }
    let mut short = vec![0x00, 2];
    short.extend_from_slice(&[0; 15]);
    short.push(7);
    assert!(matches!(
        with(&[segment(0xC4, &short)]),
        Err(Error::BadHuffmanTable { .. })
    ));
    assert!(matches!(
        with(&[segment(0xC4, &[0x00, 1, 2])]),
        Err(Error::BadHuffmanTable { .. })
    ));
}

#[test]
fn a_frame_may_name_a_quantisation_table_that_was_never_defined() {
    let grey = Image::grey(8, 8);
    let mut bytes = vec![0xFF, 0xD8];
    bytes.extend_from_slice(&grey.frame());
    bytes.extend_from_slice(&flat_tables());
    bytes.extend_from_slice(&grey.sos(0, 63, 0));
    bytes.extend_from_slice(&grey.scan_data(&|_, _, _| flat(0)));
    bytes.extend_from_slice(&[0xFF, 0xD9]);
    assert_eq!(decode(&bytes), Err(Error::MissingQuantTable { table: 0 }));
}

#[test]
fn bad_scan_headers_are_named() {
    let grey = Image::grey(8, 8);
    let colour = Image::colour(8, 8);
    let scan_with = |image: &Image, body: &[u8]| {
        let mut bytes = image.head();
        bytes.extend_from_slice(&segment(0xDA, body));
        bytes.extend_from_slice(&[0xFF, 0xD9]);
        decode(&bytes)
    };
    let bad = |what: &'static str| Err(Error::BadScan { what });
    assert_eq!(scan_with(&grey, &[]), bad("empty header"));
    assert_eq!(scan_with(&grey, &[0, 0, 63, 0]), bad("component count"));
    assert_eq!(
        scan_with(&grey, &[2, 1, 0, 2, 0, 0, 63, 0]),
        bad("component count"),
        "a scan cannot have more components than the frame"
    );
    assert_eq!(
        scan_with(&grey, &[1, 1, 0, 0, 63, 0, 0]),
        bad("length does not match the component count")
    );
    assert_eq!(
        scan_with(&grey, &[1, 9, 0, 0, 63, 0]),
        bad("names a component the frame does not have")
    );
    assert_eq!(
        scan_with(&colour, &[2, 1, 0, 1, 0, 0, 63, 0]),
        bad("names a component twice")
    );
    assert_eq!(
        scan_with(&grey, &[1, 1, 0x40, 0, 63, 0]),
        bad("Huffman table slot above 3")
    );
    assert_eq!(
        scan_with(&grey, &[1, 1, 0x04, 0, 63, 0]),
        bad("Huffman table slot above 3")
    );

    // Progressive scans have their own rules.
    let (image, _) = progressive_parts();
    let progressive = |ss: u8, se: u8, ah_al: u8, count: u8| {
        let mut body = vec![count];
        for id in 1..=count {
            body.extend_from_slice(&[id, 0]);
        }
        body.extend_from_slice(&[ss, se, ah_al]);
        let colour_frame = Image {
            marker: 0xC2,
            ..Image::colour(8, 8)
        };
        let frame = if count > 1 { &colour_frame } else { &image };
        scan_with(frame, &body)
    };
    assert_eq!(progressive(5, 2, 0, 1), bad("spectral selection"));
    assert_eq!(progressive(1, 64, 0, 1), bad("spectral selection"));
    assert_eq!(
        progressive(0, 5, 0, 1),
        bad("a progressive scan mixes DC and AC coefficients")
    );
    assert_eq!(
        progressive(1, 5, 0, 2),
        bad("a progressive AC scan interleaves components")
    );
    assert_eq!(
        progressive(0, 0, 0xE0, 1),
        bad("successive approximation position above 13")
    );
    assert_eq!(
        progressive(0, 0, 0x0E, 1),
        bad("successive approximation position above 13")
    );
}

#[test]
fn a_scan_needs_the_tables_it_uses() {
    let grey = Image::grey(8, 8);
    let mut no_ac = vec![0xFF, 0xD8];
    no_ac.extend_from_slice(&Image::quant());
    no_ac.extend_from_slice(&grey.frame());
    let flat = flat_tables();
    // Keep the DC table (the first segment) and drop the AC one.
    let dc_len = 2 + usize::from(u16::from_be_bytes([flat[2], flat[3]]));
    no_ac.extend_from_slice(&flat[..dc_len]);
    no_ac.extend_from_slice(&grey.sos(0, 63, 0));
    no_ac.extend_from_slice(&[0xFF, 0xD9]);
    assert_eq!(
        decode(&no_ac),
        Err(Error::MissingHuffmanTable { table: 0, ac: true })
    );
    // Slot 2 was never defined for either class.
    let mut missing = grey.head();
    let mut body = vec![1, 1, 0x20, 0, 63, 0];
    missing.extend_from_slice(&segment(0xDA, &body));
    assert_eq!(
        decode(&missing),
        Err(Error::MissingHuffmanTable {
            table: 2,
            ac: false
        })
    );
    body[2] = 0x02;
    let mut missing = grey.head();
    missing.extend_from_slice(&segment(0xDA, &body));
    assert_eq!(
        decode(&missing),
        Err(Error::MissingHuffmanTable { table: 2, ac: true })
    );
}

#[test]
fn headers_alone_answer_what_they_can() {
    let grey = Image::grey(8, 8);
    // A scan with no frame before it.
    let mut early = vec![0xFF, 0xD8];
    early.extend_from_slice(&grey.sos(0, 63, 0));
    assert_eq!(read_info(&early), Err(Error::ScanBeforeFrame));
    // Nothing at all, and a file cut before its frame.
    assert_eq!(
        read_info(&[0xFF, 0xD8, 0xFF, 0xD9]),
        Err(Error::NoImageData)
    );
    assert_eq!(read_info(&[0xFF, 0xD8]), Err(Error::Truncated { at: 2 }));
    // A frame with no scan after it is enough.
    let mut frame_only = vec![0xFF, 0xD8];
    frame_only.extend_from_slice(&grey.frame());
    assert_eq!(read_info(&frame_only).map(|info| info.width), Ok(8));
    assert_eq!(
        decode(&frame_only),
        Err(Error::Truncated {
            at: frame_only.len()
        })
    );
    frame_only.extend_from_slice(&[0xFF, 0xD9]);
    assert_eq!(decode(&frame_only), Err(Error::NoImageData));
    frame_only.truncate(frame_only.len() - 2);
    assert_eq!(
        decode_with(&frame_only[..frame_only.len() - 3], &Options::default()),
        Err(Error::Truncated {
            at: frame_only.len() - 3
        })
    );
}

#[test]
fn metadata_is_reported_from_the_headers() {
    let mut image = Image::grey(8, 8);
    image.before = vec![jfif(2, 118, 236)];
    let info = read_info(&image.file(&|_, _, _| flat(0))).expect("a header");
    let density = info.density.expect("a density");
    assert_eq!(
        (density.x, density.y, density.unit),
        (118.0, 236.0, DensityUnit::PerCentimetre)
    );
    image.before = vec![jfif(0, 1, 1)];
    let info = read_info(&image.file(&|_, _, _| flat(0))).expect("a header");
    assert_eq!(info.density.map(|d| d.unit), Some(DensityUnit::Aspect));
}

#[test]
fn scans_past_the_limits_are_refused_before_anything_is_allocated() {
    let image = Image::grey(64, 64);
    let bytes = image.file(&|_, _, _| flat(0));
    for limits in [
        Limits {
            max_width: 63,
            ..Limits::default()
        },
        Limits {
            max_height: 63,
            ..Limits::default()
        },
        Limits {
            max_bytes: 1000,
            ..Limits::default()
        },
    ] {
        assert!(matches!(
            decode_with(
                &bytes,
                &Options {
                    limits,
                    strict: false
                }
            ),
            Err(Error::LimitExceeded {
                width: 64,
                height: 64,
                ..
            })
        ));
    }
}

#[test]
fn every_error_says_what_went_wrong() {
    let cases: [(Error, &str); 16] = [
        (Error::NotAJpeg, "start-of-image"),
        (Error::Truncated { at: 7 }, "byte 7"),
        (
            Error::BadSegment {
                marker: 0xE0,
                at: 3,
            },
            "FFE0 segment at byte 3",
        ),
        (Error::UnsupportedCoding { marker: 0xC3 }, "FFC3"),
        (Error::UnsupportedPrecision { bits: 16 }, "16-bit"),
        (
            Error::BadFrame {
                what: "sample precision",
            },
            "sample precision",
        ),
        (Error::DuplicateFrame, "more than one frame"),
        (
            Error::BadQuantTable { at: 9 },
            "quantisation table at byte 9",
        ),
        (Error::BadHuffmanTable { at: 4 }, "Huffman table at byte 4"),
        (
            Error::BadScan {
                what: "empty header",
            },
            "empty header",
        ),
        (
            Error::MissingQuantTable { table: 2 },
            "quantisation table 2",
        ),
        (Error::ScanBeforeFrame, "before any frame"),
        (Error::NoImageData, "no frame and scan"),
        (
            Error::ZeroExtent {
                width: 0,
                height: 5,
            },
            "0x5",
        ),
        (
            Error::LimitExceeded {
                width: 3,
                height: 4,
                bytes: 99,
            },
            "3x4 needing 99 bytes",
        ),
        (Error::Damaged { at: 12 }, "byte 12"),
    ];
    for (error, wanted) in cases {
        let text = error.to_string();
        assert!(text.contains(wanted), "{text:?} lacks {wanted:?}");
    }
    assert!(
        Error::MissingHuffmanTable { table: 1, ac: true }
            .to_string()
            .starts_with("AC Huffman table 1")
    );
    assert!(
        Error::MissingHuffmanTable {
            table: 3,
            ac: false
        }
        .to_string()
        .starts_with("DC Huffman table 3")
    );
}

/// What the inverse DCT of an 8x8 block of coefficients (natural order)
/// gives for the sample at `(x, y)`, at eight bits and with a unit
/// quantiser, from the definition.
fn reference_sample(natural: &[i32; 64], x: usize, y: usize) -> f64 {
    let mut sum = 0.0;
    for v in 0..8 {
        for u in 0..8 {
            let cu = if u == 0 { 0.5f64.sqrt() } else { 1.0 };
            let cv = if v == 0 { 0.5f64.sqrt() } else { 1.0 };
            sum += cu
                * cv
                * f64::from(natural[v * 8 + u])
                * ((2 * x + 1) as f64 * u as f64 * std::f64::consts::PI / 16.0).cos()
                * ((2 * y + 1) as f64 * v as f64 * std::f64::consts::PI / 16.0).cos();
        }
    }
    (128.0 + sum / 4.0).clamp(0.0, 255.0)
}

#[test]
fn coefficients_come_back_as_the_inverse_transform_of_them() {
    let mut zigzag = flat(level(120));
    zigzag[1] = 40;
    zigzag[2] = -30;
    zigzag[5] = 25;
    // Thirty-four zeros before it: two sixteen-zero runs and a short one.
    zigzag[40] = -20;
    zigzag[63] = 10;
    let mut natural = [0i32; 64];
    for (k, value) in zigzag.iter().enumerate() {
        natural[usize::from(crate::bits::ZIGZAG[k])] = *value;
    }
    let decoded = decode(&Image::grey(8, 8).file(&|_, _, _| zigzag)).expect("decodes");
    for y in 0..8 {
        for x in 0..8 {
            let want = reference_sample(&natural, x, y);
            let have = f64::from(decoded.pixels[y * 8 + x]);
            assert!(
                (have - want).abs() <= 1.0,
                "({x}, {y}) is {have}, the definition says {want}"
            );
        }
    }
}

#[test]
fn horizontally_halved_chroma_blends_between_its_columns() {
    let image = Image::new(32, 8, &[(2, 1), (1, 1), (1, 1)]);
    let bytes = image.file(&|component, column, _| match component {
        1 => flat(level(if column == 0 { 60 } else { 200 })),
        _ => flat(0),
    });
    let decoded = decode(&bytes).expect("decodes");
    let blue: Vec<u8> = (0..32)
        .map(|x| pixel(&decoded.pixels, 32, x, 0, 3)[2])
        .collect();
    assert!(blue.windows(2).all(|pair| pair[0] <= pair[1]), "{blue:?}");
    assert!(blue[0] < blue[31], "{blue:?}");
    assert_eq!(decoded.pixels[..96], decoded.pixels[7 * 96..8 * 96]);
}

#[test]
fn exif_orientation_reaches_the_info() {
    let mut tiff = b"MM\0\x2A\0\0\0\x08\0\x01".to_vec();
    tiff.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0, 0]);
    tiff.extend_from_slice(&[0, 0, 0, 0]);
    let mut body = b"Exif\0\0".to_vec();
    body.extend_from_slice(&tiff);
    let mut image = Image::grey(8, 8);
    image.before = vec![segment(0xE1, &body)];
    let info = read_info(&image.file(&|_, _, _| flat(0))).expect("a header");
    assert_eq!(info.orientation, Some(6));
}

#[test]
fn density_prefers_a_real_unit_and_ignores_zero_resolutions() {
    let exif = |unit: u16| {
        // One entry each for X and Y resolution (300/1) and the unit.
        let mut tiff = b"MM\0\x2A\0\0\0\x08\0\x04".to_vec();
        tiff.extend_from_slice(&[0x01, 0x00, 0, 3, 0, 0, 0, 1, 0, 8, 0, 0]);
        for tag in [0x011Au16, 0x011B] {
            tiff.extend_from_slice(&tag.to_be_bytes());
            tiff.extend_from_slice(&[0, 5, 0, 0, 0, 1, 0, 0, 0, 70]);
        }
        tiff.extend_from_slice(&[0x01, 0x28, 0, 3, 0, 0, 0, 1]);
        tiff.extend_from_slice(&unit.to_be_bytes());
        tiff.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        tiff.resize(70, 0);
        tiff.extend_from_slice(&[0, 0, 1, 0x2C, 0, 0, 0, 1]);
        let mut body = b"Exif\0\0".to_vec();
        body.extend_from_slice(&tiff);
        segment(0xE1, &body)
    };
    let info = |segments: Vec<Vec<u8>>| {
        let mut image = Image::grey(8, 8);
        image.before = segments;
        read_info(&image.file(&|_, _, _| flat(0))).expect("a header")
    };
    let unit = |segments| info(segments).density.map(|d| (d.x, d.unit));
    // JFIF with an aspect ratio only: Exif's unit wins when it has one.
    assert_eq!(
        unit(vec![jfif(0, 1, 1), exif(3)]),
        Some((300.0, DensityUnit::PerCentimetre))
    );
    assert_eq!(
        unit(vec![jfif(0, 1, 1), exif(2)]),
        Some((300.0, DensityUnit::PerInch))
    );
    // Both aspect-only: JFIF's ratio stays.
    assert_eq!(
        unit(vec![jfif(0, 2, 3), exif(1)]),
        Some((2.0, DensityUnit::Aspect))
    );
    // A JFIF resolution with a unit stands against Exif.
    assert_eq!(
        unit(vec![jfif(1, 72, 72), exif(3)]),
        Some((72.0, DensityUnit::PerInch))
    );
    // A zero resolution is no resolution, so Exif fills in.
    assert_eq!(
        unit(vec![jfif(1, 0, 72), exif(2)]),
        Some((300.0, DensityUnit::PerInch))
    );
    assert_eq!(unit(vec![jfif(1, 0, 72)]), None);
}

#[test]
fn an_adobe_segment_that_is_not_adobe_changes_nothing() {
    let mut image = Image::colour(8, 8);
    let mut body = b"Adobx".to_vec();
    body.extend_from_slice(&[0; 7]);
    image.before = vec![segment(0xEE, &body), segment(0xEE, b"Adobe")];
    let decoded = decode(&flat_file(&image, &[100, 128, 128])).expect("decodes");
    assert_eq!(decoded.info.color, SourceColor::YCbCr);
}

#[test]
fn damage_with_no_restart_marker_after_it_ends_the_picture() {
    let (image, p) = restart_file();
    let mut hole = Sink::default();
    hole.nothing();
    hole.align();
    // Bad data first, then the end of the image instead of a marker.
    let mut file = restart_assembled(&image, &[&hole.bytes], &[]);
    file.extend_from_slice(&[0xFF, 0xD9]);
    let decoded = decode(&file).expect("decodes");
    assert!(decoded.damaged);
    assert_eq!(strip(&decoded, 0), 128);
    assert_eq!(strip(&decoded, 1), 128);
    // Bad data in the middle followed by nothing at all.
    let file = restart_assembled(&image, &[&p[0], &hole.bytes], &[0xD0]);
    let decoded = decode(&file).expect("decodes");
    assert!(decoded.damaged || decoded.truncated);
    assert_eq!(strip(&decoded, 0), 50);
    // Bad data followed by a marker that is not a restart marker.
    let mut file = restart_assembled(&image, &[&hole.bytes], &[0xE0]);
    file.extend_from_slice(&[0, 2, 0xFF, 0xD9]);
    assert!(decode(&file).expect("decodes").damaged);
}

#[test]
fn every_damaged_scan_keeps_the_first_place_damage_was_found() {
    let mut image = Image::grey(8, 8);
    image.marker = 0xC2;
    let mut bytes = image.head();
    for _ in 0..2 {
        bytes.extend_from_slice(&image.sos(0, 0, 0));
        let mut bad = Sink::default();
        bad.symbol(17);
        bad.align();
        bytes.extend_from_slice(&bad.bytes);
    }
    bytes.extend_from_slice(&[0xFF, 0xD9]);
    let first = image.head().len();
    assert_eq!(
        decode_with(
            &bytes,
            &Options {
                strict: true,
                ..Options::default()
            }
        ),
        Err(Error::Damaged { at: first + 2 })
    );
}

#[test]
fn a_refinement_scan_with_no_data_changes_nothing_and_is_not_an_error() {
    let mut image = Image::grey(8, 8);
    image.marker = 0xC2;
    let mut dc = Sink::default();
    dc.symbol(2);
    dc.value(3);
    dc.align();
    let mut bytes = image.head();
    bytes.extend_from_slice(&image.sos(0, 0, 0x01));
    bytes.extend_from_slice(&dc.bytes);
    // A refinement that starts a symbol and ends the file.
    bytes.extend_from_slice(&image.sos(1, 63, 0x10));
    bytes.push(0x01);
    let decoded = decode(&bytes).expect("decodes");
    assert!(decoded.truncated || decoded.damaged);
    assert_eq!(decoded.pixels.len(), 64);
}
