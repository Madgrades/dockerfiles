//! Runs `docker compose` for the stack in a directory, and the few `docker`
//! commands that act on one container.

use std::{
    ffi::OsStr,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, bail};

use crate::{env_schema::EnvFile, prune, rollback};

/// The Compose project whose files and `.env` are in `dir`.
pub struct Compose {
    dir: PathBuf,
}

impl Compose {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The checkout, with compose.yml and .env.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `docker compose` in the project's directory. `PWD` is set to it too,
    /// since compose.yml mounts the checkout at `${PWD}` and a process
    /// started without a shell has no `PWD` of its own.
    ///
    /// While a rollback is in place, `COMPOSE_FILE` adds its override to the
    /// files `.env` names (src/rollback.rs).
    fn command(&self) -> Command {
        let mut command = self.pinned_command();
        if let Some(files) = self.rollback_compose_file() {
            command.env("COMPOSE_FILE", files);
        }
        command
    }

    /// `docker compose` with the checkout's own files only, as main pins.
    fn pinned_command(&self) -> Command {
        let mut command = Command::new("docker");
        command
            .arg("compose")
            .current_dir(&self.dir)
            .env("PWD", &self.dir);
        command
    }

    /// The image main pins for `service` in `profile`, without a rollback.
    pub fn pinned_image(&self, profile: &str, service: &str) -> anyhow::Result<String> {
        let mut command = self.pinned_command();
        command.args(["--profile", profile, "config", "--images", service]);
        match lines(&output(&mut command)?).as_slice() {
            [image] => Ok(image.clone()),
            other => bail!("expected one image for {service}, found {other:?}"),
        }
    }

    fn rollback_compose_file(&self) -> Option<String> {
        if !rollback::active(&self.dir) {
            return None;
        }
        // A .env that doesn't parse fails the deploy's own check first.
        let env = std::fs::read_to_string(self.dir.join(".env"))
            .ok()
            .and_then(|text| EnvFile::parse(&text).ok());
        let Some(env) = env else {
            eprintln!(
                "warning: .env doesn't parse, so {} isn't applied",
                rollback::FILE
            );
            return None;
        };
        rollback::compose_file(&self.dir, env.get("COMPOSE_FILE"))
    }

    /// Runs `docker compose ARGS`, its output going to ours, and fails when it
    /// does.
    pub fn run<I, S>(&self, args: I) -> anyhow::Result<()>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = self.command();
        command.args(args);
        status(&mut command)
    }

    /// Runs `docker compose ARGS` like [`Self::run`], its output going to
    /// ours once it ends, and fails noting when the disk was full
    /// (src/prune.rs), such as for a pull.
    pub fn run_noting_space<I, S>(&self, args: I) -> anyhow::Result<()>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = self.command();
        command.args(args).stdin(Stdio::null());
        let out = command
            .output()
            .with_context(|| format!("could not run {}", describe(&command)))?;
        let mut stderr = std::io::stderr();
        // Only the log; the failure below is reported either way.
        let _ = stderr.write_all(&out.stdout);
        let _ = stderr.write_all(&out.stderr);
        if !out.status.success() {
            bail!(
                "{} failed{}: {}",
                describe(&command),
                prune::no_space_note(&out.stderr),
                out.status
            );
        }
        Ok(())
    }

    /// Runs `docker compose ARGS` and returns what it printed.
    pub fn output<I, S>(&self, args: I) -> anyhow::Result<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = self.command();
        command.args(args);
        output(&mut command)
    }

    /// Every image the checkout's files name in any profile, with and
    /// without a rollback override.
    pub fn all_images(&self) -> anyhow::Result<Vec<String>> {
        const ARGS: [&str; 4] = ["--profile", "*", "config", "--images"];
        let mut images = lines(&self.output(ARGS)?);
        let mut command = self.pinned_command();
        command.args(ARGS);
        images.extend(lines(&output(&mut command)?));
        images.sort();
        images.dedup();
        Ok(images)
    }

    /// The services the profiles in `COMPOSE_PROFILES` enable.
    pub fn services(&self) -> anyhow::Result<Vec<String>> {
        Ok(lines(&self.output(["config", "--services"])?))
    }

    /// The hash of `service`'s current config, which Compose also labels each
    /// container with, so a container made from another config has another.
    pub fn config_hash(&self, service: &str) -> anyhow::Result<String> {
        let out = self.output(["config", "--hash", service])?;
        parse_hash(&out, service)
    }

    /// The image `service`'s current config names.
    pub fn image(&self, profile: &str, service: &str) -> anyhow::Result<String> {
        let out = self.output(["--profile", profile, "config", "--images", service])?;
        match lines(&out).as_slice() {
            [image] => Ok(image.clone()),
            other => bail!("expected one image for {service}, found {other:?}"),
        }
    }

    /// The IDs of `service`'s running containers, or with `all` of every one
    /// that exists, stopped too.
    pub fn containers(&self, service: &str, all: bool) -> anyhow::Result<Vec<String>> {
        let mut args = vec!["ps", "-q"];
        if all {
            args.push("-a");
        }
        args.push(service);
        Ok(lines(&self.output(args)?))
    }
}

/// Runs `docker ARGS` and returns what it printed.
pub fn docker<I, S>(args: I) -> anyhow::Result<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let mut command = Command::new("docker");
    command.args(args);
    output(&mut command)
}

/// Prints `docker logs --tail 50` of a container, for a failure's
/// diagnosis.
pub fn print_logs(id: &str) {
    let mut command = Command::new("docker");
    command.args(["logs", "--tail", "50", id]);
    // The logs only help explain an error that is reported anyway.
    if let Err(error) = status(&mut command) {
        eprintln!("could not print {id}'s logs: {error:#}");
    }
}

fn status(command: &mut Command) -> anyhow::Result<()> {
    let status = command
        .status()
        .with_context(|| format!("could not run {}", describe(command)))?;
    if !status.success() {
        bail!("{} failed: {status}", describe(command));
    }
    Ok(())
}

fn output(command: &mut Command) -> anyhow::Result<String> {
    let out = command
        .stderr(Stdio::inherit())
        .output()
        .with_context(|| format!("could not run {}", describe(command)))?;
    if !out.status.success() {
        bail!("{} failed: {}", describe(command), out.status);
    }
    String::from_utf8(out.stdout)
        .with_context(|| format!("{} printed non-UTF-8", describe(command)))
}

fn describe(command: &Command) -> String {
    let mut words = vec![command.get_program().to_string_lossy().into_owned()];
    words.extend(
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned()),
    );
    words.join(" ")
}

/// The non-empty lines of a command's output.
pub fn lines(out: &str) -> Vec<String> {
    out.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The hash in `docker compose config --hash SERVICE`'s output, a line
/// `SERVICE HASH`.
fn parse_hash(out: &str, service: &str) -> anyhow::Result<String> {
    for line in out.lines() {
        if let Some((name, hash)) = line.trim().split_once(' ')
            && name == service
            && !hash.is_empty()
        {
            return Ok(hash.trim().to_owned());
        }
    }
    bail!("no hash for {service} in {out:?}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_services_hash() {
        assert_eq!(
            parse_hash("api-v2 0b4b68fd\n", "api-v2").unwrap(),
            "0b4b68fd"
        );
    }

    #[test]
    fn refuses_another_services_hash() {
        assert!(parse_hash("site 0b4b68fd\n", "api-v2").is_err());
        assert!(parse_hash("", "api-v2").is_err());
    }

    #[test]
    fn lines_skips_blanks() {
        assert_eq!(lines("a\n\n b \n"), ["a", "b"]);
    }
}
