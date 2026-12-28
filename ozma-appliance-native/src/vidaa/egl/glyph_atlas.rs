//! Software EGL qualification only. Draw immediately so a full atlas can be
//! recycled without invalidating queued glyph coordinates.
use super::{Damage, Gl, Ptr, Rect, RGBA, TEXTURE_2D, UNSIGNED_BYTE};
use ab_glyph::{point, Font, FontRef, Glyph, ScaleFont};
use std::{collections::HashMap, ffi::CStr, ptr::null};

const SIDE: usize = 256;
const RED: u32 = 0x1903;
const FLOAT: u32 = 0x1406;
const BLEND: u32 = 0x0be2;
const UNPACK_ROW_LENGTH: u32 = 0x0cf2;
const TEXT: &CStr = c"#version 300 es
precision highp float;
precision highp int;
uniform highp sampler2D atlas;
uniform ivec4 placement;
uniform ivec4 ink;
out vec4 color;
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy);
    p.y = 1079 - p.y;
    ivec2 uv = (p * 2) / 3 - placement.xy + placement.zw;
    color = vec4(vec3(ink.rgb) / 255.0, texelFetch(atlas, uv, 0).r);
}";

#[derive(Default)]
struct Atlas {
    // One font and uniform scale, matching Canvas's exact-position mask keys.
    entries: HashMap<(u16, u32, u32, u32), (Rect, usize, usize)>,
    x: usize,
    y: usize,
    row_height: usize,
    uploads: usize,
}

impl Atlas {
    fn reserve(&mut self, w: usize, h: usize) -> (usize, usize) {
        assert!((1..=SIDE).contains(&w) && (1..=SIDE).contains(&h));
        if self.x + w > SIDE {
            self.x = 0;
            self.y += self.row_height;
            self.row_height = 0;
        }
        if self.y + h > SIDE || self.entries.len() >= 1024 {
            self.entries.clear();
            self.x = 0;
            self.y = 0;
            self.row_height = 0;
        }
        let origin = (self.x, self.y);
        self.x += w;
        self.row_height = self.row_height.max(h);
        origin
    }

    unsafe fn lookup(
        &mut self,
        gl: &Gl,
        font: &FontRef<'_>,
        g: Glyph,
    ) -> Option<(Rect, usize, usize)> {
        let key = (
            g.id.0,
            g.scale.x.to_bits(),
            g.position.x.to_bits(),
            g.position.y.to_bits(),
        );
        if let Some(&entry) = self.entries.get(&key) {
            return Some(entry);
        }
        let outline = font.outline_glyph(g)?;
        let b = outline.px_bounds();
        let (w, h) = (b.width() as usize, b.height() as usize);
        if w == 0 || h == 0 {
            return None;
        }
        // This probe only submits fully visible glyphs.
        assert!(b.min.x >= 0. && b.min.y >= 0. && b.max.x <= 1280. && b.max.y <= 720.);
        let (u, v) = self.reserve(w, h);
        let mut mask = vec![0f32; w * h];
        outline.draw(|x, y, a| mask[y as usize * w + x as usize] = a);
        (gl.glTexSubImage2D)(
            TEXTURE_2D,
            0,
            u as i32,
            v as i32,
            w as i32,
            h as i32,
            RED,
            FLOAT,
            mask.as_ptr().cast(),
        );
        gl.check("atlas upload").unwrap();
        self.uploads += 1;
        let entry = ((b.min.x as usize, b.min.y as usize, w, h), u, v);
        self.entries.insert(key, entry);
        Some(entry)
    }
}

#[test]
fn atlas_wraps_rows_and_invalidates_old_slots() {
    let mut atlas = Atlas::default();
    assert_eq!(atlas.reserve(SIDE - 1, 12), (0, 0));
    assert_eq!(atlas.reserve(1, 4), (SIDE - 1, 0));
    assert_eq!(atlas.reserve(SIDE, SIDE - 12), (0, 12));
    atlas.entries.insert((0, 0, 0, 0), ((0, 0, 1, 1), 0, 0));
    assert_eq!(atlas.reserve(1, 1), (0, 0));
    assert!(atlas.entries.is_empty());
}

unsafe fn read(gl: &Gl) -> Vec<[u8; 4]> {
    let mut pixels = vec![[0; 4]; 1920 * 1080];
    (gl.glReadPixels)(
        0,
        0,
        1920,
        1080,
        RGBA,
        UNSIGNED_BYTE,
        pixels.as_mut_ptr().cast(),
    );
    gl.check("atlas readback").unwrap();
    pixels
}

/// Requires the parent's current 1080p pbuffer, default blending and unit 0.
pub(super) unsafe fn verify(gl: &Gl) {
    macro_rules! load {
        ($name:literal, $($arg:ty),+) => {{
            let addr = libc::dlsym(gl._library.0, $name.as_ptr());
            assert!(!addr.is_null(), "missing {:?}", $name);
            std::mem::transmute::<Ptr, unsafe extern "C" fn($($arg),+)>(addr)
        }};
    }
    let get_integer = load!(c"glGetIntegerv", u32, *mut i32);
    let blend = load!(c"glBlendFuncSeparate", u32, u32, u32, u32);
    let delete_textures = load!(c"glDeleteTextures", i32, *const u32);
    let delete_program = load!(c"glDeleteProgram", u32);
    let mut previous = [0; 3];
    for (name, value) in [0x8b8d, 0x8069, UNPACK_ROW_LENGTH]
        .into_iter()
        .zip(&mut previous)
    {
        get_integer(name, value);
    }
    let program = gl.program(TEXT).unwrap();
    (gl.glUseProgram)(program);
    let placement = (gl.glGetUniformLocation)(program, c"placement".as_ptr());
    let ink = (gl.glGetUniformLocation)(program, c"ink".as_ptr());
    assert!(placement >= 0 && ink >= 0);
    let mut texture = 0;
    (gl.glGenTextures)(1, &mut texture);
    (gl.glBindTexture)(TEXTURE_2D, texture);
    for param in [0x2800, 0x2801] {
        (gl.glTexParameteri)(TEXTURE_2D, param, 0x2600);
    }
    (gl.glPixelStorei)(UNPACK_ROW_LENGTH, 0);
    (gl.glTexImage2D)(
        TEXTURE_2D,
        0,
        0x822e,
        SIDE as i32,
        SIDE as i32,
        0,
        RED,
        FLOAT,
        null(),
    ); // R32F
    (gl.glEnable)(BLEND);
    blend(0x0302, 0x0303, 0, 1); // source over; preserve opaque alpha
    gl.check("atlas setup").unwrap();

    let font = FontRef::try_from_slice(include_bytes!("../../../assets/Lato-Bold.ttf")).unwrap();
    let scaled = font.as_scaled(42.5);
    let mut atlas = Atlas::default();
    for (pass, rgb) in [[245u8, 153, 51], [45, 198, 227]].into_iter().enumerate() {
        let mut expected = read(gl);
        let before = atlas.uploads;
        (gl.glUniform4i)(ink, rgb[0].into(), rgb[1].into(), rgb[2].into(), 0);
        let mut pen = 91.25;
        let mut covered = 0;
        for ch in "Ozma 5 – café gj".chars() {
            let mut g = scaled.scaled_glyph(ch);
            g.position = point(pen, 147.75);
            pen += scaled.h_advance(g.id) + 1.;
            if let Some((rect, u, v)) = atlas.lookup(gl, &font, g.clone()) {
                (gl.glUniform4i)(placement, rect.0 as i32, rect.1 as i32, u as i32, v as i32);
                gl.draw_ui(Damage::RESET.scissor(1, rect)).unwrap();
            }
            // Independent direct rasterization: expand each source pixel into
            // its 1 or 2 output samples per axis, without atlas or scissor math.
            if let Some(outline) = font.outline_glyph(g) {
                let origin = outline.px_bounds().min;
                outline.draw(|i, j, a| {
                    let x = origin.x as usize + i as usize;
                    let y = origin.y as usize + j as usize;
                    let span = |p: usize| {
                        let start = p + p.div_ceil(2);
                        start..start + 2 - p % 2
                    };
                    for row in span(y) {
                        for col in span(x) {
                            let pixel = &mut expected[(1079 - row) * 1920 + col];
                            for (dst, src) in pixel.iter_mut().zip(rgb) {
                                *dst = (src as f32 * a + *dst as f32 * (1. - a)) as u8;
                            }
                            covered += usize::from(a > 0.);
                        }
                    }
                });
            }
        }
        assert!(covered > 1000);
        let uploads = atlas.uploads - before;
        if pass == 0 {
            assert!(uploads > 1);
        } else {
            assert_eq!(uploads, 0);
        }
        let mut worst = 0;
        for (i, (actual, reference)) in read(gl).into_iter().zip(expected).enumerate() {
            assert_eq!(actual[3], reference[3]);
            for c in 0..3 {
                let error = actual[c].abs_diff(reference[c]);
                // Fixed-function blending can round both products, while
                // Canvas truncates the floating-point sum.
                assert!(error <= 2, "pixel {i}: {actual:?} vs {reference:?}");
                worst = worst.max(error);
            }
        }
        eprintln!(
            "glyph atlas pass {pass}: {uploads} uploads, {covered} samples, max RGB error {worst}"
        );
    }
    (gl.glDisable)(BLEND);
    blend(1, 0, 1, 0);
    (gl.glUseProgram)(previous[0] as u32);
    (gl.glBindTexture)(TEXTURE_2D, previous[1] as u32);
    (gl.glPixelStorei)(UNPACK_ROW_LENGTH, previous[2]);
    delete_textures(1, &texture);
    delete_program(program);
    gl.check("atlas teardown").unwrap();
}
