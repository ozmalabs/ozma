// SPDX-License-Identifier: AGPL-3.0-only
//! Colour-managed CPU path. Straight-alpha inputs and outputs; internal
//! premultiplied CIE XYZ D65 in absolute units (Y in cd/m²).
use super::{size, Arc, Error, Placement, Raster};

pub type Triple = [f64; 3];
pub type Matrix = [Triple; 3];

/// Implement for a custom three-channel encoding (including non-RGB or LUT
/// profiles). Adapt the white point to D65 inside the transform. Never apply
/// the transfer function to alpha. Output mapping is the provider's policy.
pub trait Transform {
    fn decode(&self, encoded: Triple) -> Result<Triple, Error>;
    fn encode(&self, xyz_nits: Triple) -> Result<Triple, Error>;
}

/// Output-only highlight compression. Above the knee, scale XYZ together
/// to preserve chromaticity before the destination's final gamut clipping.
/// Use the destination profile itself to interpret the resulting display light.
pub struct Shoulder<'a> {
    pub destination: &'a Profile,
    pub knee_nits: f64,
}

impl Transform for Shoulder<'_> {
    fn decode(&self, encoded: Triple) -> Result<Triple, Error> {
        self.destination.decode(encoded)
    }

    fn encode(&self, xyz: Triple) -> Result<Triple, Error> {
        let knee = self.knee_nits;
        let peak = self.destination.peak;
        if !knee.is_finite() || knee < 0.0 || knee >= peak {
            return Err(Error::InvalidColour);
        }
        let y = finite(xyz)?[1];
        if y <= knee {
            return self.destination.encode(xyz);
        }
        let span = peak - knee;
        let mapped = knee + span * ((y - knee) / (span + (y - knee)));
        self.destination.encode(xyz.map(|v| v * (mapped / y)))
    }
}

pub const REC709: Matrix = [
    [0.4123907993, 0.3575843394, 0.1804807884],
    [0.2126390059, 0.7151686788, 0.0721923154],
    [0.0193308187, 0.1191947798, 0.9505321522],
];
pub const DISPLAY_P3: Matrix = [
    [0.4865709486, 0.2656676932, 0.1982172852],
    [0.2289745641, 0.6917385218, 0.0792869141],
    [0.0, 0.0451133819, 1.0439443689],
];
pub const REC2020: Matrix = [
    [0.6369580483, 0.1446169036, 0.1688809752],
    [0.2627002120, 0.6779980715, 0.0593017165],
    [0.0, 0.0280726930, 1.0609850577],
];

#[derive(Clone, Copy, Debug)]
pub enum Transfer {
    /// Extended range, including negative and super-white values on input.
    Linear {
        unit_nits: f64,
    },
    Srgb {
        white_nits: f64,
    },
    Gamma {
        white_nits: f64,
        exponent: f64,
    },
    /// SMPTE ST 2084. Absolute, independent of the destination display peak.
    Pq,
    /// BT.2100 reference display, black at zero. Supply system gamma explicitly.
    Hlg {
        peak_nits: f64,
        system_gamma: f64,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct Profile {
    matrix: Matrix,
    inverse: Matrix,
    transfer: Transfer,
    peak: f64,
}

fn dot(a: Triple, b: Triple) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: Triple, b: Triple) -> Triple {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn finite(a: Triple) -> Result<Triple, Error> {
    a.iter()
        .all(|v| v.is_finite())
        .then_some(a)
        .ok_or(Error::InvalidColour)
}

impl Profile {
    /// Absolute linear coordinates in this profile's primaries. Preserve
    /// out-of-gamut components for analysis before display clipping.
    pub fn linear_rgb(&self, xyz: Triple) -> Result<Triple, Error> {
        finite(xyz)?;
        finite(self.inverse.map(|row| dot(row, xyz)))
    }

    /// Matrix maps linear RGB to relative XYZ D65. `output_peak_nits`
    /// controls hard clipping only on export; input highlights are untouched.
    pub fn new(matrix: Matrix, transfer: Transfer, output_peak_nits: f64) -> Result<Self, Error> {
        let positive = |x: f64| x.is_finite() && x > 0.0;
        let max = match transfer {
            Transfer::Linear { unit_nits } if positive(unit_nits) => f64::MAX,
            Transfer::Srgb { white_nits } => white_nits,
            Transfer::Gamma {
                white_nits,
                exponent,
            } if positive(exponent) => white_nits,
            Transfer::Pq => 10000.0,
            Transfer::Hlg {
                peak_nits,
                system_gamma,
            } if positive(system_gamma) && matrix[1].iter().all(|v| *v >= 0.0) => peak_nits,
            _ => return Err(Error::InvalidColour),
        };
        let [a, b, c] = matrix;
        let det = dot(a, cross(b, c));
        if !positive(output_peak_nits)
            || !positive(max)
            || output_peak_nits > max
            || !det.is_finite()
            || det.abs() < 1e-12
        {
            return Err(Error::InvalidColour);
        }
        let columns = [cross(b, c), cross(c, a), cross(a, b)];
        let inverse = std::array::from_fn(|i| columns.map(|v| v[i] / det));
        for row in inverse {
            finite(row)?;
        }
        Ok(Self {
            matrix,
            inverse,
            transfer,
            peak: output_peak_nits,
        })
    }
}

const M1: f64 = 2610.0 / 16384.0;
const M2: f64 = 2523.0 / 32.0;
const C1: f64 = 3424.0 / 4096.0;
const C2: f64 = 2413.0 / 128.0;
const C3: f64 = 2392.0 / 128.0;
const A: f64 = 0.17883277;
const B: f64 = 1.0 - 4.0 * A;
const C: f64 = 0.55991073;

impl Transform for Profile {
    fn decode(&self, encoded: Triple) -> Result<Triple, Error> {
        finite(encoded)?;
        if !matches!(self.transfer, Transfer::Linear { .. })
            && encoded.iter().any(|v| !(0.0..=1.0).contains(v))
        {
            return Err(Error::InvalidColour);
        }
        let rgb = match self.transfer {
            Transfer::Linear { unit_nits } => encoded.map(|x| x * unit_nits),
            Transfer::Srgb { white_nits } => encoded.map(|x| {
                white_nits
                    * if x <= 0.04045 {
                        x / 12.92
                    } else {
                        ((x + 0.055) / 1.055).powf(2.4)
                    }
            }),
            Transfer::Gamma {
                white_nits,
                exponent,
            } => encoded.map(|x| white_nits * x.powf(exponent)),
            Transfer::Pq => encoded.map(|x| {
                let p = x.powf(1.0 / M2);
                10000.0 * ((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1)
            }),
            Transfer::Hlg {
                peak_nits,
                system_gamma,
            } => {
                let scene = encoded.map(|x| {
                    if x <= 0.5 {
                        x * x / 3.0
                    } else {
                        (((x - C) / A).exp() + B) / 12.0
                    }
                });
                let y = dot(self.matrix[1], scene);
                if y == 0.0 {
                    return Ok([0.0; 3]);
                }
                scene.map(|x| peak_nits * x * y.powf(system_gamma - 1.0))
            }
        };
        finite(self.matrix.map(|row| dot(row, rgb)))
    }

    fn encode(&self, xyz: Triple) -> Result<Triple, Error> {
        finite(xyz)?;
        let rgb = self.linear_rgb(xyz)?.map(|x| x.clamp(0.0, self.peak));
        let encoded = match self.transfer {
            Transfer::Linear { unit_nits } => rgb.map(|x| x / unit_nits),
            Transfer::Srgb { white_nits } => rgb.map(|x| {
                let v = x / white_nits;
                if v <= 0.0031308 {
                    12.92 * v
                } else {
                    1.055 * v.powf(1.0 / 2.4) - 0.055
                }
            }),
            Transfer::Gamma {
                white_nits,
                exponent,
            } => rgb.map(|x| (x / white_nits).powf(1.0 / exponent)),
            Transfer::Pq => rgb.map(|x| {
                let p = (x / 10000.0).powf(M1);
                ((C1 + C2 * p) / (1.0 + C3 * p)).powf(M2)
            }),
            Transfer::Hlg {
                peak_nits,
                system_gamma,
            } => {
                let y = dot(self.matrix[1], rgb) / peak_nits;
                if y == 0.0 {
                    return Ok([0.0; 3]);
                }
                rgb.map(|x| {
                    let v = x / peak_nits * y.powf(1.0 / system_gamma - 1.0);
                    if v <= 1.0 / 12.0 {
                        (3.0 * v).sqrt()
                    } else {
                        A * (12.0 * v - B).ln() + C
                    }
                })
            }
        };
        let encoded = finite(encoded)?;
        Ok(if matches!(self.transfer, Transfer::Linear { .. }) {
            encoded
        } else {
            encoded.map(|x| x.clamp(0.0, 1.0))
        })
    }
}

/// Rectangles override a source's default transform. Coordinates are local
/// to this surface. Overlapping or partially out-of-bounds declarations fail.
pub struct Section<'a> {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub transform: &'a dyn Transform,
}

#[derive(Debug)]
pub struct Light {
    width: u32,
    height: u32,
    pixels: Vec<[f64; 4]>,
}

// Store section indices only when overrides exist. Avoid a fat pointer per pixel.
fn section_map(width: u32, height: u32, sections: &[Section<'_>]) -> Result<Vec<u32>, Error> {
    if sections.is_empty() {
        return Ok(Vec::new());
    }
    let mut map = vec![0; size(width, height)? / 4];
    for (i, s) in sections.iter().enumerate() {
        let id = u32::try_from(i + 1).map_err(|_| Error::InvalidColour)?;
        let right = s.x.checked_add(s.width).ok_or(Error::InvalidColour)?;
        let bottom = s.y.checked_add(s.height).ok_or(Error::InvalidColour)?;
        if s.width == 0 || s.height == 0 || right > width || bottom > height {
            return Err(Error::InvalidColour);
        }
        for y in s.y..bottom {
            for x in s.x..right {
                let slot = &mut map[y as usize * width as usize + x as usize];
                if *slot != 0 {
                    return Err(Error::InvalidColour);
                }
                *slot = id;
            }
        }
    }
    Ok(map)
}

fn profile_at<'a>(
    map: &[u32],
    index: usize,
    default: &'a dyn Transform,
    sections: &[Section<'a>],
) -> &'a dyn Transform {
    match map.get(index).copied().unwrap_or(0) {
        0 => default,
        id => sections[id as usize - 1].transform,
    }
}

impl Light {
    /// Restore already premultiplied D65 working samples without a second
    /// transfer or alpha multiplication. Signed XYZ components are allowed.
    pub fn from_premultiplied_xyz(
        width: u32,
        height: u32,
        pixels: Vec<[f64; 4]>,
    ) -> Result<Arc<Self>, Error> {
        if Self::storage(width, height)? / 32 != pixels.len() {
            return Err(Error::InvalidSurface);
        }
        for &[x, y, z, a] in &pixels {
            finite([x, y, z])?;
            if !(0.0..=1.0).contains(&a) || (a == 0.0 && [x, y, z] != [0.0; 3]) {
                return Err(Error::InvalidColour);
            }
        }
        Ok(Arc::new(Self {
            width,
            height,
            pixels,
        }))
    }

    /// Borrow absolute linear working samples without an output transform.
    pub fn premultiplied_xyz(&self) -> &[[f64; 4]] {
        &self.pixels
    }

    pub fn import(
        width: u32,
        height: u32,
        samples: &[[f64; 4]],
        default: &dyn Transform,
        sections: &[Section<'_>],
    ) -> Result<Arc<Self>, Error> {
        let bytes = Self::storage(width, height)?;
        if samples.len() != bytes / 32 {
            return Err(Error::InvalidSurface);
        }
        let map = section_map(width, height, sections)?;
        let mut pixels = Vec::with_capacity(samples.len());
        for (i, &[r, g, b, a]) in samples.iter().enumerate() {
            if !(0.0..=1.0).contains(&a) {
                return Err(Error::InvalidColour);
            }
            let [x, y, z] =
                finite(profile_at(&map, i, default, sections).decode(finite([r, g, b])?)?)?;
            pixels.push([x * a, y * a, z * a, a]);
        }
        Ok(Arc::new(Self {
            width,
            height,
            pixels,
        }))
    }

    pub fn export(&self, transform: &dyn Transform) -> Result<Vec<[f64; 4]>, Error> {
        self.export_sections(transform, &[])
    }

    /// Requires a downstream consumer that knows the same section map.
    pub fn export_sections(
        &self,
        default: &dyn Transform,
        sections: &[Section<'_>],
    ) -> Result<Vec<[f64; 4]>, Error> {
        let map = section_map(self.width, self.height, sections)?;
        self.pixels
            .iter()
            .enumerate()
            .map(|(i, &[x, y, z, a])| {
                if a == 0.0 {
                    return Ok([0.0; 4]);
                }
                let [r, g, b] =
                    finite(profile_at(&map, i, default, sections).encode(finite([
                        x / a,
                        y / a,
                        z / a,
                    ])?)?)?;
                Ok([r, g, b, a])
            })
            .collect()
    }
}

impl Raster for Light {
    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn storage(width: u32, height: u32) -> Result<usize, Error> {
        size(width, height)?
            .checked_mul(8)
            .filter(|&bytes| bytes <= isize::MAX as usize)
            .ok_or(Error::InvalidSurface)
    }
    fn blank(width: u32, height: u32) -> Result<Self, Error> {
        Ok(Self {
            width,
            height,
            pixels: vec![[0.0; 4]; Self::storage(width, height)? / 32],
        })
    }
    fn over(&mut self, src: &Self, p: Placement) -> Result<(), Error> {
        let (x, y) = (i64::from(p.x), i64::from(p.y));
        let opacity = f64::from(p.opacity) / 255.0;
        for row in y.max(0)..(y + i64::from(src.height)).min(i64::from(self.height)) {
            for col in x.max(0)..(x + i64::from(src.width)).min(i64::from(self.width)) {
                let s = src.pixels[((row - y) * i64::from(src.width) + col - x) as usize];
                let d = &mut self.pixels[(row * i64::from(self.width) + col) as usize];
                let inverse = 1.0 - s[3] * opacity;
                for c in 0..4 {
                    d[c] = s[c] * opacity + d[c] * inverse;
                    if !d[c].is_finite() {
                        return Err(Error::InvalidColour);
                    }
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::composition::{Compositor, Content};
    #[test]
    fn restore_working_samples() {
        let p = [-1., 2., 3., 0.5];
        assert_eq!(
            Light::from_premultiplied_xyz(1, 1, vec![p])
                .unwrap()
                .premultiplied_xyz(),
            &[p]
        );
        for bad in [[1., 0., 0., 0.], [0., 0., 0., 1.1], [f64::NAN, 0., 0., 1.]] {
            assert!(Light::from_premultiplied_xyz(1, 1, vec![bad]).is_err());
        }
        assert!(Light::from_premultiplied_xyz(2, 1, vec![p]).is_err());
    }
    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 0.00001, "{a} != {b}");
    }
    fn group(child: u64) -> Content<Light> {
        Content::Group {
            width: 2,
            height: 1,
            layers: vec![Placement {
                child,
                x: 0,
                y: 0,
                opacity: 255,
            }],
        }
    }
    #[test]
    fn shoulder_preserves_shadows_and_separates_highlights() {
        let display = Profile::new(REC709, Transfer::Srgb { white_nits: 100.0 }, 100.0).unwrap();
        let source = Profile::new(REC709, Transfer::Linear { unit_nits: 1.0 }, 10000.0).unwrap();
        let output = Shoulder {
            destination: &display,
            knee_nits: 60.0,
        };
        let mut last = 0.0;
        for nits in [5.0, 60.0, 100.0, 400.0, 1000.0, 4000.0] {
            let xyz = source.decode([nits; 3]).unwrap();
            let y = display.decode(output.encode(xyz).unwrap()).unwrap()[1];
            assert!(y > last && y < 100.0);
            if nits <= 60.0 {
                close(y, nits);
            }
            last = y;
        }
        assert!(Shoulder {
            destination: &display,
            knee_nits: 100.0
        }
        .encode([1.0; 3])
        .is_err());
    }

    #[test]
    fn custom_xyz_section_round_trips_without_clipping() {
        struct Xyz;
        impl Transform for Xyz {
            fn decode(&self, input: Triple) -> Result<Triple, Error> {
                Ok(input)
            }
            fn encode(&self, input: Triple) -> Result<Triple, Error> {
                Ok(input)
            }
        }
        let sdr = Profile::new(REC709, Transfer::Srgb { white_nits: 100.0 }, 100.0).unwrap();
        let sections = [Section {
            x: 1,
            y: 0,
            width: 1,
            height: 1,
            transform: &Xyz,
        }];
        let pixels = [[0.3, 0.1, 0.8, 1.0], [512.0, 700.0, 450.0, 0.5]];
        let surface = Light::import(2, 1, &pixels, &sdr, &sections).unwrap();
        let output = surface.export_sections(&sdr, &sections).unwrap();
        for (x, y) in output.iter().flatten().zip(pixels.iter().flatten()) {
            close(*x, *y);
        }
    }
    #[test]
    fn nested_sections_preserve_peak_across_independent_outputs() {
        let sdr = Profile::new(REC709, Transfer::Srgb { white_nits: 100.0 }, 100.0).unwrap();
        let pq = Profile::new(REC2020, Transfer::Pq, 1000.0).unwrap();
        let nits = Profile::new(REC2020, Transfer::Linear { unit_nits: 1.0 }, 10000.0).unwrap();
        let section = Section {
            x: 1,
            y: 0,
            width: 1,
            height: 1,
            transform: &pq,
        };
        let frame = Light::import(
            2,
            1,
            &[
                [1.0; 4],
                [0.751827096247041, 0.751827096247041, 0.751827096247041, 1.0],
            ],
            &sdr,
            &[section],
        )
        .unwrap();
        let nodes = [(1, Content::Frame(frame)), (2, group(1)), (3, group(2))];
        let mut c = Compositor::new(192);
        let out = c.render(&nodes).unwrap().output;
        close(out.export(&sdr).unwrap()[1][0], 1.0);
        let hdr = out.export(&nits).unwrap();
        close(hdr[0][0], 100.0);
        close(hdr[1][0], 1000.0);
        close(out.export(&pq).unwrap()[0][0], 0.5080784215);
        assert!(c.render(&nodes).unwrap().rebuilt.is_empty());
        assert!(matches!(
            Compositor::new(191).render(&nodes),
            Err(Error::Budget)
        ));
    }
    #[test]
    fn blends_in_linear_light() {
        let srgb = Profile::new(REC709, Transfer::Srgb { white_nits: 100.0 }, 100.0).unwrap();
        let base = Light::import(1, 1, &[[0.0, 0.0, 0.0, 1.0]], &srgb, &[]).unwrap();
        let white = Light::import(1, 1, &[[1.0, 1.0, 1.0, 0.5]], &srgb, &[]).unwrap();
        let nodes = [
            (1, Content::Frame(base)),
            (2, Content::Frame(white)),
            (
                3,
                Content::Group {
                    width: 1,
                    height: 1,
                    layers: vec![
                        Placement {
                            child: 1,
                            x: 0,
                            y: 0,
                            opacity: 255,
                        },
                        Placement {
                            child: 2,
                            x: 0,
                            y: 0,
                            opacity: 255,
                        },
                    ],
                },
            ),
        ];
        let out = Compositor::new(96).render(&nodes).unwrap().output;
        close(out.export(&srgb).unwrap()[0][0], 0.735356983);
    }
    #[test]
    fn colour_primary_and_hdr_reference_values() {
        let p3 = Profile::new(DISPLAY_P3, Transfer::Srgb { white_nits: 100.0 }, 100.0).unwrap();
        close(p3.decode([1.0, 0.0, 0.0]).unwrap()[1], 22.89745641);
        let hlg = Profile::new(
            REC2020,
            Transfer::Hlg {
                peak_nits: 1000.0,
                system_gamma: 1.2,
            },
            1000.0,
        )
        .unwrap();
        close(
            hlg.decode([0.5; 3]).unwrap()[1],
            1000.0 * (1.0_f64 / 12.0).powf(1.2),
        );
        for profile in [
            hlg,
            p3,
            Profile::new(REC2020, Transfer::Pq, 10000.0).unwrap(),
            Profile::new(
                REC709,
                Transfer::Gamma {
                    white_nits: 80.0,
                    exponent: 2.2,
                },
                80.0,
            )
            .unwrap(),
        ] {
            let input = [0.12, 0.53, 0.8];
            for (a, b) in profile
                .encode(profile.decode(input).unwrap())
                .unwrap()
                .into_iter()
                .zip(input)
            {
                close(a, b);
            }
        }
    }
    #[test]
    fn malformed_profiles_and_regions_fail() {
        assert!(Profile::new([[0.0; 3]; 3], Transfer::Pq, 100.0).is_err());
        let pq = Profile::new(REC2020, Transfer::Pq, 1000.0).unwrap();
        let region = |x| Section {
            x,
            y: 0,
            width: 1,
            height: 1,
            transform: &pq,
        };
        assert!(Light::import(1, 1, &[[1.0; 4]], &pq, &[region(0), region(0)]).is_err());
        assert!(Light::import(1, 1, &[[1.0; 4]], &pq, &[region(u32::MAX)]).is_err());
        assert!(Light::import(1, 1, &[[f64::NAN; 4]], &pq, &[]).is_err());
    }
}
