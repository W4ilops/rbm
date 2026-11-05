//! Process-level setup shared by the `bme` and `bmr` executables (included
//! with `#[path]`, not part of the library).

/// Restores the default `SIGPIPE` action. The Rust runtime ignores the signal,
/// but upstream's tools die of it when their output reader goes away, which
/// ends a program that would otherwise write forever into a closed pipe.
#[cfg(unix)]
pub fn restore_sigpipe() {
    const SIGPIPE: i32 = 13;
    const SIG_DFL: usize = 0;
    unsafe extern "C" {
        fn signal(signum: i32, handler: usize) -> usize;
    }
    // SAFETY: `signal` is the C library function; `SIGPIPE` is 13 and
    // `SIG_DFL` is 0 on every supported Unix. Called once, before any thread.
    unsafe { signal(SIGPIPE, SIG_DFL) };
}

#[cfg(not(unix))]
pub fn restore_sigpipe() {}

/// Orders Rust's buffered standard output with C's, around a native call.
/// Loaded natives print with C stdio, upstream's only output path, whose buffer
/// is separate from Rust's. Flushing both at the call boundary keeps the
/// bytes in program order.
#[allow(dead_code)] // `bmr` has no native libraries
pub fn sync_stdout() {
    use std::io::Write;
    unsafe extern "C" {
        fn fflush(stream: *mut core::ffi::c_void) -> i32;
    }
    let _ = std::io::stdout().flush();
    // SAFETY: `fflush(NULL)` flushes every open C output stream and has no
    // other precondition.
    unsafe { fflush(std::ptr::null_mut()) };
}
