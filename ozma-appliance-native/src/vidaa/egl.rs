//! Mali's EGL_PLATFORM_DFB_MALI takes an IDirectFBSurface as its native window.
#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod glyph_atlas;
use std::ffi::{c_char, c_void, CStr};
use std::ptr::{null, null_mut};
use std::time::Instant;

type Ptr = *mut c_void;
const W: usize = 1280;
const H: usize = 720;
const TEXTURE_2D: u32 = 0x0de1;
const RGBA: u32 = 0x1908;
const UNSIGNED_BYTE: u32 = 0x1401;
const SCISSOR_TEST: u32 = 0x0c11;
type Rect = (usize, usize, usize, usize);
const FULL: Rect = (0, 0, W, H);
const OUTPUT: Rect = (0, 0, 1920, 1080);

fn union((x, y, w, h): Rect, (a, b, c, d): Rect) -> Rect {
    let left = x.min(a);
    let top = y.min(b);
    (
        left,
        top,
        (x + w).max(a + c) - left,
        (y + h).max(b + d) - top,
    )
}

// Age N needs this change plus the previous N-1 successful swaps. Full
// sentinels prevent reuse across startup or a switch back from PQ video.
struct Damage([Rect; 3]);

impl Damage {
    const RESET: Self = Self([FULL; 3]);

    fn record(&mut self, region: Rect) {
        self.0.rotate_right(1);
        self.0[0] = region;
    }

    fn scissor(&self, age: i32, (x, y, w, h): Rect) -> Rect {
        if age < 1 || age as usize > self.0.len() + 1 {
            return OUTPUT;
        }
        let (left, top, width, height) = self.0[..age as usize - 1]
            .iter()
            .copied()
            .fold((x, y, w, h), union);
        let (right, bottom) = (left + width, top + height);
        // Invert floor(p * 2 / 3) at both exclusive boundaries, then
        // convert top-down canvas coordinates to GL's bottom-left origin.
        let scale = |v: usize| (v * 3).div_ceil(2);
        (
            scale(left),
            1080 - scale(bottom),
            scale(right) - scale(left),
            scale(bottom) - scale(top),
        )
    }
}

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
    eglQueryString(Ptr, i32) -> *const c_char;
    eglMakeCurrent(Ptr, Ptr, Ptr, Ptr) -> u32;
    eglGetCurrentContext() -> Ptr;
    eglSwapBuffers(Ptr, Ptr) -> u32;
    eglDestroySurface(Ptr, Ptr) -> u32;
    eglDestroyContext(Ptr, Ptr) -> u32;
    eglTerminate(Ptr) -> u32;
    eglReleaseThread() -> u32;
});

api!(Gl {
    glFinish();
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
    glGetUniformLocation(u32, *const c_char) -> i32;
    glUniform4i(i32,i32,i32,i32,i32);
    glViewport(i32, i32, i32, i32);
    glDisable(u32);
    glEnable(u32);
    glScissor(i32, i32, i32, i32);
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
    unsafe fn supports_buffer_age(&self, d: Ptr) -> bool {
        let extensions = (self.eglQueryString)(d, 0x3055); // EGL_EXTENSIONS
        !extensions.is_null()
            && CStr::from_ptr(extensions)
                .to_bytes()
                .split(|&b| b == b' ')
                .any(|ext| ext == b"EGL_EXT_buffer_age")
    }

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

// Replay the rounded ring over the retained texture. Work in integer canvas
// coordinates to match Canvas::rect at every 3:2 scaling boundary.
const RING: &CStr = c"#version 300 es
precision highp float;
precision highp int;
uniform highp sampler2D image_tex;
uniform ivec4 bounds;
uniform ivec4 style;
out vec4 color;
bool inside(ivec2 p, ivec2 size, int radius) {
    int r=min(radius,min(size.x,size.y)/2);
    ivec2 d=min(p,size-1-p);
    ivec2 q=max(ivec2(0),ivec2(r)-d);
    return min(d.x,d.y)>=0 && q.x*q.x+q.y*q.y<=r*r;
}
void main(){
    ivec2 p=ivec2(gl_FragCoord.xy);
    p.y=1079-p.y;
    p=(p*2)/3;
    ivec2 pos=p-bounds.xy;
    vec3 base=texelFetch(image_tex,p,0).bgr;
    if(inside(pos,bounds.zw,style.x) && !inside(pos-4,bounds.zw-8,style.y)) {
        base=vec3(ivec3(style.z>>16,style.z>>8,style.z)&ivec3(255))/255.0;
    }
    color=vec4(base,1.0);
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
    unsafe fn ring_program(&self) -> Result<(u32, i32, i32), String> {
        let id = self.program(RING)?;
        let bounds = (self.glGetUniformLocation)(id, c"bounds".as_ptr());
        let style = (self.glGetUniformLocation)(id, c"style".as_ptr());
        if bounds < 0 || style < 0 {
            return Err("Missing focus uniforms".into());
        }
        Ok((id, bounds, style))
    }

    unsafe fn draw_ring(
        &self,
        (program, bounds, style): (u32, i32, i32),
        (x, y, w, h): Rect,
        outer: usize,
        inner: usize,
        rgb: u32,
    ) -> Result<(), String> {
        // The simple base pass covers the unknown back buffer. Restrict the
        // more expensive rounded-distance shader to the focused card.
        self.draw_ui(OUTPUT)?;
        (self.glUseProgram)(program);
        (self.glUniform4i)(bounds, x as i32, y as i32, w as i32, h as i32);
        (self.glUniform4i)(style, outer as i32, inner as i32, rgb as i32, 0);
        self.draw_ui(Damage::RESET.scissor(1, (x, y, w, h)))
    }

    unsafe fn draw_ui(&self, rect: Rect) -> Result<(), String> {
        if rect != OUTPUT {
            let (x, y, w, h) = rect;
            (self.glScissor)(x as i32, y as i32, w as i32, h as i32);
            (self.glEnable)(SCISSOR_TEST);
        }
        (self.glDrawArrays)(4, 0, 3);
        if rect != OUTPUT {
            (self.glDisable)(SCISSOR_TEST);
        }
        self.check("draw")
    }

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
    ring: Option<(u32, i32, i32)>,
    ui_program: u32,
    pq_program: Option<u32>,
    gl: Gl,
    egl: Egl,
    display: Ptr,
    window: Ptr,
    context: Ptr,
    first: bool,
    buffer_age: bool,
    damage: Option<Damage>,
    stats: bool,
    profile: bool,
    finish: bool,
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
            ring: None,
            ui_program: 0,
            pq_program: None,
            gl,
            egl,
            display: null_mut(),
            window: null_mut(),
            context: null_mut(),
            first: true,
            buffer_age: false,
            damage: None,
            stats: std::env::var_os("OZMA_DFB_STATS").is_some(),
            profile: std::env::var("OZMA_GPU_PROFILE").as_deref() == Ok("1"),
            finish: std::env::var("OZMA_GPU_FINISH").as_deref() == Ok("1"),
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
        if std::env::var("OZMA_GPU_RING").as_deref() != Ok("0") {
            match p.gl.ring_program() {
                Ok(ring) => p.ring = Some(ring),
                Err(e) => eprintln!("GPU focus disabled: {e}"),
            }
        }
        // Opt in until the TV's buffer age reporting and tile load costs
        // have been checked on hardware. The normal full draw stays intact.
        if std::env::var("OZMA_EGL_BUFFER_AGE").as_deref() == Ok("1") {
            p.buffer_age = e.supports_buffer_age(d);
            eprintln!("EGL buffer age enabled={}", p.buffer_age);
        }
        Ok(p)
    }

    // CPU API durations. Only the explicit diagnostic barrier waits for GL
    // completion; keep optional first-frame readback outside all four stages.
    unsafe fn swap_ui(
        &self,
        kind: &str,
        upload_us: u128,
        draw_us: u128,
        bytes: u64,
        verify: Option<&[u32]>,
    ) -> Result<u128, String> {
        let finish = self.profile && self.finish;
        let wait_us = if finish {
            let start = Instant::now();
            (self.gl.glFinish)();
            let us = start.elapsed().as_micros();
            self.gl.check("glFinish")?;
            us
        } else {
            0
        };
        if let Some(pixels) = verify {
            self.gl.verify(pixels)?;
        }
        let start = (self.profile || self.stats).then(Instant::now);
        let ok = (self.egl.eglSwapBuffers)(self.display, self.window) == 1;
        let swap_us = start.map_or(0, |t| t.elapsed().as_micros());
        self.egl.check(ok, "eglSwapBuffers")?;
        if self.profile {
            eprintln!(
                r#"gpu-stage {{"kind":"{kind}","upload_us":{upload_us},"draw_us":{draw_us},"wait_us":{wait_us},"swap_us":{swap_us},"bytes":{bytes},"finish":{finish}}}"#
            );
        }
        Ok(swap_us)
    }

    pub(super) fn pulse(
        &mut self,
        rect: Rect,
        outer: usize,
        inner: usize,
        rgb: u32,
    ) -> Result<bool, String> {
        let Some(ring) = self.ring else {
            return Ok(false);
        };
        if self.first {
            return Ok(false);
        }
        self.damage = None;
        unsafe {
            if (self.egl.eglGetCurrentContext)() != self.context {
                return Err("EGL context lost".into());
            }
            let start = self.profile.then(Instant::now);
            let draw = self.gl.draw_ring(ring, rect, outer, inner, rgb);
            (self.gl.glUseProgram)(self.ui_program);
            draw?;
            let draw_us = start.map_or(0, |t| t.elapsed().as_micros());
            self.swap_ui("pulse", 0, draw_us, 0, None)?;
        }
        Ok(true)
    }

    pub(super) fn present_pq(&mut self, bytes: &[u8]) -> Result<(), String> {
        // Even an age-one buffer now contains video, not the retained UI.
        self.damage = None;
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
        self.present_regions(pixels, &[region])
    }

    pub(super) fn present_regions(
        &mut self,
        pixels: &[u32],
        regions: &[Rect],
    ) -> Result<(), String> {
        // Validate the entire batch before changing the retained texture.
        if pixels.len() != W * H
            || regions
                .iter()
                .any(|&(x, y, w, h)| x > W || y > H || w > W - x || h > H - y)
        {
            return Err("invalid EGL canvas or damage rectangle".into());
        }
        let regions = if self.first { &[FULL][..] } else { regions };
        let uploads = regions
            .iter()
            .copied()
            .filter(|&(_, _, w, h)| w != 0 && h != 0);
        let Some(region) = uploads.clone().reduce(union) else {
            return Ok(());
        };
        let g = &self.gl;
        let start = self.stats.then(Instant::now);
        unsafe {
            if (self.egl.eglGetCurrentContext)() != self.context {
                return Err("EGL context no longer current".into());
            }
            let mut age = 0;
            if self.buffer_age
                && self.damage.is_some()
                && region != FULL
                && (self.egl.eglQuerySurface)(self.display, self.window, 0x313d, &mut age) != 1
            {
                eprintln!(
                    "EGL buffer age query failed ({:#x}); disabling partial draws",
                    (self.egl.eglGetError)()
                );
                self.buffer_age = false;
                age = 0;
            }
            let clip = self
                .damage
                .as_ref()
                .map_or(OUTPUT, |d| d.scissor(age, region));
            let timed = self.stats || self.profile;
            let queried = timed.then(Instant::now);
            let mut count = 0u64;
            for (x, y, w, h) in uploads {
                count += (w * h) as u64;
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
            }
            g.check("upload")?;
            let uploaded = timed.then(Instant::now);
            g.draw_ui(clip)?;
            let draw_us = uploaded.map_or(0, |t| t.elapsed().as_micros());
            let upload_us = uploaded
                .zip(queried)
                .map_or(0, |(end, start)| (end - start).as_micros());
            let swap_us = self.swap_ui(
                "ui",
                upload_us,
                draw_us,
                count * 4,
                (self.first && self.verify).then_some(pixels),
            )?;
            if self.buffer_age {
                match &mut self.damage {
                    Some(damage) => damage.record(region),
                    None => self.damage = Some(Damage::RESET),
                }
            }
            self.first = false;
            if let Some((start, queried)) = start.zip(queried) {
                eprintln!(
                    "EGL upload_us={} draw_us={} swap_us={} pixels={} age={} draw_pixels={} prepare_us={}",
                    upload_us,
                    draw_us,
                    swap_us,
                    count,
                    age,
                    clip.2 * clip.3,
                    (queried - start).as_micros()
                );
            }
        }
        Ok(())
    }
}

#[test]
fn buffer_age_replays_only_known_swaps() {
    let mut damage = Damage::RESET;
    let current = (4, 6, 2, 2);
    assert_eq!(damage.scissor(1, current), (6, 1068, 3, 3));
    assert_eq!(damage.scissor(2, current), OUTPUT);
    damage.record((0, 0, 1, 1));
    damage.record((8, 10, 2, 2));
    damage.record((2, 4, 2, 2));
    assert_eq!(damage.scissor(2, current), (3, 1068, 6, 6));
    assert_eq!(damage.scissor(3, current), (3, 1062, 12, 12));
    assert_eq!(damage.scissor(4, current), (0, 1062, 15, 18));
    for age in [-1, 0, 5, i32::MAX] {
        assert_eq!(damage.scissor(age, current), OUTPUT);
    }
    damage.record(FULL);
    assert_eq!(damage.scissor(2, current), OUTPUT);
}

#[test]
fn scissor_matches_shader_at_every_output_coordinate() {
    for x in 0..1920 {
        let src = x * 2 / 3;
        let (left, _, width, _) = Damage::RESET.scissor(1, (src, 0, 1, H));
        assert!((left..left + width).contains(&x));
        assert_eq!(left * 2 / 3, src);
        assert_eq!((left + width - 1) * 2 / 3, src);
    }
    for y in 0..1080 {
        let src = (1079 - y) * 2 / 3;
        let (_, bottom, _, height) = Damage::RESET.scissor(1, (0, src, W, 1));
        assert!((bottom..bottom + height).contains(&y));
        assert_eq!((1079 - bottom) * 2 / 3, src);
        assert_eq!((1080 - bottom - height) * 2 / 3, src);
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
            ring: None,
            ui_program: 0,
            pq_program: None,
            first: true,
            buffer_age: false,
            damage: None,
            stats: false,
            profile: true,
            finish: false,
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
        p.present_regions(&expected, &[(1, 1, 1, 1)]).unwrap(); // first must upload FULL
                                                                // A single-buffer pbuffer preserves the last draw. Simulate an age
                                                                // of one and compare every pixel after strided, odd-edged updates.
        unsafe extern "C" fn age_one(_: Ptr, _: Ptr, _: i32, age: *mut i32) -> u32 {
            *age = 1;
            1
        }
        p.egl.eglQuerySurface = age_one;
        p.buffer_age = true;
        p.damage = Some(Damage::RESET);
        for (x, y, w, h) in [(1, 3, 7, 5), (W - 3, H - 4, 3, 4)] {
            for row in y..y + h {
                expected[row * W + x..row * W + x + w].fill(0xff123400 | row as u32);
            }
            p.present(&expected, (x, y, w, h)).unwrap();
        }
        // Poison the gap: neither a rejected batch nor a bounding-box
        // upload may change this texel. The draw must cover both updates.
        let mut source = expected.clone();
        source[20 * W + 20] ^= 0xffffff;
        assert!(p
            .present_regions(&source, &[(20, 20, 1, 1), (usize::MAX, 0, 1, 1)])
            .is_err());
        let batch = [(7, 9, 3, 5), (W, H, 0, 0), (37, 41, 2, 3)];
        for (x, y, w, h) in batch {
            for row in y..y + h {
                let range = row * W + x..row * W + x + w;
                source[range.clone()].fill(0xffabcdef);
                expected[range].fill(0xffabcdef);
            }
        }
        p.finish = true;
        p.present_regions(&source, &batch).unwrap();
        assert_eq!(
            p.damage.as_ref().unwrap().0,
            [(7, 9, 32, 35), (W - 3, H - 4, 3, 4), (1, 3, 7, 5)]
        );
        (p.gl.glReadPixels)(
            0,
            0,
            1920,
            1080,
            RGBA,
            UNSIGNED_BYTE,
            actual.as_mut_ptr().cast(),
        );
        p.gl.check("partial UI readback").unwrap();
        for (i, pixel) in actual.as_chunks::<4>().0.iter().enumerate() {
            let index = (1079 - i / 1920) * 2 / 3 * W + i % 1920 * 2 / 3;
            let [_, r, g, b] = expected[index].to_be_bytes();
            assert_eq!(*pixel, [r, g, b, 255], "output pixel {i}");
        }
        p.present_pq(&bytes).unwrap();
        assert!(p.damage.is_none());
        p.present(&expected, (1, 1, 1, 1)).unwrap();
        p.gl.verify(&expected).unwrap();
        let mut model = crate::Model::default();
        model.update(crate::Event::Display(crate::local::benchmark_snapshot()));
        let mut canvas = crate::view::Canvas::new();
        p.present(canvas.draw(&model), FULL).unwrap();
        let c = &model.cards[model.focus.unwrap()];
        let a = c.area;
        let pad = model.panels.pad(a);
        let rect = (a.x + pad, a.y + pad, a.w - 2 * pad, a.h - 2 * pad);
        p.ring = Some(p.gl.ring_program().unwrap());
        for strength in [160, 63, 0] {
            let rgb = crate::view::focus_color(c.theme.accent, c.theme.foreground, strength);
            p.finish = strength == 63;
            assert!(p
                .pulse(rect, model.panels.border_radius, model.panels.radius, rgb)
                .unwrap());
            assert!(p.damage.is_none());
            (p.gl.glReadPixels)(
                0,
                0,
                1920,
                1080,
                RGBA,
                UNSIGNED_BYTE,
                actual.as_mut_ptr().cast(),
            );
            p.gl.check("GPU ring readback").unwrap();
            let reference = canvas.draw_feedback(&model, None, strength);
            for (i, pixel) in actual.as_chunks::<4>().0.iter().enumerate() {
                let index = (1079 - i / 1920) * 2 / 3 * W + i % 1920 * 2 / 3;
                let [_, r, g, b] = reference[index].to_be_bytes();
                assert_eq!(
                    *pixel,
                    [r, g, b, 255],
                    "ring strength={strength} output pixel {i}"
                );
            }
        }
        glyph_atlas::verify(&p.gl);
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
