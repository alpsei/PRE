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
//!
//! **Splitting (ADL-0009):** FAT32 cannot hold a file of 4 GiB or more, so the compressed stream is
//! written through a [`SplitWriter`] that starts a new file every [`PART_SIZE`] bytes:
//! `app_x.bin.part1`, `app_x.bin.part2`, ... The parts are plain byte slices of one zstd frame, so
//! reading them back in order through a [`PartsReader`] reproduces the original stream and the
//! zstd content checksum still covers the whole blob. A blob that fits in one part is stored as a
//! plain `app_x.bin`, exactly as before.

use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, UNIX_EPOCH};

use crate::analyzer;
use crate::manifest::BlobPart;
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

/// Size at which a blob is split into a new part file: 2 GiB, half of FAT32's 4 GiB file limit.
pub const PART_SIZE: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct BlobStats {
    pub original_bytes: u64,
    /// Total size of all part files.
    pub compressed_bytes: u64,
    pub file_count: u64,
    pub skipped: Vec<SkippedFile>,
    /// Empty when the blob is a single `.bin` file; otherwise the `.partN` files in order.
    pub parts: Vec<BlobPart>,
    /// blake3 (hex) of a single-file blob, computed while writing. `None` for split blobs
    /// (each part carries its own).
    pub blake3: Option<String>,
}

/// `<blob>.part<n>` next to `blob_path` (`n` starts at 1).
fn part_path(blob_path: &Path, n: usize) -> PathBuf {
    let mut name = blob_path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".part{n}"));
    blob_path.with_file_name(name)
}

/// Writes one byte stream across `<blob>.part1`, `.part2`, ... starting a new file whenever the
/// current one holds `part_size` bytes. Parts are created lazily, so there is never an empty one.
struct SplitWriter {
    blob_path: PathBuf,
    part_size: u64,
    file: Option<File>,
    written: u64,
    /// blake3 of the bytes written to the current part.
    hasher: blake3::Hasher,
    closed: Vec<BlobPart>,
}

impl SplitWriter {
    fn new(blob_path: &Path, part_size: u64) -> Self {
        SplitWriter {
            blob_path: blob_path.to_path_buf(),
            part_size: part_size.max(1),
            file: None,
            written: 0,
            hasher: blake3::Hasher::new(),
            closed: Vec::new(),
        }
    }

    fn open_next(&mut self) -> io::Result<()> {
        let n = self.closed.len() + 1;
        self.file = Some(File::create(part_path(&self.blob_path, n))?);
        self.written = 0;
        self.hasher.reset();
        Ok(())
    }

    fn close_part(&mut self) -> io::Result<()> {
        if let Some(file) = self.file.take() {
            file.sync_all()?;
            let n = self.closed.len() + 1;
            let name = part_path(&self.blob_path, n).file_name().unwrap_or_default().to_string_lossy().into_owned();
            let blake3 = Some(self.hasher.finalize().to_hex().to_string());
            self.closed.push(BlobPart { file: name, size_bytes: self.written, blake3 });
        }
        Ok(())
    }

    /// Closes the last part and returns every part written, in order.
    fn finish(mut self) -> io::Result<Vec<BlobPart>> {
        self.close_part()?;
        Ok(self.closed)
    }
}

impl Write for SplitWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.file.is_some() && self.written >= self.part_size {
            self.close_part()?;
        }
        if self.file.is_none() {
            self.open_next()?;
        }
        let room = (self.part_size - self.written).min(buf.len() as u64) as usize;
        let n = self.file.as_mut().expect("part is open").write(&buf[..room])?;
        self.hasher.update(&buf[..n]); // hash exactly what the file accepted
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.as_mut().map_or(Ok(()), Write::flush)
    }
}

/// Best-effort removal of `<blob>.part1`, `.part2`, ... (stops at the first one that is missing).
fn remove_parts(blob_path: &Path) {
    for n in 1.. {
        if fs::remove_file(part_path(blob_path, n)).is_err() {
            break;
        }
    }
}

/// Packs `source` (directory or single file) into the blob `blob_path`, applying `excludes` like the
/// analyzer. The output is split into `<blob_path>.partN` files of at most `part_size` bytes; if it
/// fits in one part it is stored as `blob_path` itself and `BlobStats::parts` is empty.
/// Locked/unreadable files are recorded in `skipped` rather than failing the blob; write errors and
/// cancellation (`ErrorKind::Interrupted`) abort it, leaving no part files behind.
/// `on_progress(bytes, files)` receives deltas.
pub fn write_blob(
    source: &Path,
    excludes: &[String],
    blob_path: &Path,
    part_size: u64,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64, u64),
) -> io::Result<BlobStats> {
    let finished = write_parts(source, excludes, blob_path, part_size, cancel, on_progress).and_then(|mut stats| {
        if stats.parts.len() == 1 {
            // Small blobs keep the plain `.bin` name (and the 1.0 manifest shape).
            fs::rename(part_path(blob_path, 1), blob_path)?;
            stats.blake3 = stats.parts.pop().and_then(|p| p.blake3);
        }
        Ok(stats)
    });
    if finished.is_err() {
        remove_parts(blob_path);
        let _ = fs::remove_file(blob_path);
    }
    finished
}

fn write_parts(
    source: &Path,
    excludes: &[String],
    blob_path: &Path,
    part_size: u64,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64, u64),
) -> io::Result<BlobStats> {
    let is_dir = fs::symlink_metadata(source)?.is_dir();
    let sink = BufWriter::with_capacity(CHUNK, SplitWriter::new(blob_path, part_size));
    let mut enc = zstd::Encoder::new(sink, ZSTD_LEVEL)?;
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
    let parts = enc.finish()?.into_inner().map_err(io::IntoInnerError::into_error)?.finish()?;

    stats.compressed_bytes = parts.iter().map(|p| p.size_bytes).sum();
    stats.parts = parts;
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
    /// Files not written because the entry filter refused them (cross-OS restores). Still counted in `files`.
    pub filtered: u64,
}

/// Decides per archive entry (path relative to the blob root, '/'-separated) whether it may be
/// written; `Err` carries the reason that is reported for the skipped entry.
pub type EntryFilter<'a> = dyn Fn(&str) -> Result<(), String> + 'a;

/// At most this many skipped entries are listed individually (all are counted in `filtered`).
const MAX_LISTED_SKIPS: usize = 200;

/// The files that make up a blob, in stream order: the single file `dir/blob_file`, or
/// `dir/<part.file>` for each part of a split blob.
pub fn part_paths(dir: &Path, blob_file: &str, parts: &[BlobPart]) -> Vec<PathBuf> {
    if parts.is_empty() {
        vec![dir.join(blob_file)]
    } else {
        parts.iter().map(|p| dir.join(&p.file)).collect()
    }
}

/// Reads several files as one continuous stream, opening each only when the previous one ends.
struct PartsReader<'a> {
    paths: &'a [PathBuf],
    next: usize,
    current: Option<File>,
}

impl Read for PartsReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.current.is_none() {
                let Some(path) = self.paths.get(self.next) else {
                    return Ok(0);
                };
                let file = File::open(path)
                    .map_err(|e| io::Error::new(e.kind(), format!("cannot open {}: {e}", path.display())))?;
                self.current = Some(file);
                self.next += 1;
            }
            let n = self.current.as_mut().expect("part is open").read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            self.current = None; // this part is exhausted; continue with the next one
        }
    }
}

/// Decodes the whole blob (all of its `parts`, in order) without writing anything: checks the zstd
/// checksum, the archive structure and every entry path. With `dest`, also counts files that
/// already exist there.
pub fn verify_blob(
    parts: &[PathBuf],
    dest: Option<&Path>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64),
) -> io::Result<ExtractStats> {
    process_blob(parts, dest, None, None, &mut Vec::new(), cancel, on_progress)
}

/// [`verify_blob`] that also applies `filter`, so a cross-OS restore (or its dry run) learns exactly
/// which entries would be skipped and why, without writing anything.
pub fn verify_blob_filtered(
    parts: &[PathBuf],
    dest: Option<&Path>,
    filter: &EntryFilter,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64),
) -> io::Result<(ExtractStats, Vec<SkippedFile>)> {
    let mut skipped = Vec::new();
    let stats = process_blob(parts, dest, None, Some(filter), &mut skipped, cancel, on_progress)?;
    Ok((stats, skipped))
}

/// Unpacks a blob into `dest` (a directory, or the target file path for single-file blobs).
/// Each file is written to a temp name and renamed into place. The checksum is only known at
/// the end of the stream, so callers must [`verify_blob`] first.
pub fn extract_blob(
    parts: &[PathBuf],
    dest: &Path,
    overwrite: bool,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64),
) -> io::Result<ExtractStats> {
    process_blob(parts, Some(dest), Some(overwrite), None, &mut Vec::new(), cancel, on_progress)
}

/// [`extract_blob`] that asks `filter` about every entry first. Refused entries are not written;
/// they are returned (up to [`MAX_LISTED_SKIPS`]) with the reason, and counted in `filtered`.
pub fn extract_blob_filtered(
    parts: &[PathBuf],
    dest: &Path,
    overwrite: bool,
    filter: &EntryFilter,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64),
) -> io::Result<(ExtractStats, Vec<SkippedFile>)> {
    let mut skipped = Vec::new();
    let stats = process_blob(parts, Some(dest), Some(overwrite), Some(filter), &mut skipped, cancel, on_progress)?;
    Ok((stats, skipped))
}

/// Reads the file entry `rel` (e.g. `extensions.json`) out of a blob without extracting anything.
/// `Ok(None)` when the blob has no such file; an entry larger than `max_bytes` is an error.
pub fn read_entry(parts: &[PathBuf], rel: &str, max_bytes: u64) -> io::Result<Option<Vec<u8>>> {
    if parts.is_empty() {
        return Err(invalid("blob has no files"));
    }
    let mut dec = zstd::Decoder::new(PartsReader { paths: parts, next: 0, current: None })?;
    let mut header = [0u8; 6];
    dec.read_exact(&mut header)?;
    if &header[..4] != MAGIC || header[4] != FORMAT_VERSION {
        return Err(invalid("not a PFAB v1 blob"));
    }
    let never = AtomicBool::new(false);
    let mut buf = vec![0u8; CHUNK];
    loop {
        let tag = read_u8(&mut dec)?;
        if tag == TAG_END {
            return Ok(None);
        }
        let mut raw = vec![0u8; read_u32(&mut dec)? as usize];
        dec.read_exact(&mut raw)?;
        let path = String::from_utf8(raw).map_err(|_| invalid("entry path is not UTF-8"))?;
        match tag {
            TAG_DIR => {}
            TAG_FILE => {
                let size = read_u64(&mut dec)?;
                let _mtime = read_u64(&mut dec)?;
                if path == rel {
                    if size > max_bytes {
                        return Err(invalid("entry is larger than expected"));
                    }
                    let mut data = vec![0u8; size as usize];
                    dec.read_exact(&mut data)?;
                    return Ok(Some(data));
                }
                drain(&mut (&mut dec).take(size), &mut buf, &never, &mut |_| {})?;
            }
            _ => return Err(invalid("unknown entry tag")),
        }
    }
}

/// `write`: `None` = read only, `Some(overwrite)` = extract.
fn process_blob(
    parts: &[PathBuf],
    dest: Option<&Path>,
    write: Option<bool>,
    filter: Option<&EntryFilter>,
    skipped_out: &mut Vec<SkippedFile>,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64),
) -> io::Result<ExtractStats> {
    if parts.is_empty() {
        return Err(invalid("blob has no files"));
    }
    let mut dec = zstd::Decoder::new(PartsReader { paths: parts, next: 0, current: None })?;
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
        let refused = filter.and_then(|f| f(&rel).err());
        let mut note_skip = |reason: String, stats: &mut ExtractStats, is_file: bool| {
            stats.filtered += u64::from(is_file);
            if skipped_out.len() < MAX_LISTED_SKIPS {
                skipped_out.push(SkippedFile { path: rel.clone(), reason });
            }
        };

        match tag {
            TAG_DIR => match refused {
                Some(reason) => note_skip(reason, &mut stats, false),
                None => {
                    if let (Some(t), Some(_)) = (&target, write) {
                        fs::create_dir_all(t)?;
                    }
                }
            },
            TAG_FILE => {
                let size = read_u64(&mut dec)?;
                let mtime = read_u64(&mut dec)?;
                let mut data = (&mut dec).take(size);
                if let Some(reason) = refused {
                    drain(&mut data, &mut buf, cancel, on_progress)?;
                    if data.limit() != 0 {
                        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated blob"));
                    }
                    note_skip(reason, &mut stats, true);
                    stats.files += 1;
                    stats.bytes += size;
                    continue;
                }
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
        pack_split(source, excludes, blob, PART_SIZE)
    }

    fn pack_split(source: &Path, excludes: &[String], blob: &Path, part_size: u64) -> io::Result<BlobStats> {
        write_blob(source, excludes, blob, part_size, &AtomicBool::new(false), &mut |_, _| {})
    }

    fn one(blob: &Path) -> Vec<PathBuf> {
        vec![blob.to_path_buf()]
    }

    fn extract(blob: &Path, dest: &Path) -> io::Result<u64> {
        extract_blob(&one(blob), dest, true, &AtomicBool::new(false), &mut |_| {}).map(|s| s.files)
    }

    #[test]
    fn the_entry_filter_skips_refused_files_and_dirs_and_reports_why() {
        let s = Scratch::new("filter");
        s.file("src/settings.json", b"{}");
        s.file("src/snippets/a.json", b"[]");
        s.file("src/globalStorage/state.vscdb", &[9u8; 5000]);
        s.file("src/lib/native.dll", b"MZ");
        let blob = s.0.join("f.bin");
        pack(&s.0.join("src"), &[], &blob).unwrap();

        let dest = s.0.join("out");
        let filter = |rel: &str| -> Result<(), String> {
            if rel.starts_with("globalStorage") || rel.ends_with(".dll") || rel == "lib" { Err(format!("no: {rel}")) } else { Ok(()) }
        };
        let (stats, skipped) =
            extract_blob_filtered(&one(&blob), &dest, true, &filter, &AtomicBool::new(false), &mut |_| {}).unwrap();

        assert_eq!((stats.files, stats.filtered), (4, 2));
        assert!(dest.join("settings.json").is_file() && dest.join("snippets/a.json").is_file());
        assert!(!dest.join("globalStorage").exists() && !dest.join("lib").exists());
        let mut why: Vec<_> = skipped.iter().map(|f| f.path.as_str()).collect();
        why.sort();
        assert_eq!(why, ["globalStorage", "globalStorage/state.vscdb", "lib", "lib/native.dll"]);
        assert!(skipped.iter().all(|f| f.reason.starts_with("no: ")));
        // The unfiltered path is untouched: same blob, everything extracted.
        assert_eq!(extract(&blob, &s.0.join("all")).unwrap(), 4);
        assert!(s.0.join("all/lib/native.dll").is_file());
    }

    #[test]
    fn a_single_entry_can_be_read_without_extracting() {
        let s = Scratch::new("entry");
        s.file("src/a.txt", &[1u8; 70_000]);
        s.file("src/extensions.json", br#"[{"identifier":{"id":"ms-python.python"}}]"#);
        s.file("src/z/extensions.json", b"nested, not the root one");
        let blob = s.0.join("e.bin");
        pack(&s.0.join("src"), &[], &blob).unwrap();

        let got = read_entry(&one(&blob), "extensions.json", 1 << 20).unwrap().unwrap();
        assert_eq!(got, br#"[{"identifier":{"id":"ms-python.python"}}]"#);
        assert_eq!(read_entry(&one(&blob), "nope.json", 1 << 20).unwrap(), None);
        assert!(read_entry(&one(&blob), "a.txt", 100).is_err(), "size cap");
        assert!(!s.0.join("out").exists());
    }

    fn verify(parts: &[PathBuf]) -> io::Result<ExtractStats> {
        verify_blob(parts, None, &AtomicBool::new(false), &mut |_| {})
    }

    /// Deterministic bytes that zstd cannot shrink, so compressed size tracks input size.
    fn noise(len: usize) -> Vec<u8> {
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x >> 24) as u8
            })
            .collect()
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
        let check = verify_blob(&one(&blob), Some(&out), &never, &mut |_| {}).unwrap();
        assert_eq!((check.files, check.existing), (2, 1));
        assert!(!out.join("b.txt").exists(), "verify must not write");

        let stats = extract_blob(&one(&blob), &out, false, &never, &mut |_| {}).unwrap();
        assert_eq!(stats.kept, 1);
        assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"newer local copy");
        assert_eq!(fs::read(out.join("b.txt")).unwrap(), b"also from backup");

        extract_blob(&one(&blob), &out, true, &never, &mut |_| {}).unwrap();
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
        assert!(verify(&one(&blob)).is_err());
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
        assert!(verify(&one(&blob)).is_err());
    }

    #[test]
    fn cancellation_aborts() {
        let s = Scratch::new("cancel");
        s.file("src/a.txt", b"data");
        let err = write_blob(&s.0.join("src"), &[], &s.0.join("c.bin"), PART_SIZE, &AtomicBool::new(true), &mut |_, _| {})
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }

    // ---- split blobs (FAT32) ----------------------------------------------------------------

    #[test]
    fn the_split_threshold_is_two_gib_and_fits_fat32() {
        assert_eq!(PART_SIZE, 2048 * 1024 * 1024);
        assert!(PART_SIZE < 4 * 1024 * 1024 * 1024, "FAT32 files must stay under 4 GiB");
    }

    #[test]
    fn small_blobs_keep_their_plain_bin_name() {
        let s = Scratch::new("small");
        s.file("src/a.txt", b"tiny");
        let blob = s.0.join("app_x.bin");
        let stats = pack(&s.0.join("src"), &[], &blob).unwrap();

        assert!(stats.parts.is_empty(), "a blob that fits in one part is not described as split");
        assert!(blob.is_file());
        assert!(!part_path(&blob, 1).exists());
        assert_eq!(stats.compressed_bytes, fs::metadata(&blob).unwrap().len());
        assert_eq!(part_paths(&s.0, "app_x.bin", &stats.parts), [blob]);
    }

    #[test]
    fn large_blobs_are_split_and_round_trip_byte_for_byte() {
        let s = Scratch::new("split");
        let big = noise(700_000);
        s.file("src/big.bin", &big);
        s.file("src/nested/small.txt", b"hello");
        fs::create_dir_all(s.0.join("src/empty")).unwrap();
        let blob = s.0.join("app_x.bin");
        let part_size = 64 * 1024;

        let stats = pack_split(&s.0.join("src"), &[], &blob, part_size).unwrap();

        assert!(stats.parts.len() >= 10, "{} parts", stats.parts.len());
        assert!(!blob.exists(), "a split blob has no plain .bin file");
        let last = stats.parts.len() - 1;
        for (i, part) in stats.parts.iter().enumerate() {
            assert_eq!(part.file, format!("app_x.bin.part{}", i + 1));
            let on_disk = fs::metadata(s.0.join(&part.file)).unwrap().len();
            assert_eq!(on_disk, part.size_bytes);
            assert!(part.size_bytes <= part_size);
            if i < last {
                assert_eq!(part.size_bytes, part_size, "every part but the last is full");
            } else {
                assert!(part.size_bytes > 0, "no empty trailing part");
            }
        }
        assert_eq!(stats.compressed_bytes, stats.parts.iter().map(|p| p.size_bytes).sum::<u64>());
        assert_eq!(fs::read_dir(&s.0).unwrap().filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().starts_with("app_x")).count(), stats.parts.len());

        let paths = part_paths(&s.0, "app_x.bin", &stats.parts);
        let checked = verify(&paths).unwrap();
        assert_eq!((checked.files, checked.bytes), (2, big.len() as u64 + 5));

        let out = s.0.join("out");
        let extracted = extract_blob(&paths, &out, true, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(extracted.files, 2);
        assert_eq!(fs::read(out.join("big.bin")).unwrap(), big);
        assert_eq!(fs::read(out.join("nested/small.txt")).unwrap(), b"hello");
        assert!(out.join("empty").is_dir());
    }

    #[test]
    fn split_writer_cuts_exactly_at_the_threshold() {
        let s = Scratch::new("cuts");
        let cases: [(usize, &[u64]); 6] =
            [(0, &[]), (99, &[99]), (100, &[100]), (101, &[100, 1]), (250, &[100, 100, 50]), (300, &[100, 100, 100])];
        for (len, expected) in cases {
            let blob = s.0.join(format!("w{len}.bin"));
            let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let mut writer = SplitWriter::new(&blob, 100);
            writer.write_all(&data).unwrap();
            let parts = writer.finish().unwrap();

            let sizes: Vec<u64> = parts.iter().map(|p| p.size_bytes).collect();
            assert_eq!(sizes, expected, "{len} bytes");
            let joined: Vec<u8> = parts.iter().flat_map(|p| fs::read(s.0.join(&p.file)).unwrap()).collect();
            assert_eq!(joined, data, "parts concatenate back to the original stream ({len} bytes)");
        }
    }

    #[test]
    fn missing_truncated_or_reordered_parts_fail_verification() {
        let s = Scratch::new("badparts");
        s.file("src/big.bin", &noise(400_000));
        let blob = s.0.join("app_x.bin");
        let stats = pack_split(&s.0.join("src"), &[], &blob, 64 * 1024).unwrap();
        let paths = part_paths(&s.0, "app_x.bin", &stats.parts);
        assert!(paths.len() >= 4);
        let original: Vec<Vec<u8>> = paths.iter().map(|p| fs::read(p).unwrap()).collect();
        let restore = || paths.iter().zip(&original).for_each(|(p, b)| fs::write(p, b).unwrap());
        verify(&paths).expect("intact parts verify");

        fs::remove_file(&paths[1]).unwrap();
        let err = verify(&paths).unwrap_err();
        assert!(err.to_string().contains("app_x.bin.part2"), "{err}");
        restore();

        fs::write(&paths[2], &original[2][..original[2].len() / 2]).unwrap();
        assert!(verify(&paths).is_err(), "a truncated part must not verify");
        restore();

        fs::write(&paths[0], &original[1]).unwrap();
        fs::write(&paths[1], &original[0]).unwrap();
        assert!(verify(&paths).is_err(), "swapped parts must not verify");
        restore();

        let last = paths.len() - 1;
        assert!(verify(&paths[..last]).is_err(), "a backup missing its last part must not verify");
        verify(&paths).expect("restored parts verify again");
    }

    fn files_named(dir: &Path, prefix: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(prefix))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_write_failing_after_some_parts_removes_those_parts() {
        let s = Scratch::new("cleanup");
        s.file("src/big.bin", &noise(500_000));
        let blob = s.0.join("x.bin");
        // Part 3 cannot be created (a directory sits at that name), as if the disk filled up or
        // the stick was pulled after two parts had been written.
        fs::create_dir(part_path(&blob, 3)).unwrap();

        let err = pack_split(&s.0.join("src"), &[], &blob, 64 * 1024).unwrap_err();
        assert_ne!(err.kind(), io::ErrorKind::Interrupted, "{err}");

        // Parts 1 and 2 were really written and are now gone; only the obstacle we put there remains.
        assert_eq!(files_named(&s.0, "x.bin"), ["x.bin.part3"]);
        assert!(part_path(&blob, 3).is_dir());
        assert!(!blob.exists());
    }

    #[test]
    fn cancelling_between_chunks_aborts_cleanly() {
        let s = Scratch::new("cancelchunks");
        // Larger than one 1 MiB read chunk, so a cancellation check runs after the first chunk.
        s.file("src/big.bin", &noise(2 * CHUNK + 5000));
        let blob = s.0.join("x.bin");
        let cancel = AtomicBool::new(false);
        let err = write_blob(&s.0.join("src"), &[], &blob, 64 * 1024, &cancel, &mut |bytes, _| {
            if bytes > 0 {
                cancel.store(true, Ordering::SeqCst);
            }
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
        assert!(files_named(&s.0, "x.bin").is_empty(), "{:?}", files_named(&s.0, "x.bin"));
    }

    #[test]
    fn remove_parts_stops_at_the_first_gap() {
        let s = Scratch::new("removeparts");
        let blob = s.0.join("x.bin");
        for n in [1, 2, 3, 5] {
            fs::write(part_path(&blob, n), b"x").unwrap();
        }
        remove_parts(&blob);
        assert!(!part_path(&blob, 1).exists() && !part_path(&blob, 3).exists());
        assert!(part_path(&blob, 5).exists());
    }

    #[test]
    fn an_empty_part_list_is_rejected() {
        assert!(verify(&[]).is_err());
    }
}
