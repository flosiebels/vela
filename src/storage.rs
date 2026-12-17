//! Replace local data atomically, with owner-only permissions from the first byte.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

pub fn unlink(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub fn remove(path: &Path) -> io::Result<()> {
    // Try both, including a partial write left behind by a crash.
    unlink(path).and(unlink(&path.with_extension("tmp")))
}

// Callers serialize writes to the same file.
pub fn replace(path: &Path, write: impl FnOnce(&mut BufWriter<File>) -> io::Result<()>) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    unlink(&tmp)?;
    let file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    let mut out = BufWriter::new(file);
    let result = write(&mut out).and_then(|_| out.flush()).and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = unlink(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn replace_keeps_private_data_out_of_stale_files_and_cleans_up_on_error() {
        let dir = std::env::temp_dir().join(format!("vela-replace-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let (file, tmp, other) = (dir.join("data"), dir.join("data.tmp"), dir.join("other"));
        fs::write(&other, "unchanged").unwrap();
        symlink(&other, &tmp).unwrap();
        replace(&file, |out| out.write_all(b"first")).unwrap();
        assert_eq!(fs::read_to_string(&other).unwrap(), "unchanged");
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o077, 0);

        assert!(replace(&file, |out| {
            out.write_all(b"incomplete")?;
            Err(io::Error::other("write failed"))
        }).is_err());
        assert!(!tmp.exists());
        assert_eq!(fs::read_to_string(&file).unwrap(), "first");
        fs::write(&tmp, "partial").unwrap();
        remove(&file).unwrap();
        remove(&file).unwrap();
        assert!(!file.exists() && !tmp.exists());
        fs::remove_file(other).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
