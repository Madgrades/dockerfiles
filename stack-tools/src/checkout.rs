//! The git checkout of this repo the deployer watches, mounted into its
//! container at the same path as on the host.

use std::{
    io::Write,
    os::unix::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, bail};

use crate::{compose, prune};

pub struct Checkout {
    dir: PathBuf,
    /// The user and group that own the checkout. git runs as them, so the
    /// files a pull writes stay theirs and they can still run git there.
    uid: u32,
    gid: u32,
}

impl Checkout {
    pub fn open(dir: PathBuf) -> anyhow::Result<Self> {
        let meta = std::fs::metadata(dir.join(".git"))
            .with_context(|| format!("{} isn't a git checkout", dir.display()))?;
        Ok(Self {
            uid: meta.uid(),
            gid: meta.gid(),
            dir,
        })
    }

    /// Fails unless the checkout is mounted at the path it has on the host.
    /// Compose, run from inside this container, resolves the stack's bind
    /// mounts against the checkout's path, and the Docker daemon then looks
    /// for them at that path on the host.
    pub fn check_mounted(&self) -> anyhow::Result<()> {
        let id = std::env::var("HOSTNAME").context("HOSTNAME isn't set")?;
        let mounts = compose::docker([
            "inspect",
            "-f",
            "{{range .Mounts}}{{.Source}}\t{{.Destination}}\n{{end}}",
            &id,
        ])
        .context("the deployer couldn't inspect its own container")?;
        if !mounted_at_same_path(&mounts, &self.dir) {
            bail!(
                "{} must be the checkout's path on the host too; run `docker compose up -d` from the checkout",
                self.dir.display()
            );
        }
        Ok(())
    }

    fn git(&self) -> Command {
        let mut command = Command::new("git");
        command
            .current_dir(&self.dir)
            .uid(self.uid)
            .gid(self.gid)
            // The owner's home isn't in the container; git needs one only
            // for config it would read from there.
            .env("HOME", "/tmp");
        command
    }

    /// Fast-forwards the checkout to its upstream branch. git's messages go
    /// to the log, not into the error, which an alert may send on; the
    /// error only says when the disk was full (src/prune.rs).
    pub fn pull(&self) -> anyhow::Result<()> {
        let out = self
            .git()
            .args(["pull", "--ff-only", "--quiet"])
            .stdin(Stdio::null())
            .output()
            .context("could not run git pull")?;
        let mut stderr = std::io::stderr();
        // Only the log; the failure below is reported either way.
        let _ = stderr.write_all(&out.stdout);
        let _ = stderr.write_all(&out.stderr);
        if !out.status.success() {
            bail!(
                "git pull failed{}: {}",
                prune::no_space_note(&out.stderr),
                out.status
            );
        }
        Ok(())
    }

    /// Fetches the upstream branch without changing the checkout.
    pub fn fetch(&self) -> anyhow::Result<()> {
        let status = self
            .git()
            .args(["fetch", "--quiet"])
            .status()
            .context("could not run git fetch")?;
        if !status.success() {
            bail!("git fetch failed: {status}");
        }
        Ok(())
    }

    /// The text of `path` at `rev`, such as `@{u}` for the upstream branch.
    pub fn show(&self, rev: &str, path: &str) -> anyhow::Result<String> {
        let out = self
            .git()
            .args(["show", &format!("{rev}:{path}")])
            .output()
            .context("could not run git show")?;
        if !out.status.success() {
            bail!("git show {rev}:{path} failed: {}", out.status);
        }
        String::from_utf8(out.stdout).with_context(|| format!("{path} at {rev} isn't UTF-8"))
    }

    /// Every commit on the checked-out branch's first-parent line that
    /// changed any of `paths`, newest first: the states the branch was
    /// deployed in, not those of branches merged into it.
    pub fn revisions(&self, paths: &[&str]) -> anyhow::Result<Vec<String>> {
        let out = self
            .git()
            .args(["log", "--first-parent", "--format=%H", "--"])
            .args(paths)
            .output()
            .context("could not run git log")?;
        if !out.status.success() {
            bail!("git log {paths:?} failed: {}", out.status);
        }
        Ok(compose::lines(&String::from_utf8_lossy(&out.stdout)))
    }

    /// Whether the checkout's history is cut short (`git clone --depth`),
    /// so its oldest commits aren't the repo's.
    pub fn is_shallow(&self) -> anyhow::Result<bool> {
        let out = self
            .git()
            .args(["rev-parse", "--is-shallow-repository"])
            .output()
            .context("could not run git rev-parse")?;
        if !out.status.success() {
            bail!(
                "git rev-parse --is-shallow-repository failed: {}",
                out.status
            );
        }
        match String::from_utf8_lossy(&out.stdout).trim() {
            "true" => Ok(true),
            "false" => Ok(false),
            other => bail!("git rev-parse --is-shallow-repository said {other:?}"),
        }
    }

    /// The text of `path` at `rev`, or `None` when `rev` has no such file.
    /// Fails on any other error, unlike a failed [`Self::show`], which
    /// can't tell the two apart.
    pub fn show_if_present(&self, rev: &str, path: &str) -> anyhow::Result<Option<String>> {
        let out = self
            .git()
            .args(["ls-tree", "--name-only", rev, "--", path])
            .output()
            .context("could not run git ls-tree")?;
        if !out.status.success() {
            bail!("git ls-tree {rev} {path} failed: {}", out.status);
        }
        if compose::lines(&String::from_utf8_lossy(&out.stdout)).is_empty() {
            return Ok(None);
        }
        self.show(rev, path).map(Some)
    }

    /// The commit the checkout is at.
    pub fn head(&self) -> anyhow::Result<String> {
        let out = self
            .git()
            .args(["rev-parse", "HEAD"])
            .output()
            .context("could not run git rev-parse")?;
        if !out.status.success() {
            bail!("git rev-parse HEAD failed: {}", out.status);
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }
}

/// Whether `mounts`, lines of `SOURCE\tDESTINATION`, mount `dir` at itself.
fn mounted_at_same_path(mounts: &str, dir: &Path) -> bool {
    mounts.lines().any(|line| {
        line.split_once('\t').is_some_and(|(source, destination)| {
            Path::new(source) == dir && Path::new(destination) == dir
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_a_mount_at_the_same_path() {
        let mounts = "/var/run/docker.sock\t/var/run/docker.sock\n/srv/madgrades\t/srv/madgrades\n";
        assert!(mounted_at_same_path(mounts, Path::new("/srv/madgrades")));
    }

    #[test]
    fn refuses_a_mount_at_another_path() {
        let mounts = "/home/a/madgrades\t/srv/madgrades\n";
        assert!(!mounted_at_same_path(mounts, Path::new("/srv/madgrades")));
        assert!(!mounted_at_same_path("", Path::new("/srv/madgrades")));
    }
}
