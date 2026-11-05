//! Output targets of `basm` and the default output file name.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Bm,
    NasmLinuxX86_64,
    NasmFreebsdX86_64,
    NasmWindowsX86_64,
    NasmMacosX86_64,
    GasFreebsdArm64,
}

impl Target {
    pub const ALL: [Target; 6] = [
        Target::Bm,
        Target::NasmLinuxX86_64,
        Target::NasmFreebsdX86_64,
        Target::NasmWindowsX86_64,
        Target::NasmMacosX86_64,
        Target::GasFreebsdArm64,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Target::Bm => "bm",
            Target::NasmLinuxX86_64 => "nasm-linux-x86-64",
            Target::NasmFreebsdX86_64 => "nasm-freebsd-x86-64",
            Target::NasmWindowsX86_64 => "nasm-windows-x86-64",
            Target::NasmMacosX86_64 => "nasm-macos-x86-64",
            Target::GasFreebsdArm64 => "gas-freebsd-arm64",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Target::Bm => ".bm",
            Target::NasmLinuxX86_64 | Target::NasmWindowsX86_64 | Target::NasmMacosX86_64 => ".asm",
            Target::NasmFreebsdX86_64 | Target::GasFreebsdArm64 => ".S",
        }
    }

    pub fn from_name(name: &[u8]) -> Option<Target> {
        Target::ALL
            .into_iter()
            .find(|t| t.name().as_bytes() == name)
    }
}

/// The file name of `path` without directory and last extension, as the
/// reference computes it (`.` and `..` give an empty name).
pub fn file_stem(path: &[u8]) -> &[u8] {
    let name = match path.iter().rposition(|&b| b == b'.' || b == b'/') {
        None => path,
        Some(i) if path[i] == b'/' => &path[i + 1..],
        Some(dot) => {
            let start = path[..dot]
                .iter()
                .rposition(|&b| b == b'/')
                .map_or(0, |s| s + 1);
            &path[start..dot]
        }
    };
    if name == b"." || name == b".." {
        b""
    } else {
        name
    }
}

/// `./<stem><extension>`, the output path when `-o` is not given.
pub fn default_output(input: &[u8], target: Target) -> Vec<u8> {
    [
        b"./".as_slice(),
        file_stem(input),
        target.extension().as_bytes(),
    ]
    .concat()
}
