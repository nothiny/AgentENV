//! Memory snapshots of container sandboxes.
//!
//! A snapshot is captured like a full fork, in one frozen window: the
//! processes are dumped with CRIU, the writable volumes and the rootfs sealed.
//! The snapshot pipeline then stores it like a Firecracker one:
//! - `vm_state` is a tar of the CRIU images, compressed with zstd if the
//!   node's `container.dump_compression` says so; or, with
//!   `container.snapshot_dump_layout = "chain"`, an index of the dump
//!   chain's levels, each a content-addressed layer of the repository
//!   ([`dump_layers`]) that every snapshot whose chain has it shares;
//! - the rootfs is the sealed OverlayBD stack;
//! - read-only attached drives are attached drives;
//! - volumes are published by the volume catalog;
//! - there is no memory image, since the CRIU images hold the memory;
//! - [`ContainerSnapshotSection`] records what a restore must rebuild.
//!
//! A sandbox launched from the snapshot is a new container (own ID, token,
//! rootfs upper, volumes, network slot, cgroup) that `runc restore`s the
//! images. Launches on one node share one unpacked copy of them (see
//! [`super::dumps`]). CRIU restores exactly the mounts it dumped, so the
//! launch's drives must bind at the same paths, read-only where they were.

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::cfg::DumpCompression;
use crate::snapshot::dump_layer::pack_level;
use crate::snapshot::{
    ContainerSnapshotMount, ContainerSnapshotSection, DumpLayerBinding, DumpLayerRef,
};
use crate::types::ExtraDrive;

/// The file in a tools image that names its release.
const TOOLS_VERSION_FILE: &str = "agentenv/tools-drive-version";

/// The first bytes of a zstd frame.
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
/// How much of the archive is written before its writeback is started.
const WRITE_BEHIND_CHUNK: u64 = 32 << 20;
const PACK_BUFFER: usize = 1 << 20;

/// Archives the CRIU images in `dir`, a pre-dump under it included, into
/// `archive`, durably, and returns the archive's size.
pub(super) async fn pack(
    dir: PathBuf,
    archive: PathBuf,
    compression: DumpCompression,
) -> Result<u64> {
    tokio::task::spawn_blocking(move || {
        let file =
            File::create(&archive).with_context(|| format!("create {}", archive.display()))?;
        let writer = BufWriter::with_capacity(PACK_BUFFER, WriteBehind::new(file));
        let writer = match compression {
            DumpCompression::None => append_images(&dir, writer)?,
            DumpCompression::Zstd => {
                let mut encoder =
                    zstd::stream::Encoder::new(writer, 1).context("start zstd compression")?;
                let workers = std::thread::available_parallelism().map_or(1, |n| n.get().min(4));
                encoder
                    .multithread(workers as u32)
                    .context("compress with several threads")?;
                append_images(&dir, encoder)?
                    .finish()
                    .context("finish zstd compression")?
            }
        };
        let file = writer
            .into_inner()
            .map_err(|err| err.into_error())
            .context("flush CRIU image archive")?
            .finish()
            .context("sync CRIU image archive")?;
        Ok(file.metadata().context("size CRIU image archive")?.len())
    })
    .await
    .context("join CRIU image archiving")?
}

fn append_images<W: Write>(dir: &Path, writer: W) -> Result<W> {
    let mut builder = tar::Builder::new(writer);
    builder.follow_symlinks(false);
    builder
        .append_dir_all(".", dir)
        .with_context(|| format!("archive {}", dir.display()))?;
    builder.into_inner().context("finish CRIU image archive")
}

/// The layers of the dump chain at `criu_dir`, the full dump first, for a
/// chain-referenced snapshot. A level that records its layer (it was
/// packed by an earlier snapshot, or unpacked from the layer) is named by
/// it and linked into `capture` for the store, which packs it again (to
/// the same digest) only if the repository lacks it; the others are packed
/// into `capture` and record their layer.
pub(super) async fn dump_layers(
    criu_dir: &Path,
    capture: &Path,
    compressed: bool,
) -> Result<Vec<DumpLayerRef>> {
    let levels = super::chain::levels(criu_dir);
    let mut layers = Vec::with_capacity(levels.len());
    for (index, level) in levels.iter().enumerate() {
        let layer = match super::dumps::recorded_layer(level) {
            Some(recorded) => {
                let linked = capture.join(format!("level-{index}"));
                super::chain::link_level(level, &linked)?;
                DumpLayerRef {
                    binding: Some(DumpLayerBinding::UnpackedDir(linked)),
                    ..recorded
                }
            }
            None => {
                let archive = capture.join(format!("level-{index}.tar"));
                let packed = pack_level(level.clone(), archive.clone(), compressed)
                    .await
                    .with_context(|| format!("pack dump level {}", level.display()))?;
                let layer = DumpLayerRef {
                    digest: packed.digest,
                    bytes: packed.bytes,
                    compressed,
                    files: packed.files,
                    binding: Some(DumpLayerBinding::Archive(archive)),
                };
                super::dumps::record_layer(level, &layer)?;
                layer
            }
        };
        layers.push(layer);
    }
    layers.reverse();
    Ok(layers)
}

/// Writes a chain-referenced snapshot's `vm_state`: an index of its
/// layers, which a node that predates layers refuses as no archive.
pub(super) fn write_chain_index(path: &Path, layers: &[DumpLayerRef]) -> Result<()> {
    let index = serde_json::json!({
        "layout": "chain",
        "layers": layers.iter().map(|layer| &layer.digest).collect::<Vec<_>>(),
    });
    std::fs::write(path, serde_json::to_vec_pretty(&index)?)
        .with_context(|| format!("write {}", path.display()))
}

/// Unpacks the CRIU images in `archive`, a plain or zstd-compressed tar,
/// into `dir`.
pub(super) async fn unpack(archive: PathBuf, dir: PathBuf) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
        let file = File::open(&archive).with_context(|| format!("open {}", archive.display()))?;
        let mut reader = BufReader::with_capacity(PACK_BUFFER, file);
        let compressed = reader
            .fill_buf()
            .with_context(|| format!("read {}", archive.display()))?
            .starts_with(&ZSTD_MAGIC);
        let unpacked = if compressed {
            let decoder =
                zstd::stream::Decoder::with_buffer(reader).context("start zstd decompression")?;
            unpack_tar(decoder, &dir)
        } else {
            unpack_tar(reader, &dir)
        };
        unpacked.with_context(|| format!("unpack {} into {}", archive.display(), dir.display()))
    })
    .await
    .context("join CRIU image unpacking")?
}

fn unpack_tar<R: Read>(reader: R, dir: &Path) -> Result<()> {
    let mut tar = tar::Archive::new(reader);
    tar.set_preserve_permissions(true);
    tar.unpack(dir)?;
    Ok(())
}

/// The bytes of the files under `dir`.
pub(super) fn dir_bytes(dir: &Path) -> Result<u64> {
    let mut total = 0;
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            total += dir_bytes(&entry.path())?;
        } else if kind.is_file() {
            total += entry.metadata()?.len();
        }
    }
    Ok(total)
}

/// A file written front to back whose writeback is started as it grows, a
/// chunk at a time, and waited for a couple of chunks behind: writing it
/// overlaps flushing it, and it never piles up as one burst of dirty pages
/// that throttles every writer on the node.
struct WriteBehind {
    file: File,
    written: u64,
    /// Bytes whose writeback has been started.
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

    fn sync_range(&self, offset: u64, len: u64, flags: libc::c_uint) {
        // Advisory: a file system without it still gets `sync_data`.
        // SAFETY: the descriptor is this file's, open for the whole call.
        unsafe {
            libc::sync_file_range(
                self.file.as_raw_fd(),
                offset as libc::off64_t,
                len as libc::off64_t,
                flags,
            );
        }
    }

    /// Waits for everything written to be on disk.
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
            self.flushing += WRITE_BEHIND_CHUNK;
        }
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

/// The drives a sandbox launched from a container snapshot attaches, in the
/// dumped container's order:
/// - each attached drive from the snapshot;
/// - each volume from `launch`, which restored the snapshot's volumes.
///
/// A drive the dump had no mount for, or one at a dumped path that is
/// missing or differs in being read-only, is refused.
pub(super) fn arrange_drives(
    section: &ContainerSnapshotSection,
    attached: &[ExtraDrive],
    launch: &[ExtraDrive],
) -> Result<Vec<ExtraDrive>> {
    let mut used = vec![false; launch.len()];
    let mut drives = Vec::with_capacity(section.mounts.len());
    for mount in &section.mounts {
        let drive = if mount.volume {
            let index = launch
                .iter()
                .position(|drive| drive.mount_path() == mount.path)
                .with_context(|| {
                    format!(
                        "the snapshot's container had a volume at {}, which this launch does \
                         not mount",
                        mount.path.display()
                    )
                })?;
            used[index] = true;
            launch[index].clone()
        } else {
            attached
                .iter()
                .find(|drive| drive.mount_path() == mount.path)
                .cloned()
                .with_context(|| {
                    format!(
                        "the snapshot has no attached drive for {}",
                        mount.path.display()
                    )
                })?
        };
        if drive.read_only() != mount.read_only {
            bail!(
                "{} was {} in the snapshot's container, and the launch mounts it {}",
                mount.path.display(),
                access(mount.read_only),
                access(drive.read_only())
            );
        }
        drives.push(drive);
    }
    if let Some(extra) = launch
        .iter()
        .zip(&used)
        .find_map(|(drive, used)| (!used).then_some(drive))
    {
        bail!(
            "a sandbox launched from a container snapshot cannot add a drive: the snapshot's \
             container had nothing mounted at {}",
            extra.mount_path().display()
        );
    }
    Ok(drives)
}

fn access(read_only: bool) -> &'static str {
    if read_only {
        "read-only"
    } else {
        "writable"
    }
}

/// The mounts a snapshot of a container with `drives` records.
pub(super) fn mounts_of(drives: &[ExtraDrive]) -> Vec<ContainerSnapshotMount> {
    drives
        .iter()
        .map(|drive| ContainerSnapshotMount {
            path: drive.mount_path().to_path_buf(),
            read_only: drive.read_only(),
            volume: drive.is_volume(),
        })
        .collect()
}

/// The release of the shared read-only tools image.
pub(super) fn tools_version(tools_mount: &Path) -> Result<String> {
    let path = tools_mount.join(TOOLS_VERSION_FILE);
    let version = std::fs::read_to_string(&path)
        .with_context(|| format!("read the tools image release from {}", path.display()))?;
    let version = version.trim();
    if version.is_empty() {
        bail!("{} is empty", path.display());
    }
    Ok(version.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::SandboxResources;

    #[test]
    fn tools_version_comes_from_the_shared_mount() -> Result<()> {
        let mount = tempfile::tempdir()?;
        let agentenv = mount.path().join("agentenv");
        std::fs::create_dir(&agentenv)?;
        std::fs::write(agentenv.join("tools-drive-version"), "0.1.2\n")?;
        assert_eq!(tools_version(mount.path())?, "0.1.2");
        Ok(())
    }

    fn drive(id: &str, path: &str, read_only: bool, volume: bool) -> ExtraDrive {
        let drive = ExtraDrive::try_new_overlaybd_with_mount_path(
            id.to_owned(),
            PathBuf::from(format!("/images/{id}.json")),
            read_only,
            PathBuf::from(path),
            None::<PathBuf>,
        )
        .unwrap()
        .try_with_virtual_size(64 << 20)
        .unwrap();
        // A volume is a drive with an output directory to seal into.
        if volume {
            drive.with_volume_snapshot_output_dir(Some(PathBuf::from(format!("/vol/{id}"))))
        } else {
            drive
        }
    }

    fn section(mounts: Vec<ContainerSnapshotMount>) -> ContainerSnapshotSection {
        ContainerSnapshotSection {
            runtime: "runc".into(),
            tools_version: "0.1.2".into(),
            envd_port: 49983,
            auth_mount: true,
            user_namespace: false,
            resources: SandboxResources::default(),
            mounts,
            dump_id: None,
            dump_layers: Vec::new(),
            hot: Vec::new(),
        }
    }

    #[test]
    fn a_launch_rebuilds_the_dumped_mounts_in_order() {
        let dumped = [
            drive("data", "/data", false, true),
            drive("models", "/models", true, false),
        ];
        let section = section(mounts_of(&dumped));
        let attached = [drive("models", "/models", true, false)];
        let launch = [drive("vol_new", "/data", false, true)];
        let drives = arrange_drives(&section, &attached, &launch).unwrap();
        let ids: Vec<_> = drives.iter().map(ExtraDrive::drive_id).collect();
        assert_eq!(ids, ["vol_new", "models"]);
    }

    #[test]
    fn a_launch_cannot_add_drop_or_change_a_mount() {
        let section = section(mounts_of(&[drive("data", "/data", false, true)]));
        let extra = [
            drive("vol_new", "/data", false, true),
            drive("more", "/more", false, true),
        ];
        let err = arrange_drives(&section, &[], &extra).unwrap_err();
        assert!(format!("{err:#}").contains("cannot add a drive"), "{err:#}");

        let err = arrange_drives(&section, &[], &[]).unwrap_err();
        assert!(format!("{err:#}").contains("does not mount"), "{err:#}");

        let read_only = [drive("vol_new", "/data", true, true)];
        let err = arrange_drives(&section, &[], &read_only).unwrap_err();
        assert!(format!("{err:#}").contains("writable"), "{err:#}");
    }

    /// A dump with a pre-dump it builds on, as CRIU lays it out.
    fn images(dir: &Path) -> Result<PathBuf> {
        let images = dir.join("criu");
        std::fs::create_dir_all(images.join("pre"))?;
        std::fs::write(images.join("inventory.img"), b"inventory")?;
        std::fs::write(images.join("pages-1.img"), vec![7u8; 1 << 16])?;
        std::fs::write(images.join("pre/pages-1.img"), pattern(3 << 20))?;
        std::os::unix::fs::symlink("pre", images.join("parent"))?;
        Ok(images)
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    fn assert_restored(restored: &Path) -> Result<()> {
        assert_eq!(std::fs::read(restored.join("inventory.img"))?, b"inventory");
        assert_eq!(
            std::fs::read(restored.join("pages-1.img"))?,
            vec![7u8; 1 << 16]
        );
        assert_eq!(
            std::fs::read_link(restored.join("parent"))?,
            Path::new("pre")
        );
        assert_eq!(
            std::fs::read(restored.join("parent/pages-1.img"))?,
            pattern(3 << 20)
        );
        Ok(())
    }

    #[tokio::test]
    async fn the_images_survive_packing() -> Result<()> {
        for compression in [DumpCompression::None, DumpCompression::Zstd] {
            let temp = tempfile::tempdir()?;
            let images = images(temp.path())?;
            let archive = temp.path().join("criu.tar");
            let size = pack(images.clone(), archive.clone(), compression).await?;
            assert_eq!(size, std::fs::metadata(&archive)?.len());
            let magic = std::fs::read(&archive)?[..4] == ZSTD_MAGIC;
            assert_eq!(magic, compression == DumpCompression::Zstd);
            let restored = temp.path().join("restored");
            unpack(archive, restored.clone()).await?;
            assert_restored(&restored)?;
            assert_eq!(dir_bytes(&restored)?, dir_bytes(&images)?);
        }
        Ok(())
    }

    #[tokio::test]
    async fn an_archive_packed_before_compression_still_unpacks() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let images = images(temp.path())?;
        // As the first release packed it: a plain tar, no write-behind.
        let archive = temp.path().join("criu.tar");
        let mut builder = tar::Builder::new(File::create(&archive)?);
        builder.follow_symlinks(false);
        builder.append_dir_all(".", &images)?;
        builder.into_inner()?.sync_all()?;
        let restored = temp.path().join("restored");
        unpack(archive, restored.clone()).await?;
        assert_restored(&restored)
    }

    #[test]
    fn write_behind_writes_every_byte_across_chunks() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("file");
        let mut writer = WriteBehind::new(File::create(&path)?);
        let data =
            pattern((2 * WRITE_BEHIND_CHUNK as usize) + (3 * WRITE_BEHIND_CHUNK as usize) / 2);
        for piece in data.chunks(1_000_003) {
            writer.write_all(piece)?;
        }
        writer.finish()?;
        assert_eq!(std::fs::read(&path)?, data);
        Ok(())
    }
}
