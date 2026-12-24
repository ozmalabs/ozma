//! Single-threaded private scratch area. No imports, memory sharing or WASI.
#![no_std]
#[path = "layout/rust/src/generated.rs"]
mod generated;

const CAP: usize = 4096;
static mut INPUT: [u16; CAP] = [0; CAP];

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    core::arch::wasm32::unreachable()
}

#[no_mangle]
pub extern "C" fn offset() -> *mut u16 {
    core::ptr::addr_of_mut!(INPUT).cast()
}

#[no_mangle]
pub extern "C" fn width(len: usize, charged: bool) -> usize {
    if len > CAP {
        return usize::MAX;
    }
    // SAFETY: this wasm module imports no functions and cannot re-enter JS.
    // The index bound above keeps the borrow inside the fixed scratch region.
    let text = unsafe { core::slice::from_raw_parts(offset(), len) };
    if charged {
        generated::charged_width(text)
    } else {
        generated::cell_width(text)
    }
}
