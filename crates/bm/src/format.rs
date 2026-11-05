//! The `.bm` bytecode file, version 7 (`Bm_File_Meta` in `bm/src/bm.h`).
//!
//! Layout, all integers little-endian: a 46-byte header, `program_size`
//! instructions of 16 bytes (`u32` opcode, 4 zero bytes, `u64` operand), the
//! memory image, then `externals_size` native names of 256 bytes each.

use std::fmt;
use std::io::{self, Read, Write};

pub const MAGIC: u32 = 0xa4016d62;
pub const VERSION: u16 = 7;
pub const HEADER_SIZE: usize = 46;
pub const INST_SIZE: usize = 16;
pub const PROGRAM_CAPACITY: u64 = 1024;
pub const MEMORY_CAPACITY: u64 = 640 * 1000;
pub const EXTERNALS_CAPACITY: u64 = 1024;
pub const NATIVE_NAME_CAPACITY: usize = 256;

/// An instruction as stored in the file. The opcode is not validated at load
/// time: an unknown value only faults when the instruction is executed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct RawInst {
    pub op: u32,
    pub operand: u64,
}

/// A native function name: up to 255 bytes followed by NUL padding.
#[derive(Clone, PartialEq, Eq)]
#[repr(transparent)]
pub struct ExternalName([u8; NATIVE_NAME_CAPACITY]);

impl ExternalName {
    /// `None` if `name` leaves no room for the terminating NUL.
    pub fn new(name: &[u8]) -> Option<Self> {
        if name.len() >= NATIVE_NAME_CAPACITY {
            return None;
        }
        let mut buf = [0; NATIVE_NAME_CAPACITY];
        buf[..name.len()].copy_from_slice(name);
        Some(ExternalName(buf))
    }

    /// The name up to the first NUL. A file name that fills all 256 bytes has
    /// no terminator; the C code would read past it, here it is taken whole.
    pub fn as_bytes(&self) -> &[u8] {
        let end = self.0.iter().position(|&b| b == 0).unwrap_or(self.0.len());
        &self.0[..end]
    }
}

impl fmt::Debug for ExternalName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ExternalName({:?})",
            String::from_utf8_lossy(self.as_bytes())
        )
    }
}

/// Decoded contents of a `.bm` file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    pub entry: u64,
    pub insts: Vec<RawInst>,
    /// Initial memory image; its length is the header's `memory_size`.
    pub memory: Vec<u8>,
    pub memory_capacity: u64,
    pub externals: Vec<ExternalName>,
}

/// Why a file was rejected. The wording of [`FormatError::display`] is the
/// text `bme`, `bmr`, `debasm` and `bdb` print on stderr.
#[derive(Debug)]
pub enum FormatError {
    Open(io::Error),
    /// The header could not be read in full; `None` means end of file.
    Header(Option<io::Error>),
    BadMagic(u32),
    BadVersion(u16),
    ProgramTooBig(u64),
    MemoryTooBig(u64),
    MemorySizeAboveCapacity {
        size: u64,
        capacity: u64,
    },
    ExternalsTooBig(u64),
    ShortProgram {
        read: u64,
        expected: u64,
    },
    ShortMemory {
        read: u64,
        expected: u64,
    },
    ShortExternals {
        read: u64,
        expected: u64,
    },
}

impl FormatError {
    /// The message for `path`, including the `ERROR: ` prefix, without the
    /// trailing newline.
    pub fn display<'a>(&'a self, path: &'a str) -> impl fmt::Display + 'a {
        struct Shown<'a>(&'a FormatError, &'a str);
        impl fmt::Display for Shown<'_> {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                use FormatError::*;
                let p = self.1;
                write!(f, "ERROR: ")?;
                match self.0 {
                    Open(e) => write!(f, "Could not open file `{p}`: {}", strerror(Some(e))),
                    Header(e) => write!(
                        f,
                        "Could not read meta data from file `{p}`: {}",
                        strerror(e.as_ref())
                    ),
                    BadMagic(m) => write!(
                        f,
                        "{p} does not appear to be a valid BM file. Unexpected magic {m:04X}. Expected {MAGIC:04X}."
                    ),
                    BadVersion(v) => write!(
                        f,
                        "{p}: unsupported version of BM file {v}. Expected version {VERSION}."
                    ),
                    ProgramTooBig(n) => write!(
                        f,
                        "{p}: program section is too big. The file contains {n} program instruction. But the capacity is {PROGRAM_CAPACITY}"
                    ),
                    MemoryTooBig(n) => write!(
                        f,
                        "{p}: memory section is too big. The file wants {n} bytes. But the capacity is {MEMORY_CAPACITY} bytes"
                    ),
                    MemorySizeAboveCapacity { size, capacity } => write!(
                        f,
                        "{p}: memory size {size} is greater than declared memory capacity {capacity}"
                    ),
                    ExternalsTooBig(n) => write!(
                        f,
                        "{p}: external names section is too big. The file contains {n} external names. But the capacity is {EXTERNALS_CAPACITY} external names"
                    ),
                    ShortProgram { read, expected } => write!(
                        f,
                        "{p}: read {read} program instructions, but expected {expected}"
                    ),
                    ShortMemory { read, expected } => write!(
                        f,
                        "{p}: read {read} bytes of memory section, but expected {expected} bytes."
                    ),
                    ShortExternals { read, expected } => write!(
                        f,
                        "{p}: read {read} external names, but expected {expected}"
                    ),
                }
            }
        }
        Shown(self, path)
    }
}

/// `strerror(errno)` as the C code prints it (also used by the binaries): an unset errno reads "Success",
/// and OS errors lose Rust's " (os error N)" suffix. The text is cut at the
/// first suffix because Miri's `strerror` emulation already includes one.
pub fn strerror(e: Option<&io::Error>) -> String {
    match e {
        None => "Success".to_owned(),
        Some(e) => {
            let s = e.to_string();
            match s.find(" (os error ") {
                Some(i) => s[..i].to_owned(),
                None => s,
            }
        }
    }
}

/// Like `fread`: fills `buf` as far as the stream allows. A read error stops
/// the loop the same way end of file does; the caller only needs the count.
fn read_up_to(r: &mut impl Read, buf: &mut [u8]) -> (usize, Option<io::Error>) {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => return (n, None),
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return (n, Some(e)),
        }
    }
    (n, None)
}

fn le_u64(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[..8].try_into().expect("slice of 8 bytes"))
}

impl Program {
    pub fn read_file(path: impl AsRef<std::path::Path>) -> Result<Program, FormatError> {
        let file = std::fs::File::open(path).map_err(FormatError::Open)?;
        Program::read(&mut io::BufReader::new(file))
    }

    /// Reads and validates a file. The checks and their order are those of
    /// `bm_load_program_from_file`; anything it accepts is accepted here.
    pub fn read(r: &mut impl Read) -> Result<Program, FormatError> {
        let mut header = [0u8; HEADER_SIZE];
        let (n, err) = read_up_to(r, &mut header);
        if n < HEADER_SIZE {
            return Err(FormatError::Header(err));
        }

        let magic = u32::from_le_bytes(header[0..4].try_into().expect("4 bytes"));
        let version = u16::from_le_bytes(header[4..6].try_into().expect("2 bytes"));
        let program_size = le_u64(&header[6..]);
        let entry = le_u64(&header[14..]);
        let memory_size = le_u64(&header[22..]);
        let memory_capacity = le_u64(&header[30..]);
        let externals_size = le_u64(&header[38..]);

        if magic != MAGIC {
            return Err(FormatError::BadMagic(magic));
        }
        if version != VERSION {
            return Err(FormatError::BadVersion(version));
        }
        if program_size > PROGRAM_CAPACITY {
            return Err(FormatError::ProgramTooBig(program_size));
        }
        if memory_capacity > MEMORY_CAPACITY {
            return Err(FormatError::MemoryTooBig(memory_capacity));
        }
        if memory_size > memory_capacity {
            return Err(FormatError::MemorySizeAboveCapacity {
                size: memory_size,
                capacity: memory_capacity,
            });
        }
        if externals_size > EXTERNALS_CAPACITY {
            return Err(FormatError::ExternalsTooBig(externals_size));
        }

        // All sizes are bounded by the checks above, so these allocations are small.
        let mut buf = vec![0u8; program_size as usize * INST_SIZE];
        let (n, _) = read_up_to(r, &mut buf);
        if n != buf.len() {
            return Err(FormatError::ShortProgram {
                read: (n / INST_SIZE) as u64,
                expected: program_size,
            });
        }
        let insts = buf
            .chunks_exact(INST_SIZE)
            .map(|c| RawInst {
                op: u32::from_le_bytes(c[0..4].try_into().expect("4 bytes")),
                operand: le_u64(&c[8..]),
            })
            .collect();

        let mut memory = vec![0u8; memory_size as usize];
        let (n, _) = read_up_to(r, &mut memory);
        if n != memory.len() {
            return Err(FormatError::ShortMemory {
                read: n as u64,
                expected: memory_size,
            });
        }

        let mut buf = vec![0u8; externals_size as usize * NATIVE_NAME_CAPACITY];
        let (n, _) = read_up_to(r, &mut buf);
        if n != buf.len() {
            return Err(FormatError::ShortExternals {
                read: (n / NATIVE_NAME_CAPACITY) as u64,
                expected: externals_size,
            });
        }
        let externals = buf
            .chunks_exact(NATIVE_NAME_CAPACITY)
            .map(|c| ExternalName(c.try_into().expect("256 bytes")))
            .collect();

        Ok(Program {
            entry,
            insts,
            memory,
            memory_capacity,
            externals,
        })
    }

    /// Writes the file exactly as `basm_save_to_file_as_bm` does (zero padding).
    /// Fails with `InvalidInput` if the program exceeds the format's limits,
    /// since such a file could not be loaded back.
    pub fn write(&self, w: &mut impl Write) -> io::Result<()> {
        let too_big = |what: &str| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{what} exceeds capacity"),
            )
        };
        if self.insts.len() as u64 > PROGRAM_CAPACITY {
            return Err(too_big("program"));
        }
        if self.memory_capacity > MEMORY_CAPACITY || self.memory.len() as u64 > self.memory_capacity
        {
            return Err(too_big("memory"));
        }
        if self.externals.len() as u64 > EXTERNALS_CAPACITY {
            return Err(too_big("externals"));
        }

        let mut header = Vec::with_capacity(HEADER_SIZE);
        header.extend_from_slice(&MAGIC.to_le_bytes());
        header.extend_from_slice(&VERSION.to_le_bytes());
        header.extend_from_slice(&(self.insts.len() as u64).to_le_bytes());
        header.extend_from_slice(&self.entry.to_le_bytes());
        header.extend_from_slice(&(self.memory.len() as u64).to_le_bytes());
        header.extend_from_slice(&self.memory_capacity.to_le_bytes());
        header.extend_from_slice(&(self.externals.len() as u64).to_le_bytes());
        w.write_all(&header)?;

        for inst in &self.insts {
            w.write_all(&inst.op.to_le_bytes())?;
            w.write_all(&[0; 4])?;
            w.write_all(&inst.operand.to_le_bytes())?;
        }
        w.write_all(&self.memory)?;
        for name in &self.externals {
            w.write_all(&name.0)?;
        }
        Ok(())
    }
}
