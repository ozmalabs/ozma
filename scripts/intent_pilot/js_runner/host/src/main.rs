use std::env;
use std::os::raw::{c_char, c_int};
use std::os::unix::ffi::OsStrExt;
use std::process;

extern "C" {
    fn ozma_node_start(argc: c_int, argv: *mut *mut c_char) -> c_int;
}

fn main() {
    // Preserve argv exactly as received so Node can parse options, the entry
    // module and script arguments, and keep process.argv / process.execPath
    // compatible with forked or respawned children.
    // libuv may overwrite the contiguous argv storage for process.title.
    // Finish growing the buffer before taking any pointers into it.
    let mut storage = Vec::new();
    let mut offsets = Vec::new();
    for arg in env::args_os() {
        offsets.push(storage.len());
        storage.extend_from_slice(arg.as_bytes());
        storage.push(0);
    }
    let argc = c_int::try_from(offsets.len()).expect("argument count does not fit in c_int");
    let mut argv: Vec<*mut c_char> = offsets
        .into_iter()
        .map(|offset| storage.as_mut_ptr().wrapping_add(offset).cast())
        .collect();
    argv.push(std::ptr::null_mut());

    let code = unsafe { ozma_node_start(argc, argv.as_mut_ptr()) };
    process::exit(code);
}
