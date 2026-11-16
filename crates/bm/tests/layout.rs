//! `Bm` must match `struct Bm` from upstream `bm.h` (native libraries index it
//! directly). Expected values were measured with `offsetof` on the pinned
//! sources; `difftest vm` re-checks them against the C compiler every run.

use std::mem::{align_of, offset_of, size_of};

use bm::vm::BmLayout;
use bm::{Bm, ExternalName, RawInst, Word};

#[test]
fn vm_matches_struct_bm() {
    let l = BmLayout::get();
    assert_eq!(size_of::<Bm>(), 934_968);
    assert_eq!(align_of::<Bm>(), 8);
    assert_eq!(
        l.0,
        [
            ("stack", 0),
            ("stack_size", 8192),
            ("program", 8200),
            ("program_size", 24584),
            ("ip", 24592),
            ("natives", 24600),
            ("natives_size", 32792),
            ("externals", 32800),
            ("externals_size", 294944),
            ("memory", 294952),
            ("expected_memory_size", 934952),
            ("halt", 934960),
        ]
    );
}

#[test]
fn element_types() {
    assert_eq!((size_of::<Word>(), align_of::<Word>()), (8, 8));
    assert_eq!((size_of::<RawInst>(), align_of::<RawInst>()), (16, 8));
    assert_eq!(offset_of!(RawInst, op), 0);
    assert_eq!(offset_of!(RawInst, operand), 8);
    assert_eq!(
        (size_of::<ExternalName>(), align_of::<ExternalName>()),
        (256, 1)
    );
    assert_eq!(size_of::<Option<bm::Native>>(), 8);
}
