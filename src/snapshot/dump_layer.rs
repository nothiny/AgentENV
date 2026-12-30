//! Levels of a container snapshot's dump chain as repository layers.
//!
//! A level is the CRIU images of one dump without its parent: the regular
//! files of its directory, whose `parent` link (a directory) leads to the
//! level below. Packing one is deterministic, so a level packed again (by a
//! later snapshot whose chain has it, or by the store when the repository
//! lacks it) gets the same digest, and the repository stores it once.
//! The archive keeps each file's name, mode and contents, which is all a
//! restore reads.

use std::fs::File;
use std::io::{BufWriter, Write};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use std::sync::Arc;

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

use crate::snapshot::DumpLayerFile;

/// Where a level records the layer it was packed into or unpacked from.
/// It is not part of the level.
pub(crate) const LAYER_FILE: &str = "layer.json";

/// zstd workers for a level: fixed, so the archive does not depend on the
/// node's CPUs.
const ZSTD_WORKERS: u32 = 4;
const PACK_BUFFER: usize = 1 << 20;
const WRITE_BEHIND_CHUNK: u64 = 32 << 20;

/// A level packed into an archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PackedLevel {
    /// `sha256:<hex>` of the archive.
    pub digest: String,
    pub bytes: u64,
    /// Where each file's contents are, for an uncompressed archive.
    pub files: Vec<DumpLayerFile>,
}

/// Reads ranges of one dump layer where it is stored.
#[async_trait::async_trait]
pub trait LayerRangeReader: Send + Sync {
    async fn read(&self, offset: u64, len: u64) -> Result<Vec<u8>>;
}

/// A launch's way to a layer left in the repository (see
/// [`crate::snapshot::DumpLayerBinding::LazyRange`]).
#[derive(Clone)]
pub struct DumpLayerSource(pub Arc<dyn LayerRangeReader>);

impl std::fmt::Debug for DumpLayerSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DumpLayerSource")
    }
}

/// Packs the level in `dir` into `archive`: a tar of its regular files in
/// name order, zstd-compressed if `compressed`.
pub(crate) async fn pack_level(
    dir: PathBuf,
    archive: PathBuf,
    compressed: bool,
) -> Result<PackedLevel> {
    tokio::task::spawn_blocking(move || pack_level_blocking(&dir, &archive, compressed))
        .await
        .context("join dump level packing")?
}

fn pack_level_blocking(dir: &Path, archive: &Path, compressed: bool) -> Result<PackedLevel> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        // The record and a record being written are not the level's.
        if !name.to_string_lossy().starts_with(LAYER_FILE) {
            names.push(name);
        }
    }
    names.sort();
    // A tar of short names is a 512-byte header and the contents, padded
    // to 512 bytes, per file.
    let mut files = Vec::with_capacity(names.len());
    let mut at = 0u64;
    let indexable = !compressed && names.iter().all(|name| name.len() < 100);
    for name in &names {
        let size = std::fs::metadata(dir.join(name))
            .with_context(|| format!("read {}", dir.join(name).display()))?
            .len();
        files.push(DumpLayerFile {
            name: name.to_string_lossy().into_owned(),
            offset: at + 512,
            size,
        });
        at += 512 + size.div_ceil(512) * 512;
    }
    if !indexable {
        files.clear();
    }
    let file = File::create(archive).with_context(|| format!("create {}", archive.display()))?;
    let writer = BufWriter::with_capacity(
        PACK_BUFFER,
        Hashing {
            inner: WriteBehind::new(file),
            hasher: Sha256::new(),
            bytes: 0,
        },
    );
    let writer = if compressed {
        let mut encoder =
            zstd::stream::Encoder::new(writer, 1).context("start zstd compression")?;
        encoder
            .multithread(ZSTD_WORKERS)
            .context("compress with several threads")?;
        append_level(dir, &names, encoder)?
            .finish()
            .context("finish zstd compression")?
    } else {
        append_level(dir, &names, writer)?
    };
    let hashing = writer
        .into_inner()
        .map_err(|err| err.into_error())
        .context("flush dump level archive")?;
    hashing.inner.finish().context("sync dump level archive")?;
    Ok(PackedLevel {
        digest: format!("sha256:{}", hex::encode(hashing.hasher.finalize())),
        bytes: hashing.bytes,
        files,
    })
}

fn append_level<W: Write>(dir: &Path, names: &[std::ffi::OsString], writer: W) -> Result<W> {
    let mut builder = tar::Builder::new(writer);
    builder.follow_symlinks(false);
    // Disable GNU sparse headers so uncompressed file offsets remain strictly
    // `512 + align512(size)` and match the deterministic lazy range index.
    builder.sparse(false);
    // Without times or owners: linking a level into another chain changes
    // its files' ctime, and must not change its digest.
    builder.mode(tar::HeaderMode::Deterministic);
    for name in names {
        builder
            .append_path_with_name(dir.join(name), name)
            .with_context(|| format!("archive {}", dir.join(name).display()))?;
    }
    builder.into_inner().context("finish dump level archive")
}

/// Streams sequential writeback behind active writes (matching `container/snapshot.rs`)
/// so large level archives do not stall on a single dirty-page flush burst at the end.
struct WriteBehind {
    file: File,
    written: u64,
    flushing: u64,
}

impl WriteBehind {
    fn new(file: File) -> Self {
        Self {
            file,
            written: 0,
            flushing: 0,
        }
    }

    #[cfg(target_os = "linux")]
    fn sync_range(&self, offset: u64, len: u64, flags: libc::c_uint) {
        // SAFETY: `self.file` stays open for the duration of the syscall.
        unsafe {
            libc::sync_file_range(
                self.file.as_raw_fd(),
                offset as libc::off64_t,
                len as libc::off64_t,
                flags,
            );
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn sync_range(&self, _offset: u64, _len: u64, _flags: u32) {}

    fn finish(self) -> std::io::Result<File> {
        self.file.sync_data()?;
        Ok(self.file)
    }
}

impl Write for WriteBehind {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = self.file.write(buf)?;
        self.written += written as u64;
        while self.written - self.flushing >= WRITE_BEHIND_CHUNK {
            #[cfg(target_os = "linux")]
            {
                self.sync_range(
                    self.flushing,
                    WRITE_BEHIND_CHUNK,
                    libc::SYNC_FILE_RANGE_WRITE,
                );
                if self.flushing >= 2 * WRITE_BEHIND_CHUNK {
                    self.sync_range(
                        self.flushing - 2 * WRITE_BEHIND_CHUNK,
                        WRITE_BEHIND_CHUNK,
                        libc::SYNC_FILE_RANGE_WAIT_BEFORE
                            | libc::SYNC_FILE_RANGE_WRITE
                            | libc::SYNC_FILE_RANGE_WAIT_AFTER,
                    );
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                self.sync_range(self.flushing, WRITE_BEHIND_CHUNK, 0);
            }
            self.flushing += WRITE_BEHIND_CHUNK;
        }
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// A writer that hashes what it writes.
struct Hashing {
    inner: WriteBehind,
    hasher: Sha256,
    bytes: u64,
}

impl Write for Hashing {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.hasher.update(&buf[..written]);
        self.bytes += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir.join("parent-level"))?;
        std::fs::write(dir.join("pages-1.img"), vec![7u8; 300_000])?;
        std::fs::write(dir.join("core-1.img"), b"core")?;
        std::fs::write(dir.join(LAYER_FILE), b"{}")?;
        std::os::unix::fs::symlink("parent-level", dir.join("parent"))?;
        Ok(())
    }

    #[tokio::test]
    async fn a_level_packs_to_the_same_digest_every_time() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("level");
        level(&dir)?;
        for compressed in [false, true] {
            let a = pack_level(dir.clone(), temp.path().join("a"), compressed).await?;
            let b = pack_level(dir.clone(), temp.path().join("b"), compressed).await?;
            assert_eq!(a, b);
            assert_eq!(a.bytes, std::fs::metadata(temp.path().join("a"))?.len());
        }
        Ok(())
    }

    #[tokio::test]
    async fn an_uncompressed_level_says_where_each_file_is() -> Result<()> {
        use std::os::unix::fs::FileExt;
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("level");
        level(&dir)?;
        let archive = temp.path().join("a.tar");
        let packed = pack_level(dir.clone(), archive.clone(), false).await?;
        assert_eq!(packed.files.len(), 2);
        let file = File::open(&archive)?;
        for entry in &packed.files {
            let mut got = vec![0u8; entry.size as usize];
            file.read_exact_at(&mut got, entry.offset)?;
            assert_eq!(got, std::fs::read(dir.join(&entry.name))?, "{}", entry.name);
        }
        let compressed = pack_level(dir, temp.path().join("b"), true).await?;
        assert!(compressed.files.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn a_level_holds_only_its_own_images() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("level");
        level(&dir)?;
        let archive = temp.path().join("a.tar");
        pack_level(dir, archive.clone(), false).await?;
        let mut tar = tar::Archive::new(File::open(&archive)?);
        let mut names = tar
            .entries()?
            .map(|entry| Ok(entry?.path()?.to_string_lossy().into_owned()))
            .collect::<Result<Vec<_>>>()?;
        names.sort();
        assert_eq!(names, ["core-1.img", "pages-1.img"]);
        Ok(())
    }

    #[tokio::test]
    async fn a_sparse_file_keeps_exact_tar_offsets() -> Result<()> {
        use std::os::unix::fs::FileExt;
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("level");
        std::fs::create_dir_all(&dir)?;

        // Create a genuinely sparse file with a 1 MiB hole followed by data,
        // plus a trailing file whose tar offset would drift if GNU sparse
        // headers were emitted.
        let sparse_path = dir.join("pages-1.img");
        let sparse = File::create(&sparse_path)?;
        sparse.set_len(2 << 20)?;
        sparse.write_all_at(b"head-marker", 0)?;
        sparse.write_all_at(b"tail-marker", (1 << 20) + 4096)?;
        drop(sparse);
        std::fs::write(dir.join("z-tail.img"), b"trailing-payload")?;

        let archive = temp.path().join("sparse.tar");
        let packed = pack_level(dir.clone(), archive.clone(), false).await?;
        assert_eq!(packed.files.len(), 2);

        let file = File::open(&archive)?;
        for entry in &packed.files {
            let mut got = vec![0u8; entry.size as usize];
            file.read_exact_at(&mut got, entry.offset)?;
            assert_eq!(got, std::fs::read(dir.join(&entry.name))?, "{}", entry.name);
        }
        Ok(())
    }
}
