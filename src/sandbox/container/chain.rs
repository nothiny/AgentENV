//! Dump chains of sandboxes whose memory maps a dump (`container.shared_pages`).
//!
//! Such a sandbox's memory is, until written, the pages of the dump it was
//! restored from, which it keeps leased in the node's dump cache. Its next
//! dump (a pause, a fork, a snapshot) names that dump as its CRIU parent:
//! the patched CRIU dumps the mapped memory as the anonymous memory it was,
//! writing only the pages written since and leaving the rest as holes in the
//! parent (see images/criu/README.md). The dump is then made self-contained
//! by hard-linking the parent's files under it ([`materialize_parent`]):
//! images are never written after a dump, so the links cost no space, keep
//! the page cache shared, and survive the parent's eviction or a restart.
//!
//! Ordering convention: [`levels`] walks downward **`[top (newest), ..., root (oldest)]`**,
//! whereas persisted snapshot `dump_layers` lists **`[root (oldest), ..., top (newest)]`**.

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};

/// CRIU's link from a dump to its parent's images.
pub(super) const PARENT_LINK: &str = "parent";
/// Where [`materialize_parent`] puts the parent's images inside a dump.
const PARENT_DIR: &str = ".parent";
/// The most parents a dump may have; a longer chain makes the next dump a
/// full one. Each level is another set of image files a restore opens.
pub(super) const MAX_DEPTH: usize = 8;

/// How many dumps lie behind `dir` through its parent links.
pub(super) fn depth(dir: &Path) -> usize {
    let mut dir = dir.to_path_buf();
    let mut depth = 0;
    while depth <= MAX_DEPTH * 4 && dir.join(PARENT_LINK).is_dir() {
        dir = dir.join(PARENT_LINK);
        depth += 1;
    }
    depth
}

/// The levels of the dump chain at `dir`, `dir` first, each followed by
/// the dump its parent link leads to.
pub(super) fn levels(dir: &Path) -> Vec<PathBuf> {
    let mut levels = vec![dir.to_path_buf()];
    while levels.len() <= MAX_DEPTH * 4 && levels[levels.len() - 1].join(PARENT_LINK).is_dir() {
        let next = levels[levels.len() - 1].join(PARENT_LINK);
        levels.push(next);
    }
    levels
}

/// How a dump chain is merged into one level (see [`merge_kind`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MergeKind {
    /// The levels above the chain's root become one level whose parent is
    /// the root (`criu merge-images --keep-root`): what is copied is what
    /// those levels wrote.
    Upper,
    /// The whole chain becomes one level without parents: every page is
    /// copied, and pages later levels wrote over are dropped.
    Full,
}

/// Whether, and how, the dump chain at `dir` is worth merging.
///
/// - It is merged once it has `depth_limit` levels behind it: the levels
///   above its root only (the root, which other sandboxes restored from it
///   map too, stays shared) while their own files take under
///   `keep_root_max_pct` percent of the root's; past that, in full, which
///   also drops the root's pages they wrote over. 0 always merges in full.
/// - It is merged in full sooner if two or more levels above the root take
///   more than the root, as when later dumps rewrote most of its pages.
///
/// 0 never merges.
pub(super) fn merge_kind(
    dir: &Path,
    depth_limit: usize,
    keep_root_max_pct: u64,
) -> Option<MergeKind> {
    if depth_limit == 0 {
        return None;
    }
    let levels = levels(dir);
    let depth = levels.len() - 1;
    if depth == 0 {
        return None;
    }
    let bytes: Vec<u64> = levels.iter().map(|level| own_bytes(level)).collect();
    let root = bytes[depth];
    let upper: u64 = bytes[..depth].iter().sum();
    if depth >= depth_limit {
        let upper_fits = keep_root_max_pct > 0
            && u128::from(upper) * 100 < u128::from(root) * u128::from(keep_root_max_pct);
        return Some(if upper_fits {
            MergeKind::Upper
        } else {
            MergeKind::Full
        });
    }
    (depth >= 2 && root > 0 && upper > root).then_some(MergeKind::Full)
}

/// Makes the level `parent` (its own images, hard linked, so the very
/// files) the parent of the dump at `dir`, which has none.
pub(super) fn link_parent(dir: &Path, parent: &Path) -> Result<()> {
    link_level(parent, &dir.join(PARENT_DIR))?;
    let link = dir.join(PARENT_LINK);
    std::os::unix::fs::symlink(PARENT_DIR, &link)
        .with_context(|| format!("link {} to {PARENT_DIR}", link.display()))
}

/// Bytes of the regular files of one level, its own images.
fn own_bytes(level: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(level) else {
        return 0;
    };
    entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.metadata().ok())
        .filter(|meta| meta.is_file())
        .map(|meta| meta.len())
        .sum()
}

/// Builds at `dst` the self-contained dump whose levels are `levels`, the
/// top one first, each a directory of one dump's images: hard links to
/// each level's files, every level under the one above at [`PARENT_DIR`].
pub(super) fn assemble(levels: &[&Path], dst: &Path) -> Result<()> {
    let mut at = dst.to_path_buf();
    for (index, level) in levels.iter().enumerate() {
        if index > 0 {
            let link = at.join(PARENT_LINK);
            std::os::unix::fs::symlink(PARENT_DIR, &link)
                .with_context(|| format!("link {} to {PARENT_DIR}", link.display()))?;
            at = at.join(PARENT_DIR);
        }
        link_tree(level, &at)?;
    }
    Ok(())
}

/// Builds at `dst` the self-contained dump whose upper levels are the own
/// files of `levels` (levels of a chain, the top one first, each under the
/// one above at [`PARENT_DIR`]) and whose bottom level's parent is the
/// whole dump at `base`, its tree linked in. All hard links: the very files.
pub(super) fn assemble_onto(levels: &[&Path], base: &Path, dst: &Path) -> Result<()> {
    anyhow::ensure!(!levels.is_empty(), "no levels to put on {}", base.display());
    let mut at = dst.to_path_buf();
    for (index, level) in levels.iter().enumerate() {
        if index > 0 {
            at = at.join(PARENT_DIR);
        }
        link_level(level, &at)?;
        let link = at.join(PARENT_LINK);
        std::os::unix::fs::symlink(PARENT_DIR, &link)
            .with_context(|| format!("link {} to {PARENT_DIR}", link.display()))?;
    }
    link_tree(base, &at.join(PARENT_DIR))
}

/// Keep merge scheduling and reuse in the same scope as the source images.
/// The on-disk `share-id` used by CRIU stays unchanged.
pub(super) fn merge_keys(
    levels: &[PathBuf],
    scope: Option<&super::dumps::DumpScope>,
) -> Vec<Option<String>> {
    levels
        .iter()
        .map(|level| share_id(level).map(|id| super::dumps::scoped(scope, &id)))
        .collect()
}

/// The name a dump's level was given (`share-id`), if it has one.
pub(super) fn share_id(level: &Path) -> Option<String> {
    std::fs::read_to_string(level.join(super::dumps::SHARE_ID))
        .ok()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
}

/// Hard-links (or copies) the regular files of the level `src`, its own
/// images, into a new directory `dst`.
pub(super) fn link_level(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst).with_context(|| format!("create {}", dst.display()))?;
    for entry in std::fs::read_dir(src).with_context(|| format!("read {}", src.display()))? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let (from, to) = (entry.path(), dst.join(entry.file_name()));
        if std::fs::hard_link(&from, &to).is_err() {
            std::fs::copy(&from, &to)
                .with_context(|| format!("copy {} to {}", from.display(), to.display()))?;
        }
    }
    Ok(())
}

/// The path of the directory `to` relative to the directory `from`, as
/// CRIU's `--parent-path` takes it. Both are absolute; neither need exist.
pub(super) fn relative(from: &Path, to: &Path) -> Result<PathBuf> {
    anyhow::ensure!(
        from.is_absolute() && to.is_absolute(),
        "{} and {} must be absolute",
        from.display(),
        to.display()
    );
    let (from, to) = (normal(from), normal(to));
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut relative = PathBuf::new();
    for _ in common..from.len() {
        relative.push("..");
    }
    for component in &to[common..] {
        relative.push(component.as_os_str());
    }
    Ok(relative)
}

fn normal(path: &Path) -> Vec<Component<'_>> {
    path.components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect()
}

/// Recreates the tree `src` at `dst` with hard links to its files (copies
/// where a link fails, as across file systems). Symbolic links within the
/// tree are kept as they are; a relative one that leads out of it (to a
/// lazily fetched page image) is re-aimed from its new place, since CRIU
/// opens images relative to their directory, and must find the same file.
pub(super) fn link_tree(src: &Path, dst: &Path) -> Result<()> {
    let root = std::fs::canonicalize(src).with_context(|| format!("resolve {}", src.display()))?;
    link_tree_in(&root, &root, dst)
}

fn link_tree_in(root: &Path, src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst).with_context(|| format!("create {}", dst.display()))?;
    for entry in std::fs::read_dir(src).with_context(|| format!("read {}", src.display()))? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            link_tree_in(root, &from, &to)?;
        } else if kind.is_symlink() {
            let mut target = std::fs::read_link(&from)
                .with_context(|| format!("read link {}", from.display()))?;
            if target.is_relative() {
                let points = lexical(&src.join(&target));
                if !points.starts_with(root) {
                    let at = std::fs::canonicalize(dst)
                        .with_context(|| format!("resolve {}", dst.display()))?;
                    target = relative(&at, &points)?;
                }
            }
            std::os::unix::fs::symlink(&target, &to)
                .with_context(|| format!("link {}", to.display()))?;
        } else if std::fs::hard_link(&from, &to).is_err() {
            std::fs::copy(&from, &to)
                .with_context(|| format!("copy {} to {}", from.display(), to.display()))?;
        }
    }
    Ok(())
}

/// Re-aims the relative links in the tree `tree` that lead out of it (to
/// lazily fetched page images) for the tree to be moved to `new_root`:
/// they would otherwise climb from a different depth and dangle. Links
/// within the tree move with it and are left alone. `new_root` is absolute
/// and need not exist yet.
pub(super) fn reaim_links(tree: &Path, new_root: &Path) -> Result<()> {
    let root =
        std::fs::canonicalize(tree).with_context(|| format!("resolve {}", tree.display()))?;
    reaim_links_in(&root, &root, new_root)
}

fn reaim_links_in(root: &Path, dir: &Path, new_dir: &Path) -> Result<()> {
    for entry in std::fs::read_dir(dir).with_context(|| format!("read {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            reaim_links_in(root, &path, &new_dir.join(entry.file_name()))?;
            continue;
        }
        if !kind.is_symlink() {
            continue;
        }
        let target =
            std::fs::read_link(&path).with_context(|| format!("read link {}", path.display()))?;
        if !target.is_relative() {
            continue;
        }
        let points = lexical(&dir.join(&target));
        if points.starts_with(root) {
            continue;
        }
        let aimed = relative(new_dir, &points)?;
        std::fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
        std::os::unix::fs::symlink(&aimed, &path)
            .with_context(|| format!("link {}", path.display()))?;
    }
    Ok(())
}

/// `path` with `.` and `..` taken out, without the file system.
pub(super) fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Makes the dump `dir` self-contained: if its parent link leads out of
/// it, the parent's tree is linked in at [`PARENT_DIR`] and the link points
/// there. The parent's own chain comes along, already self-contained.
pub(super) fn materialize_parent(dir: &Path) -> Result<()> {
    let link = dir.join(PARENT_LINK);
    let target = match std::fs::read_link(&link) {
        Ok(target) => target,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err).with_context(|| format!("read link {}", link.display())),
    };
    let parent = std::fs::canonicalize(dir.join(&target))
        .with_context(|| format!("resolve {}", link.display()))?;
    let own = std::fs::canonicalize(dir).with_context(|| format!("resolve {}", dir.display()))?;
    if parent.starts_with(&own) {
        return Ok(());
    }
    let inside = dir.join(PARENT_DIR);
    link_tree(&parent, &inside)?;
    std::fs::remove_file(&link).with_context(|| format!("remove {}", link.display()))?;
    std::os::unix::fs::symlink(PARENT_DIR, &link)
        .with_context(|| format!("link {} to {PARENT_DIR}", link.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    /// A chain at `dir` whose levels, top first, have one file of each size.
    fn chain_of(dir: &Path, sizes: &[usize]) -> Result<()> {
        let mut at = dir.to_path_buf();
        for (index, size) in sizes.iter().enumerate() {
            if index > 0 {
                std::os::unix::fs::symlink(PARENT_DIR, at.join(PARENT_LINK))?;
                at = at.join(PARENT_DIR);
            }
            std::fs::create_dir_all(&at)?;
            std::fs::write(at.join("pages-1.img"), vec![0u8; *size])?;
        }
        Ok(())
    }

    #[test]
    fn chains_are_merged_when_deep_or_mostly_rewritten() -> Result<()> {
        use MergeKind::{Full, Upper};
        let temp = tempfile::tempdir()?;
        let pct =
            |name: &str, sizes: &[usize], limit: usize, pct: u64| -> Result<Option<MergeKind>> {
                let dir = temp.path().join(name);
                chain_of(&dir, sizes)?;
                Ok(merge_kind(&dir, limit, pct))
            };
        let case = |name: &str, sizes: &[usize], limit: usize| pct(name, sizes, limit, 25);
        // Deep enough: above the root only while that is small next to it.
        assert_eq!(case("deep", &[1, 1, 1, 1, 100], 4)?, Some(Upper));
        assert_eq!(case("deep-big", &[20, 10, 10, 10, 100], 4)?, Some(Full));
        assert_eq!(case("deep-quarter", &[10, 5, 5, 5, 100], 4)?, Some(Full));
        assert_eq!(pct("deep-24", &[9, 5, 5, 5, 100], 4, 25)?, Some(Upper));
        // 0: always in full.
        assert_eq!(pct("deep-off", &[1, 1, 1, 1, 100], 4, 0)?, Some(Full));
        assert_eq!(case("shallow", &[1, 1, 1, 100], 4)?, None);
        // Later levels rewrote more than the root.
        assert_eq!(case("rewritten", &[100, 100, 1, 100], 4)?, Some(Full));
        // One level on top is never merged for its size.
        assert_eq!(case("one", &[500, 100], 4)?, None);
        assert_eq!(case("alone", &[100], 1)?, None);
        // 0 never merges.
        assert_eq!(case("off", &[1, 1, 1, 1, 1, 1], 0)?, None);
        Ok(())
    }

    #[test]
    fn a_linked_parent_is_the_very_files() -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let temp = tempfile::tempdir()?;
        let (dir, root) = (temp.path().join("dir"), temp.path().join("root"));
        std::fs::create_dir_all(&dir)?;
        std::fs::create_dir_all(&root)?;
        std::fs::write(root.join("pages-1.img"), "root")?;
        link_parent(&dir, &root)?;
        assert_eq!(levels(&dir).len(), 2);
        assert_eq!(
            std::fs::metadata(dir.join(PARENT_LINK).join("pages-1.img"))?.ino(),
            std::fs::metadata(root.join("pages-1.img"))?.ino()
        );
        Ok(())
    }

    #[test]
    fn levels_are_put_on_a_base_with_their_very_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        // A chain top -> mid -> old, and a base standing in for old's merge.
        let top = temp.path().join("top");
        chain_of(&top, &[1, 2, 3])?;
        std::fs::write(top.join(super::super::dumps::SHARE_ID), "t\n")?;
        let base = temp.path().join("base");
        chain_of(&base, &[9])?;
        std::fs::write(base.join(super::super::dumps::SHARE_ID), "o\n")?;
        let levels = levels(&top);
        let upper: Vec<&Path> = levels[..2].iter().map(PathBuf::as_path).collect();
        let dst = temp.path().join("dst");
        assemble_onto(&upper, &base, &dst)?;

        let built = super::levels(&dst);
        assert_eq!(built.len(), 3);
        for (built, source) in built.iter().zip([&levels[0], &levels[1], &base]) {
            assert_eq!(
                std::fs::metadata(built.join("pages-1.img"))?.ino(),
                std::fs::metadata(source.join("pages-1.img"))?.ino()
            );
        }
        assert_eq!(share_id(&dst).as_deref(), Some("t"));
        assert_eq!(share_id(&built[2]).as_deref(), Some("o"));
        assert_eq!(share_id(&built[1]), None);
        Ok(())
    }

    #[test]
    fn relative_paths_climb_to_the_common_directory() -> Result<()> {
        assert_eq!(
            relative(
                Path::new("/h/c/sandboxes/x/pause/criu"),
                Path::new("/h/c/dump-cache/k")
            )?,
            PathBuf::from("../../../../dump-cache/k")
        );
        assert_eq!(
            relative(
                Path::new("/h/c/dump-cache/a"),
                Path::new("/h/c/dump-cache/a/pre")
            )?,
            PathBuf::from("pre")
        );
        assert!(relative(Path::new("h"), Path::new("/h")).is_err());
        Ok(())
    }

    /// A dump at `dir` with one image, linked to `parent` if given.
    fn dump(dir: &Path, bytes: &[u8], parent: Option<&Path>) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join("pages-1.img"), bytes)?;
        if let Some(parent) = parent {
            std::os::unix::fs::symlink(relative(dir, parent)?, dir.join(PARENT_LINK))?;
        }
        Ok(())
    }

    #[test]
    fn a_materialized_chain_outlives_its_parents_and_shares_their_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = std::fs::canonicalize(temp.path())?;
        let (g0, g1, g2) = (
            root.join("cache/g0"),
            root.join("cache/g1"),
            root.join("pause/criu"),
        );
        dump(&g0, b"zero", None)?;
        // g0 has a pre-dump inside it, which stays a link.
        dump(&g0.join("pre"), b"pre", None)?;
        std::os::unix::fs::symlink("pre", g0.join("pre-link"))?;
        dump(&g1, b"one", Some(&g0))?;
        materialize_parent(&g1)?;
        dump(&g2, b"two", Some(&g1))?;
        materialize_parent(&g2)?;
        assert_eq!(depth(&g2), 2);
        // Links, not copies.
        assert_eq!(std::fs::metadata(g2.join("parent/pages-1.img"))?.nlink(), 2);
        std::fs::remove_dir_all(root.join("cache"))?;

        assert_eq!(std::fs::read(g2.join("parent/pages-1.img"))?, b"one");
        assert_eq!(
            std::fs::read(g2.join("parent/parent/pages-1.img"))?,
            b"zero"
        );
        assert_eq!(
            std::fs::read(g2.join("parent/parent/pre-link/pages-1.img"))?,
            b"pre"
        );
        assert_eq!(
            std::fs::read_link(g2.join(PARENT_LINK))?,
            PathBuf::from(PARENT_DIR)
        );
        Ok(())
    }

    #[test]
    fn an_assembled_chain_links_every_level_under_the_one_above() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let mut levels = Vec::new();
        for name in ["top", "mid", "root"] {
            let level = temp.path().join(name);
            std::fs::create_dir_all(&level)?;
            std::fs::write(level.join("pages-1.img"), name)?;
            levels.push(level);
        }
        let dst = temp.path().join("chain");
        let refs: Vec<&Path> = levels.iter().map(PathBuf::as_path).collect();
        assemble(&refs, &dst)?;
        let found = super::levels(&dst);
        assert_eq!(found.len(), 3);
        assert_eq!(depth(&dst), 2);
        for (level, source) in found.iter().zip(&levels) {
            let a = std::fs::metadata(level.join("pages-1.img"))?;
            let b = std::fs::metadata(source.join("pages-1.img"))?;
            assert_eq!(a.ino(), b.ino(), "{} is not a link", level.display());
        }
        Ok(())
    }

    #[test]
    fn links_out_of_a_tree_still_lead_to_the_same_file() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = std::fs::canonicalize(temp.path())?;
        let outside = root.join("lazy/abc");
        std::fs::create_dir_all(&outside)?;
        std::fs::write(outside.join("pages-1.img"), b"pages")?;
        let level = root.join("layer-abc");
        std::fs::create_dir_all(&level)?;
        std::os::unix::fs::symlink(
            relative(&level, &outside.join("pages-1.img"))?,
            level.join("pages-1.img"),
        )?;
        std::os::unix::fs::symlink(".parent", level.join("parent"))?;
        let deep = root.join("chain-x/.parent/.parent");
        link_tree(&level, &deep)?;
        assert_eq!(std::fs::read(deep.join("pages-1.img"))?, b"pages");
        assert_eq!(
            std::fs::read_link(deep.join("parent"))?,
            Path::new(".parent")
        );
        assert!(std::fs::read_link(deep.join("pages-1.img"))?.is_relative());
        Ok(())
    }

    #[test]
    fn reaimed_links_lead_to_the_same_file_after_a_move_to_another_depth() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = std::fs::canonicalize(temp.path())?;
        let outside = root.join("cache/lazy/abc");
        std::fs::create_dir_all(&outside)?;
        std::fs::write(outside.join("pages-1.img"), b"pages")?;
        let tree = root.join("sandboxes/x/capture/criu");
        let level = tree.join(".parent");
        std::fs::create_dir_all(&level)?;
        std::os::unix::fs::symlink(
            relative(&level, &outside.join("pages-1.img"))?,
            level.join("pages-1.img"),
        )?;
        std::os::unix::fs::symlink(".parent", tree.join("parent"))?;
        std::fs::write(tree.join("core-1.img"), b"core")?;

        let moved = root.join("cache/kept");
        reaim_links(&tree, &moved)?;
        std::fs::rename(&tree, &moved)?;
        assert_eq!(std::fs::read(moved.join(".parent/pages-1.img"))?, b"pages");
        assert!(std::fs::read_link(moved.join(".parent/pages-1.img"))?.is_relative());
        assert_eq!(
            std::fs::read_link(moved.join("parent"))?,
            Path::new(".parent")
        );
        assert_eq!(std::fs::read(moved.join("core-1.img"))?, b"core");
        Ok(())
    }

    #[test]
    fn a_dump_without_an_outside_parent_is_left_alone() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("criu");
        dump(&dir, b"x", None)?;
        materialize_parent(&dir)?;
        dump(&dir.join("pre"), b"p", None)?;
        std::os::unix::fs::symlink("pre", dir.join(PARENT_LINK))?;
        materialize_parent(&dir)?;
        assert_eq!(
            std::fs::read_link(dir.join(PARENT_LINK))?,
            PathBuf::from("pre")
        );
        assert!(!dir.join(PARENT_DIR).exists());
        assert_eq!(depth(&dir), 1);
        Ok(())
    }
}
