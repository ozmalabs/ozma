//! Mali's EGL_PLATFORM_DFB_MALI takes an IDirectFBSurface as its native window.
use std::ffi::{c_char, c_void, CStr};
use std::ptr::{null, null_mut};
use std::time::Instant;

type Ptr = *mut c_void;
const W: usize = 1280;
const H: usize = 720;
const TEXTURE_2D: u32 = 0x0de1;
const RGBA: u32 = 0x1908;
const UNSIGNED_BYTE: u32 = 0x1401;

struct Library(Ptr);

impl Library {
    unsafe fn load(path: &CStr, fallback: &CStr) -> Result<Self, String> {
        for name in [path, fallback] {
            let handle = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL);
            if !handle.is_null() {
                return Ok(Self(handle));
            }
        }
        Err(format!("cannot load {path:?} or {fallback:?}"))
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            libc::dlclose(self.0);
        }
    }
}

macro_rules! api {
    ($name:ident { $($symbol:ident($($arg:ty),*) $(-> $ret:ty)?;)* }) => {
        #[allow(non_snake_case)]
        struct $name {
            $($symbol: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
            _library: Library,
        }
        impl $name {
            unsafe fn load(lib: Library) -> Result<Self, String> {
                Ok(Self {
                    $($symbol: {
                        let ptr = libc::dlsym(lib.0, concat!(stringify!($symbol), "\0").as_ptr().cast());
                        if ptr.is_null() { return Err(format!("missing {}", stringify!($symbol))); }
                        std::mem::transmute::<Ptr, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(ptr)
                    },)*
                    _library: lib,
                })
            }
        }
    };
}

api!(Egl {
    eglGetProcAddress(*const c_char) -> Ptr;
    eglGetError() -> i32;
    eglInitialize(Ptr, *mut i32, *mut i32) -> u32;
    eglBindAPI(u32) -> u32;
    eglChooseConfig(Ptr, *const i32, *mut Ptr, i32, *mut i32) -> u32;
    eglGetConfigAttrib(Ptr, Ptr, i32, *mut i32) -> u32;
    eglCreateContext(Ptr, Ptr, Ptr, *const i32) -> Ptr;
    eglCreateWindowSurface(Ptr, Ptr, Ptr, *const i32) -> Ptr;
    eglQuerySurface(Ptr, Ptr, i32, *mut i32) -> u32;
    eglMakeCurrent(Ptr, Ptr, Ptr, Ptr) -> u32;
    eglGetCurrentContext() -> Ptr;
    eglSwapBuffers(Ptr, Ptr) -> u32;
    eglDestroySurface(Ptr, Ptr) -> u32;
    eglDestroyContext(Ptr, Ptr) -> u32;
    eglTerminate(Ptr) -> u32;
    eglReleaseThread() -> u32;
});

api!(Gl {
    glGetError() -> u32;
    glGetString(u32) -> *const c_char;
    glCreateShader(u32) -> u32;
    glShaderSource(u32, i32, *const *const c_char, *const i32);
    glCompileShader(u32);
    glGetShaderiv(u32, u32, *mut i32);
    glGetShaderInfoLog(u32, i32, *mut i32, *mut c_char);
    glCreateProgram() -> u32;
    glAttachShader(u32, u32);
    glDeleteShader(u32);
    glLinkProgram(u32);
    glGetProgramiv(u32, u32, *mut i32);
    glGetProgramInfoLog(u32, i32, *mut i32, *mut c_char);
    glUseProgram(u32);
    glViewport(i32, i32, i32, i32);
    glDisable(u32);
    glGenTextures(i32, *mut u32);
    glBindTexture(u32, u32);
    glTexParameteri(u32, u32, i32);
    glTexImage2D(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void);
    glTexStorage3D(u32, i32, u32, i32, i32, i32);
    glTexSubImage3D(u32, i32, i32, i32, i32, i32, i32, i32, u32, u32, *const c_void);
    glPixelStorei(u32, i32);
    glTexSubImage2D(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void);
    glDrawArrays(u32, i32, i32);
    glReadPixels(i32, i32, i32, i32, u32, u32, Ptr);
});

impl Egl {
    unsafe fn check(&self, ok: bool, step: &str) -> Result<(), String> {
        if ok {
            Ok(())
        } else {
            Err(format!("{step}: EGL {:#x}", (self.eglGetError)()))
        }
    }

    unsafe fn config(&self, d: Ptr) -> Result<Ptr, String> {
        // EGL_WINDOW_BIT, EGL_OPENGL_ES3_BIT_KHR, RGB888. Prefer alpha 8.
        let attrs = [
            0x3033, 4, 0x3040, 0x40, 0x3024, 8, 0x3023, 8, 0x3022, 8, 0x3038,
        ];
        let mut choices = [null_mut(); 32];
        let mut count = 0;
        self.check(
            (self.eglChooseConfig)(d, attrs.as_ptr(), choices.as_mut_ptr(), 32, &mut count) == 1,
            "eglChooseConfig",
        )?;
        let mut opaque = None;
        for &cfg in choices.iter().take(count.max(0) as usize) {
            let mut bits = [0; 4];
            for (i, value) in bits.iter_mut().enumerate() {
                self.check(
                    (self.eglGetConfigAttrib)(d, cfg, 0x3024 - i as i32, value) == 1,
                    "eglGetConfigAttrib",
                )?;
            }
            match bits {
                [8, 8, 8, 8] => return Ok(cfg),
                [8, 8, 8, 0] => opaque = Some(cfg),
                _ => (),
            }
        }
        opaque.ok_or_else(|| "no RGB888 GLES3 window config".into())
    }
}

// Fullscreen triangle. Integer coordinates reproduce the CPU's [a,a,b]
// expansion exactly. Little-endian ARGB words arrive as B,G,R,A bytes.
const VERTEX: &CStr = c"#version 300 es
void main() {
    vec2 p = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}";
const FRAGMENT: &CStr = c"#version 300 es
precision highp float;
precision highp int;
uniform highp sampler2D image_tex;
out vec4 color;
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy);
    p.y = 1079 - p.y;
    color = vec4(texelFetch(image_tex, (p * 2) / 3, 0).bgr, 1.0);
}";

const ARRAY: u32 = 0x8c1a;
const PQ_FRAGMENT: &CStr = c"#version 300 es
precision highp float;
precision highp int;
uniform highp usampler2DArray planes;
out vec4 color;
void main() {
    ivec2 p = ivec2(gl_FragCoord.xy);
    p.y = 1079 - p.y;
    p = (p * 2) / 3;
    vec3 pq = vec3(texelFetch(planes, ivec3(p,2),0).r,
                   texelFetch(planes, ivec3(p,0),0).r,
                   texelFetch(planes, ivec3(p,1),0).r) / 1023.0;
    vec3 a = pow(pq, vec3(32.0/2523.0));
    vec3 linear = pow(max(a - 3424.0/4096.0, 0.0) /
        (2413.0/128.0 - 2392.0/128.0*a), vec3(16384.0/2610.0)) * (10000.0/203.0);
    vec3 rgb = mat3(1.660491,-0.12455048,-0.01815076,
                   -0.5876411,1.1328999,-0.1005789,
                   -0.07284986,-0.00834942,1.1187297) * linear;
    float peak = max(rgb.r,max(rgb.g,rgb.b));
    if (peak > 0.5) rgb *= (1.0 - 0.25/peak)/peak;
    rgb = clamp(rgb,0.0,1.0);
    color = vec4(mix(1.055*pow(rgb,vec3(1.0/2.4))-0.055,12.92*rgb,
                     lessThanEqual(rgb,vec3(0.0031308))),1.0);
}";

impl Gl {
    unsafe fn check(&self, step: &str) -> Result<(), String> {
        match (self.glGetError)() {
            0 => Ok(()),
            code => Err(format!("{step}: GL {code:#x}")),
        }
    }

    unsafe fn program(&self, fragment: &CStr) -> Result<u32, String> {
        let program = (self.glCreateProgram)();
        let mut status = 0;
        let mut log = [0 as c_char; 1025];
        for (kind, source) in [(0x8b31, VERTEX), (0x8b30, fragment)] {
            let shader = (self.glCreateShader)(kind);
            (self.glShaderSource)(shader, 1, &source.as_ptr(), null());
            (self.glCompileShader)(shader);
            (self.glGetShaderiv)(shader, 0x8b81, &mut status);
            self.check("compile shader")?;
            if status != 1 {
                (self.glGetShaderInfoLog)(shader, 1024, null_mut(), log.as_mut_ptr());
                return Err(format!(
                    "shader {kind:#x}: {:?}",
                    CStr::from_ptr(log.as_ptr())
                ));
            }
            (self.glAttachShader)(program, shader);
            (self.glDeleteShader)(shader);
        }
        (self.glLinkProgram)(program);
        (self.glGetProgramiv)(program, 0x8b82, &mut status);
        self.check("link program")?;
        if status != 1 {
            (self.glGetProgramInfoLog)(program, 1024, null_mut(), log.as_mut_ptr());
            return Err(format!("program link: {:?}", CStr::from_ptr(log.as_ptr())));
        }
        Ok(program)
    }

    unsafe fn setup(&self) -> Result<u32, String> {
        let renderer = (self.glGetString)(0x1f01);
        if renderer.is_null() {
            return Err("missing GL_RENDERER".into());
        }
        eprintln!("EGL GPU: {}", CStr::from_ptr(renderer).to_string_lossy());
        let program = self.program(FRAGMENT)?;
        (self.glUseProgram)(program);
        (self.glViewport)(0, 0, 1920, 1080);
        (self.glDisable)(0x0bd0); // GL_DITHER
                                  // The fresh context and sampler uniform both default to texture unit 0.
        let mut texture = 0;
        (self.glGenTextures)(1, &mut texture);
        (self.glBindTexture)(TEXTURE_2D, texture);
        for param in [0x2800, 0x2801] {
            (self.glTexParameteri)(TEXTURE_2D, param, 0x2600); // GL_NEAREST
        }
        (self.glTexImage2D)(
            TEXTURE_2D,
            0,
            0x8058,
            W as i32,
            H as i32,
            0,
            RGBA,
            UNSIGNED_BYTE,
            null(),
        );
        (self.glPixelStorei)(0x0cf2, W as i32); // GL_UNPACK_ROW_LENGTH in pixels
        self.check("texture setup")?;
        Ok(program)
    }

    unsafe fn draw_pq(&self, cached: &mut Option<u32>, bytes: &[u8]) -> Result<(), String> {
        if bytes.len() != W * H * 6 {
            return Err("expected 1280x720 gbrp10le".into());
        }
        let program = match *cached {
            Some(id) => id,
            None => {
                let id = self.program(PQ_FRAGMENT)?;
                let mut texture = 0;
                (self.glGenTextures)(1, &mut texture);
                (self.glBindTexture)(ARRAY, texture);
                for param in [0x2800, 0x2801] {
                    (self.glTexParameteri)(ARRAY, param, 0x2600);
                }
                // GL_R16UI, one slice per full-resolution G/B/R plane.
                (self.glTexStorage3D)(ARRAY, 1, 0x8234, W as i32, H as i32, 3);
                self.check("PQ texture setup")?;
                *cached = Some(id);
                id
            }
        };
        (self.glUseProgram)(program);
        (self.glTexSubImage3D)(
            ARRAY,
            0,
            0,
            0,
            0,
            W as i32,
            H as i32,
            3,
            0x8d94,
            0x1403,
            bytes.as_ptr().cast(),
        );
        self.check("PQ upload")?;
        (self.glDrawArrays)(4, 0, 3);
        self.check("PQ draw")
    }

    unsafe fn verify(&self, pixels: &[u32]) -> Result<(), String> {
        for (x, y) in [
            (0, 0),
            (1919, 1079),
            (1, 2),
            (241, 179),
            (715, 509),
            (960, 540),
            (1631, 897),
            (19, 1051),
        ] {
            let mut actual = [0u8; 4];
            (self.glReadPixels)(
                x,
                1079 - y,
                1,
                1,
                RGBA,
                UNSIGNED_BYTE,
                actual.as_mut_ptr().cast(),
            );
            self.check("readback")?;
            let [_, r, g, b] =
                pixels[(y * 2 / 3) as usize * W + (x * 2 / 3) as usize].to_be_bytes();
            if actual != [r, g, b, 255] {
                return Err(format!(
                    "EGL verify ({x},{y}): {actual:?}, expected [{r}, {g}, {b}, 255]"
                ));
            }
        }
        eprintln!("EGL first-frame samples verified");
        Ok(())
    }
}

pub(super) struct Presenter {
    ui_program: u32,
    pq_program: Option<u32>,
    gl: Gl,
    egl: Egl,
    display: Ptr,
    window: Ptr,
    context: Ptr,
    first: bool,
    stats: bool,
    verify: bool,
}

impl Presenter {
    /// # Safety
    /// Keep the live DirectFB surface and its window alive until this is dropped.
    /// This thread and the Mali EGL display must be dedicated to the presenter.
    pub(super) unsafe fn open(surface: *mut std::ffi::c_void) -> Result<Self, String> {
        if surface.is_null() || cfg!(target_endian = "big") {
            return Err("expected a DirectFB surface and little-endian pixels".into());
        }
        let egl = Egl::load(Library::load(c"/vendor/lib/libEGL.so", c"libEGL.so.1")?)?;
        let gl = Gl::load(Library::load(
            c"/vendor/lib/libGLESv2.so",
            c"libGLESv2.so.2",
        )?)?;
        if !(egl.eglGetCurrentContext)().is_null() {
            return Err("thread already has an EGL context".into());
        }
        let mut p = Self {
            ui_program: 0,
            pq_program: None,
            gl,
            egl,
            display: null_mut(),
            window: null_mut(),
            context: null_mut(),
            first: true,
            stats: std::env::var_os("OZMA_DFB_STATS").is_some(),
            verify: std::env::var_os("OZMA_EGL_VERIFY").is_some(),
        };
        let e = &p.egl;
        let name = c"eglGetPlatformDisplayEXT";
        let mut addr = (e.eglGetProcAddress)(name.as_ptr());
        if addr.is_null() {
            addr = libc::dlsym(e._library.0, name.as_ptr());
        }
        if addr.is_null() {
            return Err("missing eglGetPlatformDisplayEXT".into());
        }
        let platform: unsafe extern "C" fn(u32, Ptr, *const i32) -> Ptr = std::mem::transmute(addr);
        let d = platform(0x3ff1, null_mut(), null());
        e.check(!d.is_null(), "EGL_PLATFORM_DFB_MALI")?;
        e.check(
            (e.eglInitialize)(d, null_mut(), null_mut()) == 1,
            "eglInitialize",
        )?;
        p.display = d;
        e.check((e.eglBindAPI)(0x30a0) == 1, "eglBindAPI GLES")?;
        let cfg = e.config(d)?;
        p.context = (e.eglCreateContext)(d, cfg, null_mut(), [0x3098, 3, 0x3038].as_ptr());
        e.check(!p.context.is_null(), "eglCreateContext")?;
        p.window = (e.eglCreateWindowSurface)(d, cfg, surface, null());
        e.check(!p.window.is_null(), "eglCreateWindowSurface")?;
        for (attr, expected) in [(0x3057, 1920), (0x3056, 1080)] {
            let mut size = 0;
            e.check(
                (e.eglQuerySurface)(d, p.window, attr, &mut size) == 1,
                "eglQuerySurface",
            )?;
            if size != expected {
                return Err(format!("EGL dimension {size}, expected {expected}"));
            }
        }
        e.check(
            (e.eglMakeCurrent)(d, p.window, p.window, p.context) == 1,
            "eglMakeCurrent",
        )?;
        p.ui_program = p.gl.setup()?;
        Ok(p)
    }

    pub(super) fn present_pq(&mut self, bytes: &[u8]) -> Result<(), String> {
        unsafe {
            if (self.egl.eglGetCurrentContext)() != self.context {
                return Err("EGL context no longer current".into());
            }
            self.gl.draw_pq(&mut self.pq_program, bytes)?;
            (self.gl.glUseProgram)(self.ui_program);
            self.egl.check(
                (self.egl.eglSwapBuffers)(self.display, self.window) == 1,
                "PQ swap",
            )
        }
    }

    pub(super) fn present(
        &mut self,
        pixels: &[u32],
        region: (usize, usize, usize, usize),
    ) -> Result<(), String> {
        let (x, y, w, h) = region;
        if pixels.len() != W * H || x > W || y > H || w > W - x || h > H - y {
            return Err("invalid EGL canvas or damage rectangle".into());
        }
        let (x, y, w, h) = if self.first { (0, 0, W, H) } else { region };
        if w == 0 || h == 0 {
            return Ok(());
        }
        let g = &self.gl;
        let start = Instant::now();
        unsafe {
            if (self.egl.eglGetCurrentContext)() != self.context {
                return Err("EGL context no longer current".into());
            }
            (g.glTexSubImage2D)(
                TEXTURE_2D,
                0,
                x as i32,
                y as i32,
                w as i32,
                h as i32,
                RGBA,
                UNSIGNED_BYTE,
                pixels[y * W + x..].as_ptr().cast(),
            );
            g.check("upload")?;
            let uploaded = Instant::now();
            // Only the texture persists across swaps. Cover the entire back buffer.
            (g.glDrawArrays)(4, 0, 3);
            g.check("draw")?;
            let drawn = Instant::now();
            if self.first && self.verify {
                g.verify(pixels)?;
            }
            let swap = Instant::now();
            self.egl.check(
                (self.egl.eglSwapBuffers)(self.display, self.window) == 1,
                "eglSwapBuffers",
            )?;
            self.first = false;
            if self.stats {
                eprintln!(
                    "EGL upload_us={} draw_us={} swap_us={} pixels={}",
                    (uploaded - start).as_micros(),
                    (drawn - uploaded).as_micros(),
                    swap.elapsed().as_micros(),
                    w * h
                );
            }
        }
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
#[test]
#[ignore = "requires Mesa surfaceless EGL; see MEDIA.md"]
fn offscreen_pq() {
    unsafe {
        let egl = Egl::load(Library::load(c"libEGL.so.1", c"libEGL.so.1").unwrap()).unwrap();
        let gl = Gl::load(Library::load(c"libGLESv2.so.2", c"libGLESv2.so.2").unwrap()).unwrap();
        let address = (egl.eglGetProcAddress)(c"eglGetPlatformDisplayEXT".as_ptr());
        assert!(!address.is_null());
        let display: unsafe extern "C" fn(u32, Ptr, *const i32) -> Ptr =
            std::mem::transmute(address);
        let d = display(0x31dd, null_mut(), null()); // EGL_PLATFORM_SURFACELESS_MESA
        assert!(!d.is_null());
        assert_eq!((egl.eglInitialize)(d, null_mut(), null_mut()), 1);
        let mut p = Presenter {
            gl,
            egl,
            display: d,
            window: null_mut(),
            context: null_mut(),
            ui_program: 0,
            pq_program: None,
            first: true,
            stats: false,
            verify: false,
        };
        let e = &p.egl;
        assert_eq!((e.eglBindAPI)(0x30a0), 1);
        let attrs = [
            0x3033, 1, 0x3040, 0x40, 0x3024, 8, 0x3023, 8, 0x3022, 8, 0x3021, 8, 0x3038,
        ];
        let mut cfg = null_mut();
        let mut count = 0;
        assert_eq!(
            (e.eglChooseConfig)(d, attrs.as_ptr(), &mut cfg, 1, &mut count),
            1
        );
        assert_eq!(count, 1);
        p.context = (e.eglCreateContext)(d, cfg, null_mut(), [0x3098, 3, 0x3038].as_ptr());
        let address = libc::dlsym(e._library.0, c"eglCreatePbufferSurface".as_ptr());
        assert!(!address.is_null());
        let create: unsafe extern "C" fn(Ptr, Ptr, *const i32) -> Ptr =
            std::mem::transmute(address);
        p.window = create(d, cfg, [0x3057, 1920, 0x3056, 1080, 0x3038].as_ptr());
        assert!(!p.context.is_null() && !p.window.is_null());
        assert_eq!((e.eglMakeCurrent)(d, p.window, p.window, p.context), 1);
        p.ui_program = p.gl.setup().unwrap();
        let mut bytes = vec![0u8; W * H * 6];
        let mut expected = vec![0u32; W * H];
        let mut actual = vec![0u8; 1920 * 1080 * 4];
        for pass in 0..2 {
            for (i, sample) in bytes.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let offset = if pass == 0 {
                    0
                } else {
                    i / (W * H) * 171 + i / W
                };
                sample.copy_from_slice(&(((i + offset) % 1024) as u16).to_le_bytes());
            }
            crate::media::picture::preview(&bytes, &mut expected);
            p.gl.draw_pq(&mut p.pq_program, &bytes).unwrap();
            (p.gl.glReadPixels)(
                0,
                0,
                1920,
                1080,
                RGBA,
                UNSIGNED_BYTE,
                actual.as_mut_ptr().cast(),
            );
            p.gl.check("offscreen readback").unwrap();
            let mut worst = 0;
            for (i, pixel) in actual.as_chunks::<4>().0.iter().enumerate() {
                let index = (1079 - i / 1920) * 2 / 3 * W + i % 1920 * 2 / 3;
                let argb = expected[index].to_be_bytes();
                for c in 0..3 {
                    worst = worst.max(pixel[c].abs_diff(argb[c + 1]));
                }
            }
            eprintln!("PQ pass {pass}: maximum SDR code error {worst}");
            assert!(worst <= 2);
        }
        p.present_pq(&bytes).unwrap();
        p.verify = true;
        p.present(&expected, (0, 0, W, H)).unwrap();
    }
}

impl Drop for Presenter {
    fn drop(&mut self) {
        // Also handles partial initialization. The unshared context owns all GL
        // objects; Rust drops the library handles only after this method returns.
        unsafe {
            let e = &self.egl;
            let d = self.display;
            if !d.is_null() {
                if !self.context.is_null() && (e.eglGetCurrentContext)() == self.context {
                    (e.eglMakeCurrent)(d, null_mut(), null_mut(), null_mut());
                }
                if !self.window.is_null() {
                    (e.eglDestroySurface)(d, self.window);
                }
                if !self.context.is_null() {
                    (e.eglDestroyContext)(d, self.context);
                }
                (e.eglTerminate)(d);
            }
            (e.eglReleaseThread)();
        }
    }
}
