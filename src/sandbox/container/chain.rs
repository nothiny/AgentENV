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

use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};

/// CRIU's link from a dump to its parent's images.
const PARENT_LINK: &str = "parent";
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
/// where a link fails, as across file systems), keeping symbolic links as
/// they are.
pub(super) fn link_tree(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst).with_context(|| format!("create {}", dst.display()))?;
    for entry in std::fs::read_dir(src).with_context(|| format!("read {}", src.display()))? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            link_tree(&from, &to)?;
        } else if kind.is_symlink() {
            let target = std::fs::read_link(&from)
                .with_context(|| format!("read link {}", from.display()))?;
            std::os::unix::fs::symlink(&target, &to)
                .with_context(|| format!("link {}", to.display()))?;
        } else if std::fs::hard_link(&from, &to).is_err() {
            std::fs::copy(&from, &to)
                .with_context(|| format!("copy {} to {}", from.display(), to.display()))?;
        }
    }
    Ok(())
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
