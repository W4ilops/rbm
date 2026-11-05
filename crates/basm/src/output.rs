//! Writing an output file.

use std::ffi::OsStr;
use std::io::Write;
use std::path::Path;

/// Writes the output file. A regular file (or a new one) is replaced
/// atomically: the bytes go to a temporary file in the same directory, which
/// is renamed over the destination only after a complete, flushed write, so a
/// failed write leaves the previous output untouched. Everything else is
/// written in place, as the reference does:
/// - symlinks, devices, FIFOs, sockets: `create` follows the link or opens the
///   special file, and nothing is renamed over it;
/// - a regular file with several hard links, so that all names keep seeing
///   the new content;
/// - a destination whose directory does not allow a temporary file;
/// - a regular file whose owner or group differs from what a new file here
///   would get, since a rename would change them.
///
/// A replaced file keeps its permission bits but not its ACLs or extended
/// attributes, and a signal can leave the temporary file behind.
pub fn write_output(path: &Path, bytes: &[u8]) -> Result<(), (&'static str, std::io::Error)> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    if path.as_os_str().is_empty() {
        return write_in_place(path, bytes);
    }
    let existing = match std::fs::symlink_metadata(path) {
        // A file we may not write must fail as before, not be replaced.
        Ok(m)
            if m.file_type().is_file()
                && m.nlink() == 1
                && std::fs::OpenOptions::new().write(true).open(path).is_ok() =>
        {
            Some(m)
        }
        Ok(_) => return write_in_place(path, bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return write_in_place(path, bytes),
    };
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    };
    let name = path.file_name().unwrap_or(OsStr::new("out"));
    let mut temp = None;
    for attempt in 0..100u32 {
        let mut leaf = std::ffi::OsString::from(".");
        leaf.push(name);
        leaf.push(format!(".{}.{attempt}.tmp", std::process::id()));
        let candidate = dir.join(leaf);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o666)
            .open(&candidate)
        {
            Ok(f) => {
                temp = Some((candidate, f));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => break,
        }
    }
    let Some((temp, mut file)) = temp else {
        return write_in_place(path, bytes);
    };
    if let Some(m) = &existing {
        match file.metadata() {
            Ok(t) if (t.uid(), t.gid()) == (m.uid(), m.gid()) => {}
            _ => {
                drop(file);
                let _ = std::fs::remove_file(&temp);
                return write_in_place(path, bytes);
            }
        }
    }
    let result = (|| {
        file.write_all(bytes).map_err(|e| ("write to", e))?;
        if let Some(m) = &existing {
            file.set_permissions(m.permissions())
                .map_err(|e| ("write to", e))?;
        }
        file.sync_all().map_err(|e| ("write to", e))?;
        drop(file);
        std::fs::rename(&temp, path).map_err(|e| ("replace", e))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn write_in_place(path: &Path, bytes: &[u8]) -> Result<(), (&'static str, std::io::Error)> {
    let mut f = std::fs::File::create(path).map_err(|e| ("open", e))?;
    f.write_all(bytes).map_err(|e| ("write to", e))
}
