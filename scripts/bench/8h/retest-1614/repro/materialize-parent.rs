use anyhow::{ensure, Result};
use std::{env, fs, os::unix::fs::symlink, path::PathBuf};

mod dumps {
    pub(super) const SHARE_ID: &str = "share-id";
}
#[path = "/src/src/sandbox/container/chain.rs"]
mod chain;

fn main() -> Result<()> {
    let root = PathBuf::from(env::args().nth(1).expect("fixture directory"));
    ensure!(root.parent() == Some(std::path::Path::new("/state/bench/8h-2026-12-02-r1614/G/lazy-repro-fixture")));
    fs::create_dir(&root)?;
    let home = root.join("home/container");
    let cache = home.join("dump-cache");
    let lazy = cache.join("lazy/example/pages-1.img");
    let prior = cache.join("source-layer");
    let capture = home.join("fork-captures/example/criu");
    fs::create_dir_all(lazy.parent().unwrap())?;
    fs::create_dir_all(&prior)?;
    fs::create_dir_all(&capture)?;
    fs::write(&lazy, [13u8])?;
    symlink(chain::relative(&prior, &lazy)?, prior.join("pages-1.img"))?;
    symlink(chain::relative(&capture, &prior)?, capture.join("parent"))?;
    chain::materialize_parent(&capture)?;
    let child = ".parent/pages-1.img";
    let target = fs::read_link(capture.join(child))?;
    let before = fs::read(capture.join(child))?;
    let kept = cache.join("kept");
    fs::rename(&capture, &kept)?;
    let moved_target = fs::read_link(kept.join(child))?;
    let result = fs::read(kept.join(child));
    let lazy_bytes = fs::read(&lazy)?;
    println!("before_bytes={before:?} before_link={target:?} after_link={moved_target:?} after_read={result:?} target_bytes={lazy_bytes:?}");
    ensure!(before == [13] && lazy_bytes == [13] && target == moved_target);
    ensure!(result.as_ref().is_err_and(|e| e.kind()==std::io::ErrorKind::NotFound));
    Ok(())
}
