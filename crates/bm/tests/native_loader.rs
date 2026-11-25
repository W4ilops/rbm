//! The loader's own behavior that needs no fixture library; loading real
//! natives is covered by `difftest native` against the reference (Miri cannot
//! run `dlopen`).

use std::ffi::OsStr;

#[cfg(target_os = "linux")]
use bm::native_loader::LOADER_CAPACITY;
use bm::{LoadError, Vm};

#[test]
#[cfg_attr(miri, ignore = "dlopen")]
fn a_missing_object_is_a_system_error() {
    let mut vm = Vm::new();
    let e = vm
        .load_library(OsStr::new("/nonexistent/x.so"))
        .unwrap_err();
    assert!(matches!(e, LoadError::Open(_)));
    assert!(e.to_string().contains("/nonexistent/x.so"), "{e}");
}

#[test]
fn no_object_means_symbol_not_found() {
    let mut vm = Vm::new();
    assert!(!vm.push_library_native(b"write").unwrap());
    assert!(!vm.push_library_native(b"").unwrap());
}

#[test]
#[cfg(target_os = "linux")]
#[cfg_attr(miri, ignore = "dlopen")]
fn capacity_is_upstreams_128_and_names_get_the_bm_prefix() {
    let mut vm = Vm::new();
    for _ in 0..LOADER_CAPACITY {
        vm.load_library(OsStr::new("libc.so.6")).unwrap();
    }
    let e = vm.load_library(OsStr::new("libc.so.6")).unwrap_err();
    assert_eq!(e.to_string(), "Exceeded the capacity of native objects");
    // libc has `write` but no `bm_write`: only the prefixed name is looked up.
    assert!(!vm.push_library_native(b"write").unwrap());
}
