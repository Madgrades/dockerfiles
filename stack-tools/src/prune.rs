//! Removes the stack's old images after a deploy. Every pin leaves the image
//! it replaced on disk, 300 to 400 MB for site-v2 and api-v2, and nothing
//! else removes them, so a host's disk fills and its deploys stop.
//!
//! Only images of the stack's own repositories under ghcr.io/madgrades/
//! that its compose files name, in any profile, are removed; public images
//! such as caddy or mariadb, which another project on the host may share,
//! are left alone. Of those it keeps:
//! - every image a container was made from, running or stopped, such as the
//!   seed data's, whose stopped container records which image it ran;
//! - every image the checkout's files name, in every profile and with and
//!   without a rollback override (src/rollback.rs), such as v1's jobs,
//!   which have no container between runs;
//! - for site-v2 and api-v2, the image this environment's pins file named
//!   before the current one, so a rollback by reverting the pin, or the
//!   deploy check's re-pin of the previous image (scripts/verify-deploy),
//!   starts without a download.
//!
//! It runs only `docker image rm`, never with `--force`, so Docker itself
//! refuses an image a container uses; volumes, containers, networks and the
//! build cache are never touched.

use std::{
    collections::{BTreeMap, HashSet},
    process::{Command, Stdio},
};

use anyhow::{Context, bail};

use crate::{
    checkout::Checkout,
    compose::{self, Compose},
    env_schema::Environment,
};

/// The repositories whose previous pin is kept for a rollback.
const KEEP_PREVIOUS: [&str; 2] = ["ghcr.io/madgrades/site-v2", "ghcr.io/madgrades/api-v2"];

/// How many of the pins file's commits are searched for the previous pins.
const HISTORY: usize = 200;

/// The registry namespace of the stack's own images, the only ones removed.
const OWN: &str = "ghcr.io/madgrades/";

/// What a command prints when the disk is full (ENOSPC).
const NO_SPACE: &str = "no space left on device";

const LISTING: &str = "{{.ID}}\t{{.Repository}}\t{{.Tag}}\t{{.Digest}}";

/// Whether a command's output says the disk is full.
pub fn says_no_space(output: &[u8]) -> bool {
    String::from_utf8_lossy(output)
        .to_ascii_lowercase()
        .contains(NO_SPACE)
}

/// Whether `error` came from a full disk. The commands that can fail so
/// name it in their errors (src/checkout.rs, src/compose.rs).
pub fn is_no_space(error: &anyhow::Error) -> bool {
    format!("{error:#}").to_ascii_lowercase().contains(NO_SPACE)
}

/// The words an error adds when its command's output said the disk is
/// full, so [`is_no_space`] finds it without the output, which may name
/// more than it should, going into an alert.
pub fn no_space_note(output: &[u8]) -> &'static str {
    if says_no_space(output) {
        ": no space left on device"
    } else {
        ""
    }
}

/// Runs `step`, and when it fails for want of disk space, removes unused
/// images once and runs it again.
pub fn with_room<T>(
    compose: &Compose,
    checkout: &Checkout,
    environment: Environment,
    what: &str,
    mut step: impl FnMut() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    match step() {
        Err(error) if is_no_space(&error) => {
            eprintln!("{what} ran out of disk space; removing unused images and trying once more");
            if let Err(prune_error) = prune(compose, checkout, environment, false) {
                eprintln!("error: could not remove unused images: {prune_error:#}");
                return Err(error);
            }
            step()
        }
        result => result,
    }
}

/// Removes the stack's images that nothing uses or needs (above), or with
/// `dry_run` only lists them.
pub fn prune(
    compose: &Compose,
    checkout: &Checkout,
    environment: Environment,
    dry_run: bool,
) -> anyhow::Result<()> {
    let Some(pins_file) = environment.pins_file() else {
        eprintln!("Not removing images: without a pins file, the previous ones aren't known");
        return Ok(());
    };
    let pinned_images = compose.all_images()?;
    let mut keep: Vec<Reference> = pinned_images.iter().map(|r| Reference::parse(r)).collect();
    let repositories: HashSet<String> = keep
        .iter()
        .map(|r| r.repository.clone())
        .filter(|repository| repository.starts_with(OWN))
        .collect();
    let previous = previous_pins(checkout, pins_file)?;
    for image in &previous {
        eprintln!("Keeping the previous pin {image}");
        keep.push(Reference::parse(image));
    }
    let mut ids = in_use()?;
    // Belt and braces beside the names: the IDs of the images named. An
    // image not on disk, such as a profile's this host doesn't run, has none.
    for reference in pinned_images.iter().chain(&previous) {
        if let Some(id) = image_id(reference)? {
            ids.insert(id);
        }
    }
    let listed = parse_listing(&compose::docker([
        "image",
        "ls",
        "--digests",
        "--no-trunc",
        "--format",
        LISTING,
    ])?)?;
    let unused = removable(&listed, &repositories, &keep, &ids);
    if unused.is_empty() {
        eprintln!("No unused images to remove");
        return Ok(());
    }
    for (id, references) in &unused {
        let names = references.join(" ");
        if dry_run {
            eprintln!("Would remove {names}");
            continue;
        }
        remove(id, references);
    }
    Ok(())
}

/// Removes image `id` by each of its `references` in turn, until it is
/// gone: the image store may delete it with its first name, or only with
/// its last. Never with --force, so Docker refuses an image a container
/// uses, even one started since the listing.
fn remove(id: &str, references: &[String]) {
    let names = references.join(" ");
    for reference in references {
        match image_id(id) {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(error) => {
                eprintln!("warning: could not remove {names}: {error:#}");
                return;
            }
        }
        // Another name may still work, such as the digest when the tag
        // doesn't.
        if let Err(error) = compose::docker(["image", "rm", reference]) {
            eprintln!("warning: could not remove {reference}: {error:#}");
        }
    }
    match image_id(id) {
        Ok(None) => eprintln!("Removed {names}"),
        Ok(Some(_)) => eprintln!("warning: {names} is still there"),
        Err(error) => eprintln!("warning: could not tell whether {names} is gone: {error:#}"),
    }
}

/// The ID of the image `reference` names, or `None` when it isn't on disk.
/// Fails on any other error, such as the daemon not answering.
fn image_id(reference: &str) -> anyhow::Result<Option<String>> {
    let out = Command::new("docker")
        .args(["image", "inspect", "-f", "{{.Id}}", reference])
        .stdin(Stdio::null())
        .output()
        .context("could not run docker image inspect")?;
    if out.status.success() {
        return Ok(Some(String::from_utf8_lossy(&out.stdout).trim().to_owned()));
    }
    let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
    if stderr.contains("no such image") || stderr.contains("not found") {
        return Ok(None);
    }
    bail!(
        "docker image inspect {reference} failed: {}: {}",
        out.status,
        stderr.trim()
    )
}

/// The image `pins`, a compose file, names for `repository`.
pub fn pinned<'a>(pins: &'a str, repository: &str) -> Option<&'a str> {
    pins.lines()
        .filter_map(|line| line.trim().strip_prefix("image: "))
        .map(str::trim)
        .find(|image| Reference::parse(image).repository == repository)
}

/// For each repository in [`KEEP_PREVIOUS`], the image `file` pinned before
/// the one it pins now, searching its last [`HISTORY`] changes.
fn previous_pins(checkout: &Checkout, file: &str) -> anyhow::Result<Vec<String>> {
    let current = checkout.show("HEAD", file)?;
    let mut wanted: Vec<(&str, &str)> = KEEP_PREVIOUS
        .iter()
        .filter_map(|repository| Some((*repository, pinned(&current, repository)?)))
        .collect();
    let mut previous = Vec::new();
    for revision in checkout.revisions(file, HISTORY)? {
        if wanted.is_empty() {
            break;
        }
        // A commit that deleted the file has none.
        let Ok(text) = checkout.show(&revision, file) else {
            continue;
        };
        wanted.retain(|(repository, now)| match pinned(&text, repository) {
            Some(then) if then != *now => {
                previous.push(then.to_owned());
                false
            }
            _ => true,
        });
    }
    for (repository, _) in wanted {
        eprintln!(
            "warning: no earlier {repository} pin in {file}'s last {HISTORY} changes, so none is kept for a rollback"
        );
    }
    Ok(previous)
}

/// The IDs of the images every container, running or stopped, was made from.
fn in_use() -> anyhow::Result<HashSet<String>> {
    let containers = compose::lines(&compose::docker(["ps", "-aq", "--no-trunc"])?);
    if containers.is_empty() {
        return Ok(HashSet::new());
    }
    let images = compose::docker(
        ["inspect", "-f", "{{.Image}}"]
            .into_iter()
            .chain(containers.iter().map(String::as_str)),
    )?;
    Ok(compose::lines(&images).into_iter().collect())
}

/// An image reference, `REPOSITORY[:TAG][@DIGEST]`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Reference {
    repository: String,
    tag: Option<String>,
    digest: Option<String>,
}

impl Reference {
    fn parse(reference: &str) -> Self {
        let (name, digest) = match reference.split_once('@') {
            Some((name, digest)) => (name, Some(digest.to_owned())),
            None => (reference, None),
        };
        // The tag follows the last colon after the last slash: a colon
        // before it is a registry's port.
        let base = name.rfind('/').map_or(0, |slash| slash + 1);
        let (repository, tag) = match name[base..].rfind(':') {
            Some(colon) => (
                &name[..base + colon],
                Some(name[base + colon + 1..].to_owned()),
            ),
            None => (name, None),
        };
        Self {
            repository: repository.to_owned(),
            tag,
            digest,
        }
    }
}

/// One line of `docker image ls --digests` ([`LISTING`]): one name of an
/// image, which may have several.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Listed {
    id: String,
    repository: Option<String>,
    tag: Option<String>,
    digest: Option<String>,
}

/// Parses the listing, failing on any line it doesn't understand, so an
/// image's name in another repository is never missed.
fn parse_listing(out: &str) -> anyhow::Result<Vec<Listed>> {
    let some = |field: &str| (field != "<none>" && !field.is_empty()).then(|| field.to_owned());
    out.lines()
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| !line.is_empty())
        .map(
            |line| match line.split('\t').collect::<Vec<_>>().as_slice() {
                [id, repository, tag, digest] if !id.is_empty() => Ok(Listed {
                    id: (*id).to_owned(),
                    repository: some(repository),
                    tag: some(tag),
                    digest: some(digest),
                }),
                _ => bail!("unexpected line in docker image ls: {line:?}"),
            },
        )
        .collect()
}

/// Whether `listed` is a name of an image `keep` names: the same repository
/// and the same tag or digest.
fn named_by(listed: &Listed, keep: &Reference) -> bool {
    listed.repository.as_deref() == Some(keep.repository.as_str())
        && ((keep.digest.is_some() && listed.digest == keep.digest)
            || (keep.tag.is_some() && listed.tag == keep.tag))
}

/// Each image that can go, by ID, with the names to remove it by: every one of its names
/// is in `repositories`, none is in `keep`, and its ID isn't in `ids`. An
/// image with a name elsewhere, or none, stays.
fn removable(
    listed: &[Listed],
    repositories: &HashSet<String>,
    keep: &[Reference],
    ids: &HashSet<String>,
) -> Vec<(String, Vec<String>)> {
    let mut images: BTreeMap<&str, Vec<&Listed>> = BTreeMap::new();
    for line in listed {
        images.entry(line.id.as_str()).or_default().push(line);
    }
    images
        .into_iter()
        .filter(|(id, _)| !ids.contains(*id))
        .filter(|(_, names)| {
            names.iter().all(|name| {
                name.repository
                    .as_ref()
                    .is_some_and(|repository| repositories.contains(repository))
                    && (name.tag.is_some() || name.digest.is_some())
                    && !keep.iter().any(|keep| named_by(name, keep))
            })
        })
        .map(|(id, names)| {
            let mut references: Vec<String> = Vec::new();
            for name in names {
                let repository = name.repository.as_deref().unwrap_or_default();
                if let Some(tag) = &name.tag {
                    references.push(format!("{repository}:{tag}"));
                }
                if let Some(digest) = &name.digest {
                    references.push(format!("{repository}@{digest}"));
                }
            }
            references.sort();
            references.dedup();
            (id.to_owned(), references)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SITE: &str = "ghcr.io/madgrades/site-v2";

    fn line(id: &str, repository: &str, tag: &str, digest: &str) -> String {
        format!("{id}\t{repository}\t{tag}\t{digest}\n")
    }

    #[test]
    fn parses_references() {
        assert_eq!(
            Reference::parse("ghcr.io/madgrades/site-v2:sha-1@sha256:aa"),
            Reference {
                repository: SITE.to_owned(),
                tag: Some("sha-1".to_owned()),
                digest: Some("sha256:aa".to_owned()),
            }
        );
        assert_eq!(
            Reference::parse("localhost:5000/site@sha256:aa"),
            Reference {
                repository: "localhost:5000/site".to_owned(),
                tag: None,
                digest: Some("sha256:aa".to_owned()),
            }
        );
        assert_eq!(Reference::parse("caddy").tag, None);
    }

    #[test]
    fn finds_a_pin_by_repository() {
        let pins = "services:\n  site:\n    image: ghcr.io/madgrades/site-v2:sha-1@sha256:aa\n  \
                    api-v2:\n    image: ghcr.io/madgrades/api-v2:sha-2@sha256:bb\n";
        assert_eq!(
            pinned(pins, SITE),
            Some("ghcr.io/madgrades/site-v2:sha-1@sha256:aa")
        );
        assert_eq!(
            pinned(pins, "ghcr.io/madgrades/api-v2"),
            Some("ghcr.io/madgrades/api-v2:sha-2@sha256:bb")
        );
        assert_eq!(pinned(pins, "ghcr.io/madgrades/site"), None);
    }

    #[test]
    fn parses_the_listing() {
        let listed = parse_listing(
            &(line("sha256:1", SITE, "<none>", "sha256:aa")
                + &line("sha256:2", "<none>", "<none>", "<none>")),
        )
        .unwrap();
        assert_eq!(
            listed[0],
            Listed {
                id: "sha256:1".to_owned(),
                repository: Some(SITE.to_owned()),
                tag: None,
                digest: Some("sha256:aa".to_owned()),
            }
        );
        assert_eq!(listed[1].repository, None);
        // A line cut short fails the whole listing rather than being skipped.
        assert!(parse_listing(&format!("sha256:3\t{SITE}\tsha-1\n")).is_err());
    }

    #[test]
    fn removes_only_unused_unnamed_images_of_the_stack() {
        let listed = parse_listing(
            &[
                // The current pin, the previous one and an older one.
                line("sha256:cur", SITE, "<none>", "sha256:c"),
                line("sha256:prev", SITE, "<none>", "sha256:p"),
                line("sha256:old", SITE, "sha-old", "sha256:o"),
                // Old, but a stopped container was made from it.
                line("sha256:used", SITE, "<none>", "sha256:u"),
                // Old, but also named in a repository the stack doesn't have.
                line("sha256:shared", SITE, "<none>", "sha256:s"),
                line("sha256:shared", "someone/else", "latest", "<none>"),
                // Not the stack's.
                line("sha256:other", "postgres", "16", "sha256:x"),
                // Dangling.
                line("sha256:dangling", "<none>", "<none>", "<none>"),
                // Kept by its tag, though its digest differs.
                line("sha256:tagged", SITE, "sha-cur", "sha256:t"),
            ]
            .concat(),
        )
        .unwrap();
        let repositories: HashSet<String> = [SITE.to_owned()].into();
        let keep = [
            Reference::parse(&format!("{SITE}:sha-cur@sha256:c")),
            Reference::parse(&format!("{SITE}:sha-prev@sha256:p")),
        ];
        let ids: HashSet<String> = ["sha256:used".to_owned()].into();
        assert_eq!(
            removable(&listed, &repositories, &keep, &ids),
            vec![(
                "sha256:old".to_owned(),
                vec![format!("{SITE}:sha-old"), format!("{SITE}@sha256:o")]
            )]
        );
    }

    #[test]
    fn an_image_in_use_stays_whatever_its_name() {
        let listed = parse_listing(&line("sha256:cur", SITE, "<none>", "sha256:c")).unwrap();
        let repositories: HashSet<String> = [SITE.to_owned()].into();
        let ids: HashSet<String> = ["sha256:cur".to_owned()].into();
        assert_eq!(
            removable(&listed, &repositories, &[], &ids),
            Vec::<(String, Vec<String>)>::new()
        );
    }

    #[test]
    fn spots_a_full_disk() {
        assert!(says_no_space(
            b"error: unable to write file x: No space left on device\n"
        ));
        assert!(!says_no_space(b"fatal: unable to access the remote\n"));
        let error = anyhow::anyhow!(
            "git pull failed{}",
            no_space_note(b"No space left on device")
        );
        assert!(is_no_space(&error));
        assert!(!is_no_space(&anyhow::anyhow!("git pull failed")));
    }
}
