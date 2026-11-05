//! Loading native functions from shared objects, as upstream's
//! `native_loader.c`: each object is opened with `dlopen(path, RTLD_LAZY)`
//! (`libloading::Library::new`; `LoadLibrary` on Windows) and a native named
//! `x` is the symbol `bm_x`, searched in the objects in load order, first hit
//! wins.
//!
//! A [`NativeLoader`] is owned by a [`Vm`](crate::Vm), and no function hands
//! out a symbol: the only thing that leaves is a [`Native`] installed in that
//! machine's table, which only the machine calls. The objects are closed when
//! the `Vm` drops, in load order and before the machine is freed (their
//! destructors may use addresses into it), so no symbol can be called after
//! its object is unloaded.
//!
//! Loaded objects are trusted code running in this process with full access
//! to it. Nothing here isolates them.

use std::ffi::OsStr;
use std::fmt;

use libloading::Library;

use crate::vm::Native;

/// Upstream's `NATIVE_LOADER_CAPACITY`.
pub const LOADER_CAPACITY: usize = 128;

#[derive(Debug)]
pub enum LoadError {
    /// More than [`LOADER_CAPACITY`] objects.
    Capacity,
    /// `dlopen`/`LoadLibrary` failed; the text is the system's (`dlerror`).
    Open(libloading::Error),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Capacity => f.write_str("Exceeded the capacity of native objects"),
            LoadError::Open(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for LoadError {}

/// The shared objects of one machine, in load order.
#[derive(Debug, Default)]
pub struct NativeLoader {
    objects: Vec<Library>,
}

impl NativeLoader {
    pub(crate) fn add(&mut self, path: &OsStr) -> Result<(), LoadError> {
        if self.objects.len() >= LOADER_CAPACITY {
            return Err(LoadError::Capacity);
        }
        // SAFETY: loading an object runs its initializers, which are trusted
        // code by contract (see the module documentation); `libloading` has
        // no other precondition for opening.
        let object = unsafe { Library::new(path) }.map_err(LoadError::Open)?;
        self.objects.push(object);
        Ok(())
    }

    /// The native `bm_<name>` from the first object that has it. `name` is
    /// the bytes before the first NUL, so there is no interior NUL.
    pub(crate) fn find(&self, name: &[u8]) -> Option<Native> {
        let mut symbol = Vec::with_capacity(name.len() + 4);
        symbol.extend_from_slice(b"bm_");
        symbol.extend_from_slice(name);
        symbol.push(0);
        self.objects.iter().find_map(|object| {
            // SAFETY: the symbol is by convention a `Native` (the contract of
            // that type applies to the library author); a null result is
            // reported by `get` as an error, which means "not found". The
            // copied function pointer is used only while `self`, and hence
            // the object, lives (see the module documentation).
            unsafe { object.get::<Native>(&symbol) }.ok().map(|s| *s)
        })
    }
}
