//! A thin wrapper over an OCI runtime CLI (runc, crun or runsc).
//!
//! Containers run in the foreground: `run` stays the parent of the container
//! init and exits with it, so the server reaps the runtime process like any
//! other child and no container process is ever orphaned.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use tokio::process::{Child, Command};

/// How long one `state` query may take.
const STATE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// How long short OCI control operations (`pause`, `resume`, `kill`, `delete`, `list`) may take.
const CONTROL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Upper bound for CRIU `checkpoint` / `pre-dump` invocations so a hung runtime never blocks forever.
const CHECKPOINT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

#[derive(Clone, Debug)]
pub(super) struct OciRuntime {
    binary: String,
    root: PathBuf,
    /// PATH with the custom CRIU first, and the runtime found on that PATH.
    child_path: Option<OsString>,
    executable: Option<PathBuf>,
}

#[derive(Deserialize)]
struct ListedContainer {
    id: String,
}

#[derive(Deserialize)]
struct ContainerState {
    status: String,
    /// The container's init process, once it has one.
    #[serde(default)]
    pid: u32,
}

impl OciRuntime {
    /// `root` is the runtime's state directory, private to this server.
    pub(super) fn new(binary: impl Into<String>, root: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            root: root.into(),
            child_path: None,
            executable: None,
        }
    }

    /// Runs the CRIU at `criu`, whatever its file name, for checkpoints and
    /// restores: runc and crun look `criu` up on `PATH`, so `dir` gets a
    /// `criu` link to it and goes first on theirs. Returns the link, which
    /// is what they run.
    pub(super) fn use_criu(&mut self, criu: &Path, dir: &Path) -> Result<PathBuf> {
        let target =
            std::fs::canonicalize(criu).with_context(|| format!("resolve {}", criu.display()))?;
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        let link = dir.join("criu");
        match std::fs::remove_file(&link) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).with_context(|| format!("remove {}", link.display())),
        }
        std::os::unix::fs::symlink(&target, &link)
            .with_context(|| format!("link {} to {}", link.display(), target.display()))?;
        let mut path = OsString::from(dir);
        if let Some(inherited) = std::env::var_os("PATH") {
            path.push(":");
            path.push(inherited);
        }
        // Searching a replacement PATH on every spawn makes Rust fall back to
        // fork. An absolute program lets it use posix_spawn even for a large server.
        if !self.binary.contains('/') {
            self.executable = std::env::current_dir()
                .ok()
                .and_then(|cwd| which::which_in(&self.binary, Some(&path), cwd).ok())
                .filter(|program| program.is_absolute());
        }
        self.child_path = Some(path);
        Ok(link)
    }

    fn is_crun(&self) -> bool {
        Path::new(&self.binary)
            .file_name()
            .and_then(|name| name.to_str())
            == Some("crun")
    }

    /// Whether this is runc, the runtime user namespaces are supported with.
    pub(super) fn is_runc(&self) -> bool {
        Path::new(&self.binary)
            .file_name()
            .and_then(|name| name.to_str())
            == Some("runc")
    }

    /// The runtime's command name, as configured.
    pub(super) fn binary(&self) -> &str {
        &self.binary
    }

    fn command(&self) -> Command {
        let program = self
            .executable
            .as_deref()
            .unwrap_or_else(|| Path::new(&self.binary));
        let mut command = Command::new(program);
        command.arg0(&self.binary).arg("--root").arg(&self.root);
        if let Some(path) = &self.child_path {
            command.env("PATH", path);
        }
        command
    }

    /// Starts `id` from `bundle` in the foreground. The container's stdout
    /// and stderr are piped; the caller drains them.
    pub(super) fn run(&self, bundle: &Path, id: &str) -> Result<Child> {
        let mut command = self.command();
        command.arg("run").arg("--bundle").arg(bundle).arg(id);
        self.spawn_foreground(command, "run", id)
    }

    /// Restores `id` from the CRIU images in `image_dir` into `bundle`, in the
    /// foreground like [`run`][Self::run]: the restored processes get the
    /// same piped stdio a started container has, so a later dump finds no
    /// file it cannot follow. CRIU's log goes to `work_dir/restore.log`.
    /// The bundle names the CRIU options a restore needs (see
    /// `bundle::CRIU_CONFIG`).
    pub(super) fn restore(
        &self,
        bundle: &Path,
        id: &str,
        image_dir: &Path,
        work_dir: &Path,
        pid_file: Option<&Path>,
    ) -> Result<Child> {
        std::fs::create_dir_all(work_dir)
            .with_context(|| format!("create {}", work_dir.display()))?;
        let mut command = self.command();
        command
            .arg("restore")
            .arg("--tcp-established")
            .arg("--file-locks")
            .arg("--image-path")
            .arg(image_dir)
            .arg("--work-path")
            .arg(work_dir)
            .arg("--bundle")
            .arg(bundle);
        if let Some(path) = pid_file {
            command.arg("--pid-file").arg(path);
        }
        command.arg(id);
        // crun drives CRIU through libcriu and does not pass the bundle's
        // `org.criu.config` file; CRIU reads the one CRIU_CONFIG_FILE names.
        let config = bundle.join(super::bundle::CRIU_CONFIG);
        if self.is_crun() && config.exists() {
            command.env("CRIU_CONFIG_FILE", config);
        }
        self.spawn_foreground(command, "restore", id)
    }

    fn spawn_foreground(&self, mut command: Command, verb: &str, id: &str) -> Result<Child> {
        std::fs::create_dir_all(&self.root)
            .with_context(|| format!("create runtime root {}", self.root.display()))?;
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("spawn {} {verb} {id}", self.binary))
    }

    async fn checked(&self, args: &[&str]) -> Result<()> {
        let mut command = self.command();
        command.args(args).kill_on_drop(true);
        let output = tokio::time::timeout(CONTROL_TIMEOUT, command.output())
            .await
            .with_context(|| format!("{} {} timed out", self.binary, args.join(" ")))?
            .with_context(|| format!("spawn {} {}", self.binary, args.join(" ")))?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        // The container is already gone: nothing left to do.
        if stderr.contains("does not exist") || stderr.contains("not found") {
            return Ok(());
        }
        bail!("{} {}: {}", self.binary, args.join(" "), stderr.trim())
    }

    /// Sends `signal` to every process of `id`. A missing or stopped
    /// container is success.
    pub(super) async fn kill(&self, id: &str, signal: &str) -> Result<()> {
        match self.checked(&["kill", "--all", id, signal]).await {
            Err(err) if err.to_string().contains("not running") => Ok(()),
            other => other,
        }
    }

    /// Removes `id` whatever its state. A missing container is success.
    pub(super) async fn delete(&self, id: &str) -> Result<()> {
        self.checked(&["delete", "--force", id]).await
    }

    /// The runtime's status for `id` (`creating`, `running`, `paused`, ...),
    /// or `None` while the runtime does not know it.
    /// The query is killed if the caller stops waiting, and gives up after
    /// [`STATE_TIMEOUT`].
    pub(super) async fn status(&self, id: &str) -> Result<Option<String>> {
        Ok(self.state(id).await?.map(|state| state.status))
    }

    /// The pid of `id`'s init process, once the runtime has started it.
    pub(super) async fn init_pid(&self, id: &str) -> Result<Option<u32>> {
        Ok(self
            .state(id)
            .await?
            .and_then(|state| (state.pid != 0).then_some(state.pid)))
    }

    async fn state(&self, id: &str) -> Result<Option<ContainerState>> {
        let mut command = self.command();
        command.args(["state", id]).kill_on_drop(true);
        let output = tokio::time::timeout(STATE_TIMEOUT, command.output())
            .await
            .with_context(|| format!("{} state {id} did not answer", self.binary))?
            .with_context(|| format!("spawn {} state {id}", self.binary))?;
        if !output.status.success() {
            return Ok(None);
        }
        let state: ContainerState =
            serde_json::from_slice(&output.stdout).context("parse runtime container state")?;
        Ok(Some(state))
    }

    /// Freezes every process of `id` (cgroup freeze).
    pub(super) async fn pause(&self, id: &str) -> Result<()> {
        self.strict(&["pause", id]).await
    }

    /// Thaws `id`. A container that is not paused is success.
    pub(super) async fn resume(&self, id: &str) -> Result<()> {
        match self.strict(&["resume", id]).await {
            Err(err) if err.to_string().contains("not paused") => Ok(()),
            other => other,
        }
    }

    /// Dumps the processes of `id` with CRIU into `image_dir`, leaving them
    /// as they were: a frozen container stays frozen. Established TCP
    /// connections are saved so the dump does not refuse them; a restore
    /// closes them. CRIU's log goes to `work_dir/dump.log`, and its errors
    /// into the returned error.
    ///
    /// With `parent`, a pre-dump's image directory relative to `image_dir`,
    /// only the pages written since that pre-dump are dumped; the rest stay
    /// in the parent, which a restore reads through CRIU's `parent` link.
    /// The same holds for the dump a sandbox mapping shared pages was
    /// restored from (see `chain`).
    ///
    /// `criu_config` is the CRIU options file of the bundle `id` was
    /// restored from, if any: runc finds it through the bundle's annotation,
    /// crun through CRIU_CONFIG_FILE.
    pub(super) async fn checkpoint(
        &self,
        id: &str,
        image_dir: &Path,
        work_dir: &Path,
        parent: Option<&str>,
        criu_config: Option<&Path>,
    ) -> Result<()> {
        self.dump(
            id,
            image_dir,
            work_dir,
            Dump::Final {
                parent,
                criu_config,
            },
        )
        .await
    }

    /// Dumps the memory of the running processes of `id` into `image_dir`
    /// and starts tracking the pages they write, so a later
    /// [`checkpoint`][Self::checkpoint] with this directory as its parent
    /// writes only those while the processes are frozen.
    pub(super) async fn pre_dump(&self, id: &str, image_dir: &Path, work_dir: &Path) -> Result<()> {
        self.dump(id, image_dir, work_dir, Dump::Pre).await
    }

    async fn dump(
        &self,
        id: &str,
        image_dir: &Path,
        work_dir: &Path,
        kind: Dump<'_>,
    ) -> Result<()> {
        std::fs::create_dir_all(image_dir)
            .with_context(|| format!("create {}", image_dir.display()))?;
        std::fs::create_dir_all(work_dir)
            .with_context(|| format!("create {}", work_dir.display()))?;
        let image = image_dir.to_string_lossy();
        let work = work_dir.to_string_lossy();
        let mut args = vec!["checkpoint"];
        match kind {
            Dump::Pre => args.push("--pre-dump"),
            Dump::Final { parent, .. } => {
                args.push("--leave-running");
                if let Some(parent) = parent {
                    args.extend(["--parent-path", parent]);
                }
            }
        }
        args.extend([
            "--tcp-established",
            "--file-locks",
            "--image-path",
            &image,
            "--work-path",
            &work,
            id,
        ]);
        let criu_config = match kind {
            Dump::Final { criu_config, .. } if self.is_crun() => criu_config,
            _ => None,
        };
        let result = self
            .strict_with(&args, criu_config, CHECKPOINT_TIMEOUT)
            .await;
        result.map_err(|err| {
            let errors = criu_errors(&work_dir.join("dump.log"));
            if errors.is_empty() {
                err
            } else {
                err.context(format!("criu: {errors}"))
            }
        })
    }
}

/// What [`OciRuntime::dump`] writes.
#[derive(Clone, Copy)]
enum Dump<'a> {
    /// Memory only, while the processes run.
    Pre,
    /// Everything; with a parent, only memory written since it.
    Final {
        parent: Option<&'a str>,
        criu_config: Option<&'a Path>,
    },
}

impl OciRuntime {
    /// Runs a command whose failure is an error even if the container is gone.
    async fn strict(&self, args: &[&str]) -> Result<()> {
        self.strict_with(args, None, CONTROL_TIMEOUT).await
    }

    /// [`strict`][Self::strict], with CRIU reading `criu_config`.
    async fn strict_with(
        &self,
        args: &[&str],
        criu_config: Option<&Path>,
        timeout: std::time::Duration,
    ) -> Result<()> {
        let mut command = self.command();
        if let Some(config) = criu_config {
            command.env("CRIU_CONFIG_FILE", config);
        }
        command.args(args).kill_on_drop(true);
        let output = tokio::time::timeout(timeout, command.output())
            .await
            .with_context(|| format!("{} {} timed out", self.binary, args.join(" ")))?
            .with_context(|| format!("spawn {} {}", self.binary, args.join(" ")))?;
        if output.status.success() {
            return Ok(());
        }
        bail!(
            "{} {}: {}",
            self.binary,
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )
    }

    /// IDs of the containers this runtime root knows about.
    pub(super) async fn list(&self) -> Result<Vec<String>> {
        if !self.root.exists() {
            return Ok(Vec::new());
        }
        let mut command = self.command();
        command
            .args(["list", "--format", "json"])
            .kill_on_drop(true);
        let output = tokio::time::timeout(CONTROL_TIMEOUT, command.output())
            .await
            .with_context(|| format!("{} list timed out", self.binary))?
            .with_context(|| format!("spawn {} list", self.binary))?;
        if !output.status.success() {
            bail!(
                "{} list: {}",
                self.binary,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        parse_list(&output.stdout)
    }
}

/// Whether two runtime commands name the same executable: equal names, or
/// paths (as given, or found on `PATH`) that resolve to one file.
pub(super) fn same_executable(a: &str, b: &str) -> bool {
    a == b
        || match (resolve_executable(a), resolve_executable(b)) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
}

fn resolve_executable(command: &str) -> Option<PathBuf> {
    let found = if command.contains('/') {
        PathBuf::from(command)
    } else {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| dir.join(command))
            .find(|path| path.is_file())?
    };
    std::fs::canonicalize(found).ok()
}

/// The `Error` lines of a CRIU log, joined; empty if there are none.
pub(super) fn criu_errors(log: &Path) -> String {
    let Ok(text) = std::fs::read_to_string(log) else {
        return String::new();
    };
    parse_criu_errors(&text)
}

fn parse_criu_errors(text: &str) -> String {
    text.lines()
        .filter_map(|line| line.split_once("Error ").map(|(_, rest)| rest.trim()))
        .take(3)
        .collect::<Vec<_>>()
        .join("; ")
}

/// runc writes the PID file via rename after the restore RPC completes.
pub(super) async fn read_restore_pid(path: &Path) -> Result<Option<u32>> {
    let contents = match tokio::fs::read_to_string(path).await {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let pid: libc::pid_t = contents
        .trim()
        .parse()
        .with_context(|| format!("parse restored init PID in {}", path.display()))?;
    anyhow::ensure!(pid > 0, "invalid restored init PID {pid}");
    let stat = tokio::fs::read_to_string(format!("/proc/{pid}/stat"))
        .await
        .with_context(|| format!("check restored init PID {pid}"))?;
    let state = stat
        .rsplit_once(") ")
        .and_then(|(_, fields)| fields.chars().next())
        .context("read restored init process state")?;
    anyhow::ensure!(
        !matches!(state, 'Z' | 'X' | 'x'),
        "restored init PID {pid} exited"
    );
    Ok(Some(pid as u32))
}

fn parse_list(stdout: &[u8]) -> Result<Vec<String>> {
    // runc prints `null` when there are no containers.
    let listed: Option<Vec<ListedContainer>> =
        serde_json::from_slice(stdout).context("parse runtime container list")?;
    Ok(listed
        .unwrap_or_default()
        .into_iter()
        .map(|container| container.id)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn restore_pid_file_requires_a_live_process() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("init.pid");
        assert_eq!(read_restore_pid(&path).await?, None);

        tokio::fs::write(&path, std::process::id().to_string()).await?;
        assert_eq!(read_restore_pid(&path).await?, Some(std::process::id()));

        for invalid in ["0", "-1", "invalid", "2147483647"] {
            tokio::fs::write(&path, invalid).await?;
            assert!(read_restore_pid(&path).await.is_err(), "accepted {invalid}");
        }
        Ok(())
    }

    #[test]
    fn a_criu_of_any_name_runs_as_criu() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let patched = temp.path().join("opt/criu-patched");
        std::fs::create_dir_all(patched.parent().unwrap())?;
        std::fs::write(&patched, b"")?;
        let mut runtime = OciRuntime::new("runc", temp.path().join("root"));
        let dir = temp.path().join("run/criu-bin");
        let link = runtime.use_criu(&patched, &dir)?;
        assert_eq!(link, dir.join("criu"));
        assert_eq!(std::fs::read_link(&link)?, std::fs::canonicalize(&patched)?);
        let command = runtime.command();
        let (_, path) = command
            .as_std()
            .get_envs()
            .find(|(key, _)| key == &"PATH")
            .unwrap();
        assert_eq!(
            std::env::split_paths(path.unwrap()).next(),
            Some(dir.clone())
        );
        // A restart links it again.
        runtime.use_criu(&patched, &dir)?;
        assert!(runtime
            .use_criu(&temp.path().join("missing"), &dir)
            .is_err());
        Ok(())
    }

    #[test]
    fn custom_criu_resolves_the_runtime_on_its_child_path() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let dir = temp.path().join("bin");
        std::fs::create_dir(&dir)?;
        let runc = dir.join("runc");
        std::os::unix::fs::symlink(std::env::current_exe()?, &runc)?;
        let mut runtime = OciRuntime::new("runc", temp.path().join("root"));
        assert_eq!(runtime.command().as_std().get_program(), "runc");
        runtime.use_criu(&std::env::current_exe()?, &dir)?;
        assert_eq!(runtime.command().as_std().get_program(), runc);
        assert_eq!(runtime.binary(), "runc");
        assert!(runtime.is_runc());

        let mut missing = OciRuntime::new("absent-oci-runtime", temp.path().join("root"));
        missing.use_criu(&std::env::current_exe()?, &dir)?;
        assert_eq!(
            missing.command().as_std().get_program(),
            "absent-oci-runtime"
        );
        Ok(())
    }

    #[test]
    fn a_runtime_named_by_path_is_the_same_runtime() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let binary = temp.path().join("runc");
        std::fs::write(&binary, b"")?;
        let link = temp.path().join("runc-link");
        std::os::unix::fs::symlink(&binary, &link)?;
        let (binary, link) = (binary.to_string_lossy(), link.to_string_lossy());
        assert!(same_executable("runc", "runc"));
        assert!(same_executable(&binary, &link));
        assert!(!same_executable(&binary, "/nonexistent/runc"));
        assert!(!same_executable("runc", "crun") || resolve_executable("runc").is_none());
        Ok(())
    }

    #[test]
    fn picks_the_error_lines_of_a_criu_log() {
        let log = "(00.24) 4: fdinfo\n\
                   (00.24) Error (criu/sk-inet.c:130): inet: Unsupported proto 262\n\
                   (00.24) ----\n\
                   (00.24) Error (criu/cr-dump.c:1681): Dump files failed with -1\n";
        assert_eq!(
            parse_criu_errors(log),
            "(criu/sk-inet.c:130): inet: Unsupported proto 262; \
             (criu/cr-dump.c:1681): Dump files failed with -1"
        );
        assert_eq!(parse_criu_errors("(00.1) fine\n"), "");
    }

    #[test]
    fn parses_empty_and_populated_lists() {
        assert!(parse_list(b"null").unwrap().is_empty());
        assert!(parse_list(b"[]").unwrap().is_empty());
        assert_eq!(
            parse_list(br#"[{"id":"aenv-a","pid":1,"status":"running"},{"id":"b"}]"#).unwrap(),
            vec!["aenv-a".to_string(), "b".to_string()]
        );
    }
}
