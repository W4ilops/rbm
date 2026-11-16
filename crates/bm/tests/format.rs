//! `.bm` reader and writer. Expected strings were checked against the
//! reference binaries by `difftest format`.

use bm::format::{HEADER_SIZE, MAGIC};
use bm::{ExternalName, FormatError, Program, RawInst};

fn sample() -> Program {
    Program {
        entry: 1,
        insts: vec![
            RawInst {
                op: 1,
                operand: 0xdead_beef_0123_4567,
            },
            RawInst { op: 22, operand: 0 },
        ],
        memory: b"Hello\n".to_vec(),
        memory_capacity: 6,
        externals: vec![ExternalName::new(b"write").unwrap()],
    }
}

fn bytes(p: &Program) -> Vec<u8> {
    let mut v = Vec::new();
    p.write(&mut v).unwrap();
    v
}

fn header(version: u16, prog: u64, entry: u64, mem: u64, cap: u64, ext: u64) -> Vec<u8> {
    let mut h = MAGIC.to_le_bytes().to_vec();
    h.extend(version.to_le_bytes());
    for v in [prog, entry, mem, cap, ext] {
        h.extend(v.to_le_bytes());
    }
    h
}

fn reject(file: &[u8]) -> String {
    match Program::read(&mut &file[..]) {
        Ok(p) => panic!("accepted: {p:?}"),
        Err(e) => e.display("f.bm").to_string(),
    }
}

#[test]
fn layout_is_exact() {
    let v = bytes(&sample());
    assert_eq!(v.len(), HEADER_SIZE + 2 * 16 + 6 + 256);
    assert_eq!(&v[..4], b"bm\x01\xa4");
    assert_eq!(&v[4..6], [7, 0]);
    assert_eq!(&v[6..14], 2u64.to_le_bytes());
    assert_eq!(&v[14..22], 1u64.to_le_bytes());
    assert_eq!(&v[22..30], 6u64.to_le_bytes());
    assert_eq!(&v[30..38], 6u64.to_le_bytes());
    assert_eq!(&v[38..46], 1u64.to_le_bytes());
    assert_eq!(&v[46..50], 1u32.to_le_bytes());
    assert_eq!(&v[50..54], [0; 4]);
    assert_eq!(&v[54..62], 0xdead_beef_0123_4567u64.to_le_bytes());
    assert_eq!(&v[78..84], b"Hello\n");
    assert_eq!(&v[84..89], b"write");
    assert!(v[89..].iter().all(|&b| b == 0));
}

#[test]
fn round_trip() {
    let p = sample();
    let v = bytes(&p);
    assert_eq!(Program::read(&mut &v[..]).unwrap(), p);
}

#[test]
fn empty_program_round_trips() {
    let p = Program {
        entry: 0,
        insts: vec![],
        memory: vec![],
        memory_capacity: 0,
        externals: vec![],
    };
    let v = bytes(&p);
    assert_eq!(v.len(), HEADER_SIZE);
    assert_eq!(Program::read(&mut &v[..]).unwrap(), p);
}

#[test]
fn every_truncation_is_rejected() {
    let v = bytes(&sample());
    for len in 0..v.len() {
        assert!(
            Program::read(&mut &v[..len]).is_err(),
            "prefix of {len} bytes accepted"
        );
    }
}

#[test]
fn truncation_messages() {
    let v = bytes(&sample());
    assert_eq!(
        reject(&v[..10]),
        "ERROR: Could not read meta data from file `f.bm`: Success"
    );
    assert_eq!(
        reject(&v[..HEADER_SIZE + 16 + 8]),
        "ERROR: f.bm: read 1 program instructions, but expected 2"
    );
    assert_eq!(
        reject(&v[..HEADER_SIZE + 32 + 3]),
        "ERROR: f.bm: read 3 bytes of memory section, but expected 6 bytes."
    );
    assert_eq!(
        reject(&v[..HEADER_SIZE + 32 + 6 + 255]),
        "ERROR: f.bm: read 0 external names, but expected 1"
    );
}

#[test]
fn header_rejections() {
    let mut bad = header(7, 0, 0, 0, 0, 0);
    bad[0] ^= 1;
    assert_eq!(
        reject(&bad),
        "ERROR: f.bm does not appear to be a valid BM file. Unexpected magic A4016D63. Expected A4016D62."
    );
    for v in [6u16, 8] {
        assert_eq!(
            reject(&header(v, 0, 0, 0, 0, 0)),
            format!("ERROR: f.bm: unsupported version of BM file {v}. Expected version 7.")
        );
    }
    assert_eq!(
        reject(&header(7, 1025, 0, 0, 0, 0)),
        "ERROR: f.bm: program section is too big. The file contains 1025 program instruction. But the capacity is 1024"
    );
    assert_eq!(
        reject(&header(7, 0, 0, 0, 640_001, 0)),
        "ERROR: f.bm: memory section is too big. The file wants 640001 bytes. But the capacity is 640000 bytes"
    );
    assert_eq!(
        reject(&header(7, 0, 0, 11, 10, 0)),
        "ERROR: f.bm: memory size 11 is greater than declared memory capacity 10"
    );
    assert_eq!(
        reject(&header(7, 0, 0, 0, 0, 1025)),
        "ERROR: f.bm: external names section is too big. The file contains 1025 external names. But the capacity is 1024 external names"
    );
}

#[test]
fn limits_are_inclusive() {
    let mut v = header(7, 1024, 0, 0, 640_000, 0);
    v.resize(HEADER_SIZE + 1024 * 16, 0);
    let p = Program::read(&mut &v[..]).unwrap();
    assert_eq!(p.insts.len(), 1024);
    assert_eq!(p.memory_capacity, 640_000);
}

#[test]
fn checks_run_in_upstream_order() {
    // Bad version wins over every size problem; program size wins over memory.
    assert!(reject(&header(9, 5000, 0, 9, 1, 5000)).contains("unsupported version"));
    assert!(reject(&header(7, 5000, 0, 9, 1, 5000)).contains("program section"));
    assert!(reject(&header(7, 0, 0, 9, 700_000, 5000)).contains("memory section"));
    assert!(reject(&header(7, 0, 0, 9, 1, 5000)).contains("memory size"));
}

#[test]
fn loader_accepts_what_upstream_accepts() {
    // Entry outside the program, unknown opcode, junk padding, trailing bytes.
    let mut v = header(7, 1, 99, 0, 0, 0);
    v.extend(200u32.to_le_bytes());
    v.extend([0xff; 4]);
    v.extend(7u64.to_le_bytes());
    v.extend(b"trailing");
    let p = Program::read(&mut &v[..]).unwrap();
    assert_eq!(p.entry, 99);
    assert_eq!(
        p.insts,
        [RawInst {
            op: 200,
            operand: 7
        }]
    );
    // Writing normalizes the padding.
    assert_eq!(&bytes(&p)[HEADER_SIZE + 4..HEADER_SIZE + 8], [0; 4]);
}

#[test]
fn memory_capacity_may_exceed_memory_size() {
    let mut v = header(7, 0, 0, 2, 100, 0);
    v.extend([1, 2]);
    let p = Program::read(&mut &v[..]).unwrap();
    assert_eq!((p.memory, p.memory_capacity), (vec![1, 2], 100));
}

#[test]
fn open_failure_message() {
    let err = Program::read_file("/nonexistent/f.bm").unwrap_err();
    assert!(matches!(err, FormatError::Open(_)));
    assert_eq!(
        err.display("/nonexistent/f.bm").to_string(),
        "ERROR: Could not open file `/nonexistent/f.bm`: No such file or directory"
    );
}

#[test]
fn directory_read_failure_message() {
    let err = Program::read_file(std::env::temp_dir()).unwrap_err();
    assert_eq!(
        err.display("d").to_string(),
        "ERROR: Could not read meta data from file `d`: Is a directory"
    );
}

#[test]
fn writer_enforces_limits() {
    let mut p = sample();
    p.insts = vec![RawInst { op: 0, operand: 0 }; 1025];
    assert!(p.write(&mut Vec::new()).is_err());
    let mut p = sample();
    p.memory_capacity = 5;
    assert!(p.write(&mut Vec::new()).is_err());
    let mut p = sample();
    p.memory_capacity = 640_001;
    assert!(p.write(&mut Vec::new()).is_err());
    let mut p = sample();
    p.externals = vec![ExternalName::new(b"x").unwrap(); 1025];
    assert!(p.write(&mut Vec::new()).is_err());
}

#[test]
fn external_names() {
    assert!(ExternalName::new(&[b'a'; 255]).is_some());
    assert!(ExternalName::new(&[b'a'; 256]).is_none());
    assert_eq!(ExternalName::new(b"write").unwrap().as_bytes(), b"write");
    assert_eq!(ExternalName::new(b"").unwrap().as_bytes(), b"");
    // Name with an embedded NUL ends at the NUL, like `strcmp` in the C loader.
    assert_eq!(ExternalName::new(b"ab\0cd").unwrap().as_bytes(), b"ab");
}
