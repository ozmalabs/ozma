//! Separate Rust selector for the opt-in `basename-v1` dispatch experiment.
//!
//! The selector validates the explicit policy, entry, preload and addon before
//! exec'ing the unmodified `ozma-js` host. Only when every check passes does it
//! set `OZMA_JS_ENTRY` (canonical absolute), `OZMA_JS_DISPATCH` (`basename-v1`
//! or `posix-path-v1`) and `OZMA_JS_ADDON` (absolute `.so`) and pass
//! `--require preload.cjs`. Otherwise it leaves the compatibility path
//! unchanged (no preload, no dispatch env).

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{exit, Command};

fn usage() -> &'static str {
    "usage: ozma-selector --host PATH --preload PATH --addon PATH --entry PATH \
     [--policy basename-v1|posix-path-v1] [--entry-sha256 HEX] [--] [APP ARGS...]"
}

struct Options {
    host: Option<PathBuf>,
    preload: Option<PathBuf>,
    addon: Option<PathBuf>,
    entry: Option<PathBuf>,
    policy: Option<String>,
    entry_sha256: Option<String>,
    app_args: Vec<OsString>,
}

fn parse_args(args: impl Iterator<Item = OsString>) -> Result<Options, String> {
    let mut options = Options {
        host: None,
        preload: None,
        addon: None,
        entry: None,
        policy: None,
        entry_sha256: None,
        app_args: Vec::new(),
    };
    let mut args = args;
    let mut positional = false;
    while let Some(arg) = args.next() {
        if positional {
            options.app_args.push(arg);
            continue;
        }
        let text = arg.to_string_lossy();
        match text.as_ref() {
            "--" => positional = true,
            "--host" => {
                options.host = Some(PathBuf::from(
                    args.next().ok_or_else(|| "--host requires a value".to_string())?,
                ));
            }
            "--preload" => {
                options.preload = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--preload requires a value".to_string())?,
                ));
            }
            "--addon" => {
                options.addon = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--addon requires a value".to_string())?,
                ));
            }
            "--entry" => {
                options.entry = Some(PathBuf::from(
                    args.next()
                        .ok_or_else(|| "--entry requires a value".to_string())?,
                ));
            }
            "--policy" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--policy requires a value".to_string())?;
                options.policy = Some(value.to_string_lossy().into_owned());
            }
            "--entry-sha256" => {
                let value = args
                    .next()
                    .ok_or_else(|| "--entry-sha256 requires a value".to_string())?;
                options.entry_sha256 = Some(value.to_string_lossy().into_owned());
            }
            "-h" | "--help" => return Err(usage().to_string()),
            _ => {
                // Anything not recognized by the selector is forwarded to the
                // host as an application argument (for example --version).
                positional = true;
                options.app_args.push(arg);
                options.app_args.extend(args.by_ref());
            }
        }
    }
    Ok(options)
}

fn sha256_hex(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|error| error.to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finish();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

fn absolute_existing(path: &Path, suffix: Option<&str>) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    if let Some(suffix) = suffix {
        if !path.to_string_lossy().ends_with(suffix) {
            return None;
        }
    }
    let canonical = fs::canonicalize(path).ok()?;
    if canonical.is_file() {
        Some(canonical)
    } else {
        None
    }
}

fn main() {
    let options = match parse_args(env::args_os().skip(1)) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("ozma-selector: {message}");
            exit(2);
        }
    };

    let host = options.host.unwrap_or_else(|| {
        eprintln!("ozma-selector: {}", usage());
        exit(2);
    });
    let entry_arg = options.entry.unwrap_or_else(|| {
        eprintln!("ozma-selector: {}", usage());
        exit(2);
    });
    let mut command = Command::new(&host);
    let selected_policy = options
        .policy
        .as_deref()
        .filter(|policy| *policy == "basename-v1" || *policy == "posix-path-v1");
    let mut selected = selected_policy.is_some();
    let canonical_entry = fs::canonicalize(&entry_arg)
        .ok()
        .filter(|path| path.is_file());
    let preload = options
        .preload
        .as_deref()
        .and_then(|path| absolute_existing(path, Some(".cjs")));
    let addon = options
        .addon
        .as_deref()
        .and_then(|path| absolute_existing(path, Some(".so")));

    if selected && canonical_entry.is_none() {
        selected = false;
    }
    if selected && (preload.is_none() || addon.is_none()) {
        selected = false;
    }
    if selected {
        if let Some(expected) = options.entry_sha256.as_deref() {
            match sha256_hex(canonical_entry.as_ref().expect("checked")) {
                Ok(actual) if actual.eq_ignore_ascii_case(expected.trim()) => {}
                _ => selected = false,
            }
        }
    }

    if selected {
        let entry = canonical_entry.expect("checked");
        let preload = preload.expect("checked");
        let addon = addon.expect("checked");
        command.env("OZMA_JS_ENTRY", &entry);
        command.env(
            "OZMA_JS_DISPATCH",
            selected_policy.expect("selection implies a supported policy"),
        );
        command.env("OZMA_JS_ADDON", &addon);
        command.arg("--require").arg(&preload).arg(&entry);
        command.args(&options.app_args);
    } else {
        // Disabled or unsupported policy: preserve the ordinary host entry
        // and arguments and remove dispatch markers from the child env.
        command.env_remove("OZMA_JS_ENTRY");
        command.env_remove("OZMA_JS_DISPATCH");
        command.env_remove("OZMA_JS_ADDON");
        command.arg(&entry_arg);
        command.args(&options.app_args);
    }

    let error = command.exec();
    eprintln!("ozma-selector: exec failed: {error}");
    exit(127);
}

// Small dependency-free SHA-256 implementation for optional pinned-entry
// validation. It never stores file contents beyond the streaming block.
struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffer_len: usize,
    total_len: u64,
}

impl Sha256 {
    const INITIAL: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    fn new() -> Self {
        Self {
            state: Self::INITIAL,
            buffer: [0; 64],
            buffer_len: 0,
            total_len: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buffer_len > 0 {
            let needed = 64 - self.buffer_len;
            let take = needed.min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 64 {
                let block = self.buffer;
                Self::compress(&mut self.state, &block);
                self.buffer_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            Self::compress(&mut self.state, &block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    fn finish(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.update(&[0x80]);
        while self.buffer_len != 56 {
            self.update(&[0]);
        }
        self.update(&bit_len.to_be_bytes());
        let mut out = [0u8; 32];
        for (index, word) in self.state.iter().enumerate() {
            out[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut w = [0u32; 64];
        let (chunks, _) = block.as_chunks::<4>();
        for (index, chunk) in chunks.iter().enumerate() {
            w[index] = u32::from_be_bytes(*chunk);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let mut a = state[0];
        let mut b = state[1];
        let mut c = state[2];
        let mut d = state[3];
        let mut e = state[4];
        let mut f = state[5];
        let mut g = state[6];
        let mut h = state[7];
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
}

#[cfg(test)]
mod tests {
    use super::Sha256;

    #[test]
    fn sha256_known_vector() {
        let mut hash = Sha256::new();
        hash.update(b"abc");
        let digest = hash.finish();
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        assert_eq!(
            hex,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
