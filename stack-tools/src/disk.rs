//! How full the host's disk is, read as the free share of the filesystem the
//! checkout is on, through its bind mount (compose.yml). On a host with one
//! disk, Docker's images are on it too.

use std::{path::Path, process::Command};

use anyhow::{Context, bail};

/// Under this free share the deployer alerts.
pub const MIN_FREE: f64 = 0.15;

/// The free share that counts as recovered, a little above [`MIN_FREE`],
/// so a disk hovering at the line doesn't alert on every pull.
pub const RECOVERED_FREE: f64 = 0.20;

/// The free space of the filesystem `dir` is on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Space {
    pub available_kib: u64,
    pub size_kib: u64,
}

impl Space {
    /// The share free, 0 to 1, out of what the owner can use (as `df`
    /// counts it, without the blocks reserved for root).
    pub fn free(self) -> f64 {
        if self.size_kib == 0 {
            return 0.0;
        }
        #[allow(clippy::cast_precision_loss)]
        let share = self.available_kib as f64 / self.size_kib as f64;
        share
    }

    /// Such as "9% free (2.1 of 23.4 GB)".
    pub fn describe(self) -> String {
        #[allow(clippy::cast_precision_loss)]
        let gb = |kib: u64| kib as f64 * 1024.0 / 1e9;
        format!(
            "{:.0}% free ({:.1} of {:.1} GB)",
            self.free() * 100.0,
            gb(self.available_kib),
            gb(self.size_kib)
        )
    }
}

pub fn space(dir: &Path) -> anyhow::Result<Space> {
    let out = Command::new("df")
        .args(["-Pk"])
        .arg(dir)
        .output()
        .context("could not run df")?;
    if !out.status.success() {
        bail!("df {} failed: {}", dir.display(), out.status);
    }
    parse_df(&String::from_utf8_lossy(&out.stdout))
}

/// Parses `df -Pk`: a header, then `FILESYSTEM BLOCKS USED AVAILABLE
/// CAPACITY MOUNTED-ON`, in KiB.
fn parse_df(out: &str) -> anyhow::Result<Space> {
    let Some(line) = out.lines().nth(1) else {
        bail!("df printed no filesystem: {out:?}");
    };
    let fields: Vec<&str> = line.split_whitespace().collect();
    let number = |index: usize| -> anyhow::Result<u64> {
        fields
            .get(index)
            .and_then(|field| field.parse().ok())
            .with_context(|| format!("unexpected df line {line:?}"))
    };
    let used = number(2)?;
    let available = number(3)?;
    Ok(Space {
        available_kib: available,
        size_kib: used + available,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_df() {
        let out = "Filesystem     1024-blocks     Used Available Capacity Mounted on\n\
                   /dev/sda1         25000000 21000000   2000000      92% /\n";
        let space = parse_df(out).unwrap();
        assert_eq!(space.available_kib, 2_000_000);
        assert_eq!(space.size_kib, 23_000_000);
        assert!(space.free() < MIN_FREE);
        assert_eq!(space.describe(), "9% free (2.0 of 23.6 GB)");
        assert!(parse_df("Filesystem\n").is_err());
        assert!(parse_df("").is_err());
    }

    #[test]
    fn an_empty_filesystem_is_full() {
        let space = Space {
            available_kib: 0,
            size_kib: 0,
        };
        assert!(space.free() < MIN_FREE);
    }
}
