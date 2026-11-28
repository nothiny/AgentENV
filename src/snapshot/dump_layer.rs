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
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

/// Where a level records the layer it was packed into or unpacked from.
/// It is not part of the level.
pub(crate) const LAYER_FILE: &str = "layer.json";

/// zstd workers for a level: fixed, so the archive does not depend on the
/// node's CPUs.
const ZSTD_WORKERS: u32 = 4;
const PACK_BUFFER: usize = 1 << 20;

/// A level packed into an archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PackedLevel {
    /// `sha256:<hex>` of the archive.
    pub digest: String,
    pub bytes: u64,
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
    let file = File::create(archive).with_context(|| format!("create {}", archive.display()))?;
    let writer = BufWriter::with_capacity(
        PACK_BUFFER,
        Hashing {
            inner: file,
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
    hashing
        .inner
        .sync_data()
        .context("sync dump level archive")?;
    Ok(PackedLevel {
        digest: format!("sha256:{}", hex::encode(hashing.hasher.finalize())),
        bytes: hashing.bytes,
    })
}

fn append_level<W: Write>(dir: &Path, names: &[std::ffi::OsString], writer: W) -> Result<W> {
    let mut builder = tar::Builder::new(writer);
    builder.follow_symlinks(false);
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

/// A writer that hashes what it writes.
struct Hashing {
    inner: File,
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
}
