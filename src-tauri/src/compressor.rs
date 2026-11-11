//! `zstd` blob packaging/unpacking for app profiles and user folders (ADL-0002, ADL-0006).
//!
//! Each `.bin` blob is a single zstd frame (with content checksum) wrapping a minimal archive:
//! ```text
//! "PFAB" | format version: u8 | root kind: u8 (1 = directory, 2 = single file)
//! entry*  tag: u8 | path_len: u32 LE | path: UTF-8, '/'-separated, relative to the root
//!         tag 1 = directory (no payload)
//!         tag 2 = file      size: u64 LE | mtime: u64 LE (unix secs, 0 = unknown) | `size` bytes
//! tag 0 = end of archive
//! ```
//! A single-file root is stored as one file entry with an empty path.

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use crate::analyzer;
use crate::models::SkippedFile;

const MAGIC: &[u8; 4] = b"PFAB";
const FORMAT_VERSION: u8 = 1;
const ROOT_DIR: u8 = 1;
const ROOT_FILE: u8 = 2;
const TAG_END: u8 = 0;
const TAG_DIR: u8 = 1;
const TAG_FILE: u8 = 2;
const ZSTD_LEVEL: i32 = 3;
const CHUNK: usize = 1 << 20;

pub const CANCELLED: &str = "backup cancelled";

#[derive(Debug, Default)]
pub struct BlobStats {
    pub original_bytes: u64,
    pub compressed_bytes: u64,
    pub file_count: u64,
    pub skipped: Vec<SkippedFile>,
}

/// Packs `source` (directory or single file) into `blob_path`, applying `excludes` like the analyzer.
/// Locked/unreadable files are recorded in `skipped` rather than failing the blob; write errors and
/// cancellation (`ErrorKind::Interrupted`) abort it. `on_progress(bytes, files)` receives deltas.
pub fn write_blob(
    source: &Path,
    excludes: &[String],
    blob_path: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64, u64),
) -> io::Result<BlobStats> {
    let is_dir = fs::symlink_metadata(source)?.is_dir();
    let mut enc = zstd::Encoder::new(BufWriter::new(File::create(blob_path)?), ZSTD_LEVEL)?;
    enc.include_checksum(true)?;
    enc.multithread(std::thread::available_parallelism().map_or(1, |n| n.get() as u32))?;

    enc.write_all(MAGIC)?;
    enc.write_all(&[FORMAT_VERSION, if is_dir { ROOT_DIR } else { ROOT_FILE }])?;

    let mut stats = BlobStats::default();
    let mut buf = vec![0u8; CHUNK];
    if is_dir {
        for item in analyzer::walk(source, excludes) {
            check_cancel(cancel)?;
            let entry = match item {
                Ok(entry) => entry,
                Err(err) => {
                    stats.skipped.push(skipped(err.path().unwrap_or(source), &err));
                    continue;
                }
            };
            let file_type = entry.file_type();
            if !file_type.is_dir() && !file_type.is_file() {
                continue; // symlinks and junctions are not followed
            }
            let Some(rel) = archive_path(source, entry.path()) else {
                stats.skipped.push(skipped(entry.path(), "path is not valid Unicode"));
                continue;
            };
            if file_type.is_dir() {
                write_header(&mut enc, TAG_DIR, &rel)?;
            } else {
                write_file(&mut enc, entry.path(), &rel, &mut buf, &mut stats, cancel, on_progress)?;
            }
        }
    } else {
        write_file(&mut enc, source, "", &mut buf, &mut stats, cancel, on_progress)?;
    }
    enc.write_all(&[TAG_END])?;
    enc.finish()?.into_inner().map_err(io::IntoInnerError::into_error)?.sync_all()?;

    stats.compressed_bytes = fs::metadata(blob_path)?.len();
    Ok(stats)
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ExtractStats {
    pub files: u64,
    pub bytes: u64,
    /// Files whose target already existed.
    pub existing: u64,
    /// Existing files left untouched because overwriting was off.
    pub kept: u64,
}

/// Decodes the whole blob without writing anything: checks the zstd checksum, the archive
/// structure and every entry path. With `dest`, also counts files that already exist there.
pub fn verify_blob(
    blob_path: &Path,
    dest: Option<&Path>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64),
) -> io::Result<ExtractStats> {
    process_blob(blob_path, dest, None, cancel, on_progress)
}

/// Unpacks a blob into `dest` (a directory, or the target file path for single-file blobs).
/// Each file is written to a temp name and renamed into place. The checksum is only known at
/// the end of the stream, so callers must [`verify_blob`] first.
pub fn extract_blob(
    blob_path: &Path,
    dest: &Path,
    overwrite: bool,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64),
) -> io::Result<ExtractStats> {
    process_blob(blob_path, Some(dest), Some(overwrite), cancel, on_progress)
}

/// `write`: `None` = read only, `Some(overwrite)` = extract.
fn process_blob(
    blob_path: &Path,
    dest: Option<&Path>,
    write: Option<bool>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64),
) -> io::Result<ExtractStats> {
    let mut dec = zstd::Decoder::new(File::open(blob_path)?)?;
    let mut header = [0u8; 6];
    dec.read_exact(&mut header)?;
    if &header[..4] != MAGIC || header[4] != FORMAT_VERSION {
        return Err(invalid("not a PFAB v1 blob"));
    }
    let root_kind = header[5];

    let mut stats = ExtractStats::default();
    let mut buf = vec![0u8; CHUNK];
    loop {
        check_cancel(cancel)?;
        let tag = read_u8(&mut dec)?;
        if tag == TAG_END {
            break;
        }
        let mut raw = vec![0u8; read_u32(&mut dec)? as usize];
        dec.read_exact(&mut raw)?;
        let rel = String::from_utf8(raw).map_err(|_| invalid("entry path is not UTF-8"))?;
        validate_rel(&rel, root_kind)?;
        let target = dest.map(|d| join_rel(d, &rel));

        match tag {
            TAG_DIR => {
                if let (Some(t), Some(_)) = (&target, write) {
                    fs::create_dir_all(t)?;
                }
            }
            TAG_FILE => {
                let size = read_u64(&mut dec)?;
                let mtime = read_u64(&mut dec)?;
                let mut data = (&mut dec).take(size);
                let exists = target.as_ref().is_some_and(|t| t.exists());
                stats.existing += u64::from(exists);
                match (&target, write) {
                    (Some(t), Some(overwrite)) if overwrite || !exists => {
                        write_atomic(t, &mut data, mtime, &mut buf, cancel, on_progress)?
                    }
                    (Some(_), Some(_)) => {
                        stats.kept += 1;
                        drain(&mut data, &mut buf, cancel, on_progress)?;
                    }
                    _ => drain(&mut data, &mut buf, cancel, on_progress)?,
                }
                if data.limit() != 0 {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated blob"));
                }
                stats.files += 1;
                stats.bytes += size;
            }
            _ => return Err(invalid("unknown entry tag")),
        }
    }
    // Read to the end of the frame so zstd verifies the content checksum.
    io::copy(&mut dec, &mut io::sink())?;
    Ok(stats)
}

fn write_atomic(
    target: &Path,
    data: &mut impl Read,
    mtime: u64,
    buf: &mut [u8],
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64),
) -> io::Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut tmp = target.as_os_str().to_owned();
    tmp.push(".pfa-partial");
    let tmp = PathBuf::from(tmp);
    let result = (|| {
        let mut file = File::create(&tmp)?;
        loop {
            check_cancel(cancel)?;
            let n = data.read(buf)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            on_progress(n as u64);
        }
        if mtime > 0 {
            let _ = file.set_modified(UNIX_EPOCH + Duration::from_secs(mtime));
        }
        drop(file);
        fs::rename(&tmp, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn drain(data: &mut impl Read, buf: &mut [u8], cancel: &AtomicBool, on_progress: &mut dyn FnMut(u64)) -> io::Result<()> {
    loop {
        check_cancel(cancel)?;
        let n = data.read(buf)?;
        if n == 0 {
            return Ok(());
        }
        on_progress(n as u64);
    }
}

fn write_file(
    out: &mut impl Write,
    path: &Path,
    rel: &str,
    buf: &mut [u8],
    stats: &mut BlobStats,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64, u64),
) -> io::Result<()> {
    // Open before writing the header so a locked file can be skipped without corrupting the stream.
    let opened = File::open(path).and_then(|f| f.metadata().map(|m| (f, m)));
    let (mut file, meta) = match opened {
        Ok(v) => v,
        Err(err) => {
            stats.skipped.push(skipped(path, err));
            return Ok(());
        }
    };
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    write_header(out, TAG_FILE, rel)?;
    out.write_all(&size.to_le_bytes())?;
    out.write_all(&mtime.to_le_bytes())?;

    let mut remaining = size;
    let mut read_error = None;
    while remaining > 0 {
        check_cancel(cancel)?;
        let want = (buf.len() as u64).min(remaining) as usize;
        let n = match file.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                read_error = Some(err);
                break;
            }
        };
        out.write_all(&buf[..n])?;
        remaining -= n as u64;
        on_progress(n as u64, 0);
    }
    if remaining > 0 {
        // The header already promised `size` bytes; pad so the stream stays aligned.
        let reason = match read_error {
            Some(err) => format!("read failed mid-file, rest zero-filled: {err}"),
            None => "file shrank while being read, rest zero-filled".to_string(),
        };
        stats.skipped.push(skipped(path, reason));
        buf.fill(0);
        while remaining > 0 {
            let n = (buf.len() as u64).min(remaining) as usize;
            out.write_all(&buf[..n])?;
            remaining -= n as u64;
        }
    }
    stats.original_bytes += size;
    stats.file_count += 1;
    on_progress(0, 1);
    Ok(())
}

fn write_header(out: &mut impl Write, tag: u8, rel: &str) -> io::Result<()> {
    let len = u32::try_from(rel.len()).map_err(|_| invalid("path too long"))?;
    out.write_all(&[tag])?;
    out.write_all(&len.to_le_bytes())?;
    out.write_all(rel.as_bytes())
}

/// `path` relative to `root`, '/'-separated; `None` if it is not valid Unicode.
fn archive_path(root: &Path, path: &Path) -> Option<String> {
    let parts = path
        .strip_prefix(root)
        .ok()?
        .components()
        .map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    Some(parts.join("/"))
}

/// Entry paths must stay inside the destination. Only a single-file root may use the empty path.
fn validate_rel(rel: &str, root_kind: u8) -> io::Result<()> {
    if rel.is_empty() {
        return if root_kind == ROOT_FILE { Ok(()) } else { Err(invalid("empty entry path")) };
    }
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains(['\\', ':']) {
            return Err(invalid("unsafe entry path"));
        }
    }
    Ok(())
}

/// Joins a validated entry path; the empty path is the destination itself.
fn join_rel(dest: &Path, rel: &str) -> PathBuf {
    let mut out = dest.to_path_buf();
    if !rel.is_empty() {
        out.extend(rel.split('/'));
    }
    out
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::Error::new(io::ErrorKind::Interrupted, CANCELLED))
    } else {
        Ok(())
    }
}

fn skipped(path: &Path, reason: impl std::fmt::Display) -> SkippedFile {
    SkippedFile {
        path: path.to_string_lossy().into_owned(),
        reason: reason.to_string(),
    }
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

fn read_u8(r: &mut impl Read) -> io::Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64(r: &mut impl Read) -> io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("pfa-compressor-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }

        fn file(&self, rel: &str, data: &[u8]) {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, data).unwrap();
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn pack(source: &Path, excludes: &[String], blob: &Path) -> io::Result<BlobStats> {
        write_blob(source, excludes, blob, &AtomicBool::new(false), &mut |_, _| {})
    }

    fn extract(blob: &Path, dest: &Path) -> io::Result<u64> {
        extract_blob(blob, dest, true, &AtomicBool::new(false), &mut |_| {}).map(|s| s.files)
    }

    #[test]
    fn verify_counts_existing_and_keep_mode_preserves_them() {
        let s = Scratch::new("verify");
        s.file("src/a.txt", b"from backup");
        s.file("src/b.txt", b"also from backup");
        let blob = s.0.join("v.bin");
        pack(&s.0.join("src"), &[], &blob).unwrap();

        let out = s.0.join("out");
        s.file("out/a.txt", b"newer local copy");
        let never = AtomicBool::new(false);
        let check = verify_blob(&blob, Some(&out), &never, &mut |_| {}).unwrap();
        assert_eq!((check.files, check.existing), (2, 1));
        assert!(!out.join("b.txt").exists(), "verify must not write");

        let stats = extract_blob(&blob, &out, false, &never, &mut |_| {}).unwrap();
        assert_eq!(stats.kept, 1);
        assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"newer local copy");
        assert_eq!(fs::read(out.join("b.txt")).unwrap(), b"also from backup");

        extract_blob(&blob, &out, true, &never, &mut |_| {}).unwrap();
        assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"from backup");
        let leftovers = fs::read_dir(&out).unwrap().filter(|e| {
            e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".pfa-partial")
        });
        assert_eq!(leftovers.count(), 0);
    }

    #[test]
    fn directory_round_trip_with_excludes() {
        let s = Scratch::new("roundtrip");
        let src = s.0.join("src");
        let big: Vec<u8> = (0..3 * CHUNK + 17).map(|i| (i % 251) as u8).collect();
        s.file("src/settings.json", b"{\"theme\":\"dark\"}");
        s.file("src/nested/deep/big.bin", &big);
        s.file("src/Cache/junk", b"regenerated");
        fs::create_dir_all(src.join("empty")).unwrap();

        let blob = s.0.join("test.bin");
        let stats = pack(&src, &["cache".into()], &blob).unwrap();
        assert_eq!(stats.file_count, 2);
        assert_eq!(stats.original_bytes, 16 + big.len() as u64);
        assert!(stats.compressed_bytes < stats.original_bytes);
        assert!(stats.skipped.is_empty());

        let out = s.0.join("out");
        assert_eq!(extract(&blob, &out).unwrap(), 2);
        assert_eq!(fs::read(out.join("settings.json")).unwrap(), b"{\"theme\":\"dark\"}");
        assert_eq!(fs::read(out.join("nested/deep/big.bin")).unwrap(), big);
        assert!(out.join("empty").is_dir());
        assert!(!out.join("Cache").exists());
    }

    #[test]
    fn single_file_round_trip() {
        let s = Scratch::new("single");
        s.file(".gitconfig", b"[user]\n\tname = test\n");
        let blob = s.0.join("git.bin");
        pack(&s.0.join(".gitconfig"), &[], &blob).unwrap();

        let restored = s.0.join("restored.gitconfig");
        assert_eq!(extract(&blob, &restored).unwrap(), 1);
        assert_eq!(fs::read(restored).unwrap(), b"[user]\n\tname = test\n");
    }

    #[test]
    fn rejects_path_traversal_entries() {
        let s = Scratch::new("traversal");
        let mut enc = zstd::Encoder::new(Vec::new(), ZSTD_LEVEL).unwrap();
        enc.write_all(MAGIC).unwrap();
        enc.write_all(&[FORMAT_VERSION, ROOT_DIR]).unwrap();
        write_header(&mut enc, TAG_FILE, "../evil.txt").unwrap();
        enc.write_all(&1u64.to_le_bytes()).unwrap();
        enc.write_all(&0u64.to_le_bytes()).unwrap();
        enc.write_all(b"x").unwrap();
        enc.write_all(&[TAG_END]).unwrap();
        let blob = s.0.join("evil.bin");
        fs::write(&blob, enc.finish().unwrap()).unwrap();

        let out = s.0.join("out");
        assert!(verify_blob(&blob, None, &AtomicBool::new(false), &mut |_| {}).is_err());
        assert!(extract(&blob, &out).is_err());
        assert!(!s.0.join("evil.txt").exists());
    }

    #[test]
    fn detects_corruption() {
        let s = Scratch::new("corrupt");
        s.file("src/a.txt", &[7u8; 4096]);
        let blob = s.0.join("a.bin");
        pack(&s.0.join("src"), &[], &blob).unwrap();
        let mut bytes = fs::read(&blob).unwrap();
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0xFF;
        fs::write(&blob, bytes).unwrap();
        assert!(verify_blob(&blob, None, &AtomicBool::new(false), &mut |_| {}).is_err());
    }

    #[test]
    fn cancellation_aborts() {
        let s = Scratch::new("cancel");
        s.file("src/a.txt", b"data");
        let err = write_blob(&s.0.join("src"), &[], &s.0.join("c.bin"), &AtomicBool::new(true), &mut |_, _| {})
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }
}
