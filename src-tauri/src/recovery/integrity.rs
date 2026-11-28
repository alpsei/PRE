//! blake3 checksums for archive chunks (blob parts) and the bundled agent.
//!
//! All reads use a fixed 256 KiB buffer, so memory stays bounded however large a part is.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rayon::prelude::*;

/// Fixed I/O buffer for hashing and copying (within the 64-256 KiB budget).
pub const IO_BUF: usize = 256 * 1024;

/// One file the manifest promises: where it is, how big, and its blake3 (lowercase hex).
#[derive(Debug, Clone)]
pub struct Expected {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub blake3: String,
}

/// Hex blake3 of everything `reader` yields, read through a fixed buffer. Returns (hash, bytes).
pub fn hash_reader(reader: impl Read, cancel: &AtomicBool) -> io::Result<(String, u64)> {
    hash_reader_until(reader, &[cancel])
}

/// Like [`hash_reader`], but stops with `Interrupted` as soon as any of `stops` is set.
fn hash_reader_until(mut reader: impl Read, stops: &[&AtomicBool]) -> io::Result<(String, u64)> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; IO_BUF];
    let mut total = 0u64;
    loop {
        if stops.iter().any(|s| s.load(Ordering::Relaxed)) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            return Ok((hasher.finalize().to_hex().to_string(), total));
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
}

pub fn hash_file(path: &Path, cancel: &AtomicBool) -> io::Result<String> {
    Ok(hash_reader(File::open(path)?, cancel)?.0)
}

/// Copies `src` to `dst` through a fixed buffer, hashing while copying, then flushes to the device.
/// Returns (blake3, bytes). The caller owns `dst`'s name (use a `.tmp` and rename).
pub fn copy_hashed(src: &Path, dst: &Path) -> io::Result<(String, u64)> {
    let mut input = File::open(src)?;
    let mut output = File::create(dst)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; IO_BUF];
    let mut total = 0u64;
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        output.write_all(&buf[..n])?;
        total += n as u64;
    }
    output.flush()?;
    output.sync_all()?;
    Ok((hasher.finalize().to_hex().to_string(), total))
}

/// Re-reads every file and returns one message per problem (missing, wrong size, wrong hash).
/// Files are hashed in parallel; an empty result means everything matches.
/// A cancelled run returns `Err`.
pub fn verify_files(expected: &[Expected], cancel: &AtomicBool) -> Result<Vec<String>, io::Error> {
    let results: Vec<io::Result<Option<String>>> = expected.par_iter().map(|e| check_one(e, &[cancel])).collect();
    let mut problems = Vec::new();
    for result in results {
        if let Some(problem) = result? {
            problems.push(problem);
        }
    }
    Ok(problems)
}

/// [`verify_files`] that also reports every file as soon as it has been checked (`ok` = it matched).
/// `on_checked` runs on the worker threads, so it must be thread-safe.
pub fn verify_files_with_progress(
    expected: &[Expected],
    cancel: &AtomicBool,
    on_checked: &(dyn Fn(&Expected, bool) + Sync),
) -> Result<Vec<String>, io::Error> {
    let results: Vec<io::Result<Option<String>>> = expected
        .par_iter()
        .map(|e| {
            let checked = check_one(e, &[cancel]);
            if let Ok(found) = &checked {
                on_checked(e, found.is_none());
            }
            checked
        })
        .collect();
    let mut problems = Vec::new();
    for result in results {
        if let Some(problem) = result? {
            problems.push(problem);
        }
    }
    Ok(problems)
}

/// Same checks as [`verify_files`], in parallel, but the first damaged file stops every other
/// hash that is still running. Returns that file's problem (`None` = everything matches).
/// A cancelled run returns `Err`.
pub fn verify_files_fail_fast(expected: &[Expected], cancel: &AtomicBool) -> Result<Option<String>, io::Error> {
    let abort = AtomicBool::new(false);
    let found = expected.par_iter().find_map_any(|e| match check_one(e, &[cancel, &abort]) {
        Ok(None) => None,
        Ok(Some(problem)) => {
            abort.store(true, Ordering::Relaxed);
            Some(Ok(problem))
        }
        // Stopped because another file already failed: that file is the one to report.
        Err(err) if err.kind() == io::ErrorKind::Interrupted && abort.load(Ordering::Relaxed) => None,
        Err(err) => Some(Err(err)),
    });
    found.transpose()
}

fn check_one(e: &Expected, stops: &[&AtomicBool]) -> io::Result<Option<String>> {
    let name = e.path.file_name().unwrap_or_default().to_string_lossy();
    let file = match File::open(&e.path) {
        Ok(f) => f,
        Err(err) => return Ok(Some(format!("{name}: cannot be read ({err})"))),
    };
    match hash_reader_until(file, stops) {
        Ok((_, bytes)) if bytes != e.size_bytes => {
            Ok(Some(format!("{name}: {bytes} bytes on disk, {} expected; the copy is incomplete", e.size_bytes)))
        }
        Ok((hash, _)) if !hash.eq_ignore_ascii_case(&e.blake3) => {
            Ok(Some(format!("{name}: blake3 mismatch; the file is corrupted")))
        }
        Ok(_) => Ok(None),
        Err(err) if err.kind() == io::ErrorKind::Interrupted => Err(err),
        Err(err) => Ok(Some(format!("{name}: read failed ({err})"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn never() -> AtomicBool {
        AtomicBool::new(false)
    }

    #[test]
    fn hash_matches_the_reference_implementation() {
        let dir = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..IO_BUF * 3 + 17).map(|i| (i * 31 % 251) as u8).collect();
        let path = dir.path().join("x.bin");
        std::fs::write(&path, &data).unwrap();
        assert_eq!(hash_file(&path, &never()).unwrap(), blake3::hash(&data).to_hex().to_string());
        assert_eq!(hash_reader(&b""[..], &never()).unwrap().0, blake3::hash(b"").to_hex().to_string());
    }

    #[test]
    fn copy_hashed_copies_and_reports_the_hash_of_what_it_wrote() {
        let dir = tempfile::tempdir().unwrap();
        let data = vec![7u8; IO_BUF + 5];
        let (src, dst) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::write(&src, &data).unwrap();
        let (hash, bytes) = copy_hashed(&src, &dst).unwrap();
        assert_eq!(bytes, data.len() as u64);
        assert_eq!(std::fs::read(&dst).unwrap(), data);
        assert_eq!(hash, blake3::hash(&data).to_hex().to_string());
    }

    fn expected(dir: &Path, name: &str, data: &[u8]) -> Expected {
        let path = dir.join(name);
        std::fs::write(&path, data).unwrap();
        Expected { path, size_bytes: data.len() as u64, blake3: blake3::hash(data).to_hex().to_string() }
    }

    #[test]
    fn verify_accepts_intact_files_and_pinpoints_each_kind_of_damage() {
        let dir = tempfile::tempdir().unwrap();
        let good = expected(dir.path(), "good.part1", b"hello world");
        let mut flipped = expected(dir.path(), "flip.part2", b"abcdefgh");
        std::fs::write(&flipped.path, b"abcdefgX").unwrap(); // same size, one byte changed
        let mut short = expected(dir.path(), "short.part3", b"0123456789");
        std::fs::write(&short.path, b"01234").unwrap();
        let mut gone = expected(dir.path(), "gone.part4", b"zzz");
        std::fs::remove_file(&gone.path).unwrap();

        assert!(verify_files(std::slice::from_ref(&good), &never()).unwrap().is_empty());

        flipped.blake3 = flipped.blake3.to_uppercase(); // hex case must not matter
        short.size_bytes = 10;
        gone.size_bytes = 3;
        let problems = verify_files(&[good, flipped, short, gone], &never()).unwrap();
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems.iter().any(|p| p.starts_with("flip.part2") && p.contains("blake3 mismatch")));
        assert!(problems.iter().any(|p| p.starts_with("short.part3") && p.contains("incomplete")));
        assert!(problems.iter().any(|p| p.starts_with("gone.part4") && p.contains("cannot be read")));
    }

    #[test]
    fn fail_fast_names_the_damaged_chunk_and_accepts_intact_sets() {
        let dir = tempfile::tempdir().unwrap();
        let mut set: Vec<Expected> = (0..12).map(|i| expected(dir.path(), &format!("ok{i}.part{i}"), &vec![i as u8; 3 * IO_BUF])).collect();
        assert_eq!(verify_files_fail_fast(&set, &never()).unwrap(), None);

        set.push(expected(dir.path(), "bad.part99", b"payload"));
        std::fs::write(&set[12].path, b"paylaod").unwrap(); // same size, wrong bytes
        let problem = verify_files_fail_fast(&set, &never()).unwrap().expect("damage is found");
        assert!(problem.starts_with("bad.part99") && problem.contains("blake3 mismatch"), "{problem}");

        std::fs::remove_file(&set[3].path).unwrap();
        std::fs::write(&set[12].path, b"payload").unwrap();
        let problem = verify_files_fail_fast(&set, &never()).unwrap().unwrap();
        assert!(problem.starts_with("ok3.part3") && problem.contains("cannot be read"), "{problem}");
    }

    #[test]
    fn fail_fast_honours_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let e = expected(dir.path(), "a.bin", b"data");
        assert_eq!(verify_files_fail_fast(&[e], &AtomicBool::new(true)).unwrap_err().kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn cancel_aborts_verification() {
        let dir = tempfile::tempdir().unwrap();
        let e = expected(dir.path(), "a.bin", b"data");
        let err = verify_files(&[e], &AtomicBool::new(true)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }
}
