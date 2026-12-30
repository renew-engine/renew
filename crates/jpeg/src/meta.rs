//! Application segments: JFIF, Exif and Adobe, read as far as the fields a
//! texture pipeline wants.

use crate::{Density, DensityUnit};

/// What the application segments contributed.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Meta {
    pub(crate) jfif: bool,
    pub(crate) jfif_density: Option<Density>,
    pub(crate) exif_density: Option<Density>,
    pub(crate) orientation: Option<u8>,
    /// The Adobe segment's colour transform: 0 none, 1 YCbCr, 2 YCCK.
    pub(crate) adobe_transform: Option<u8>,
}

impl Meta {
    /// The density to report: JFIF's when it carries a real unit, else
    /// Exif's, else JFIF's bare aspect ratio.
    pub(crate) fn density(&self) -> Option<Density> {
        match (self.jfif_density, self.exif_density) {
            (Some(jfif), Some(exif)) if jfif.unit == DensityUnit::Aspect => {
                Some(if exif.unit == DensityUnit::Aspect {
                    jfif
                } else {
                    exif
                })
            }
            (jfif, exif) => jfif.or(exif),
        }
    }

    /// An APP0 body.
    pub(crate) fn app0(&mut self, body: &[u8]) {
        if body.get(..5) != Some(b"JFIF\0") {
            return;
        }
        self.jfif = true;
        if let Some(&[units, xh, xl, yh, yl]) = body.get(7..12) {
            let x = f32::from(u16::from_be_bytes([xh, xl]));
            let y = f32::from(u16::from_be_bytes([yh, yl]));
            let unit = match units {
                1 => DensityUnit::PerInch,
                2 => DensityUnit::PerCentimetre,
                _ => DensityUnit::Aspect,
            };
            if x > 0.0 && y > 0.0 {
                self.jfif_density = Some(Density { x, y, unit });
            }
        }
    }

    /// An APP14 body.
    pub(crate) fn app14(&mut self, body: &[u8]) {
        if let (Some(b"Adobe"), Some(transform)) = (body.get(..5), body.get(11)) {
            self.adobe_transform = Some(*transform);
        }
    }

    /// An APP1 body.
    pub(crate) fn app1(&mut self, body: &[u8]) {
        if body.get(..6) != Some(b"Exif\0\0") {
            return;
        }
        let tiff = body.get(6..).unwrap_or(&[]);
        let little = match tiff.get(..2) {
            Some(b"II") => true,
            Some(b"MM") => false,
            _ => return,
        };
        let u16_at = |at: usize| -> Option<u16> {
            let pair = tiff.get(at..at.checked_add(2)?)?;
            Some(if little {
                u16::from_le_bytes([pair[0], pair[1]])
            } else {
                u16::from_be_bytes([pair[0], pair[1]])
            })
        };
        let u32_at = |at: usize| -> Option<u32> {
            let quad = tiff.get(at..at.checked_add(4)?)?;
            let quad = [quad[0], quad[1], quad[2], quad[3]];
            Some(if little {
                u32::from_le_bytes(quad)
            } else {
                u32::from_be_bytes(quad)
            })
        };
        if u16_at(2) != Some(42) {
            return;
        }
        let Some(directory) = u32_at(4).map(|offset| offset as usize) else {
            return;
        };
        let Some(count) = u16_at(directory) else {
            return;
        };
        let rational = |at: usize| -> Option<f32> {
            let offset = u32_at(at)? as usize;
            let numerator = u32_at(offset)?;
            let denominator = u32_at(offset.checked_add(4)?)?;
            if denominator == 0 {
                None
            } else {
                Some(numerator as f32 / denominator as f32)
            }
        };
        let (mut x, mut y, mut unit) = (None, None, 2u16);
        for index in 0..usize::from(count) {
            let entry = directory.saturating_add(2 + index * 12);
            let (Some(tag), Some(kind)) = (u16_at(entry), u16_at(entry.saturating_add(2))) else {
                break;
            };
            let value = entry.saturating_add(8);
            match (tag, kind) {
                (0x0112, 3) => {
                    if let Some(turn @ 1..=8) = u16_at(value) {
                        self.orientation = Some(turn as u8);
                    }
                }
                (0x011A, 5) => x = rational(value),
                (0x011B, 5) => y = rational(value),
                (0x0128, 3) => unit = u16_at(value).unwrap_or(2),
                _ => {}
            }
        }
        if let (Some(x), Some(y)) = (x.filter(|x| *x > 0.0), y.filter(|y| *y > 0.0)) {
            let unit = match unit {
                2 => DensityUnit::PerInch,
                3 => DensityUnit::PerCentimetre,
                _ => DensityUnit::Aspect,
            };
            self.exif_density = Some(Density { x, y, unit });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Meta;
    use crate::DensityUnit;

    #[test]
    fn exif_orientation_and_resolution_are_read_in_both_byte_orders() {
        for little in [true, false] {
            let w16 = |v: u16| {
                if little {
                    v.to_le_bytes()
                } else {
                    v.to_be_bytes()
                }
            };
            let w32 = |v: u32| {
                if little {
                    v.to_le_bytes()
                } else {
                    v.to_be_bytes()
                }
            };
            let mut tiff = Vec::new();
            tiff.extend_from_slice(if little { b"II" } else { b"MM" });
            tiff.extend_from_slice(&w16(42));
            tiff.extend_from_slice(&w32(8));
            tiff.extend_from_slice(&w16(3));
            // Orientation = 6.
            tiff.extend_from_slice(&w16(0x0112));
            tiff.extend_from_slice(&w16(3));
            tiff.extend_from_slice(&w32(1));
            tiff.extend_from_slice(&w16(6));
            tiff.extend_from_slice(&w16(0));
            // XResolution and YResolution, both at offset 50: 300/1.
            for tag in [0x011Au16, 0x011B] {
                tiff.extend_from_slice(&w16(tag));
                tiff.extend_from_slice(&w16(5));
                tiff.extend_from_slice(&w32(1));
                tiff.extend_from_slice(&w32(50));
            }
            tiff.extend_from_slice(&w32(0));
            assert_eq!(tiff.len(), 50);
            tiff.extend_from_slice(&w32(300));
            tiff.extend_from_slice(&w32(1));
            let mut body = b"Exif\0\0".to_vec();
            body.extend_from_slice(&tiff);

            let mut meta = Meta::default();
            meta.app1(&body);
            assert_eq!(meta.orientation, Some(6));
            let density = meta.exif_density.expect("a resolution");
            assert_eq!((density.x, density.y), (300.0, 300.0));
            assert_eq!(density.unit, DensityUnit::PerInch);

            // A zero denominator leaves only the orientation valid.
            let mut invalid = body.clone();
            invalid.truncate(invalid.len() - 4);
            invalid.extend_from_slice(&w32(0));
            let mut meta = Meta::default();
            meta.app1(&invalid);
            assert_eq!(meta.orientation, Some(6));
            assert!(meta.exif_density.is_none());

            // Every truncation of the segment is survivable.
            for keep in 0..body.len() {
                Meta::default().app1(&body[..keep]);
            }
        }
    }
}
