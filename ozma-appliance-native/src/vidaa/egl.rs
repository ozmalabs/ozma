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

impl Gl {
    unsafe fn check(&self, step: &str) -> Result<(), String> {
        match (self.glGetError)() {
            0 => Ok(()),
            code => Err(format!("{step}: GL {code:#x}")),
        }
    }

    unsafe fn setup(&self) -> Result<(), String> {
        let renderer = (self.glGetString)(0x1f01);
        if renderer.is_null() {
            return Err("missing GL_RENDERER".into());
        }
        eprintln!("EGL GPU: {}", CStr::from_ptr(renderer).to_string_lossy());
        let program = (self.glCreateProgram)();
        let mut status = 0;
        let mut log = [0 as c_char; 1025];
        for (kind, source) in [(0x8b31, VERTEX), (0x8b30, FRAGMENT)] {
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
        self.check("texture setup")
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
        p.gl.setup()?;
        Ok(p)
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
