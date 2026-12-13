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
//! - for each of those repositories, the images the checkout pinned before
//!   its current ones, in compose.yml or this environment's pins file, so a
//!   rollback by reverting the pin, or the deploy check's re-pin of the
//!   previous image (scripts/verify-deploy), starts without a download.
//!
//! When the previous pins can't be known for sure, such as in a shallow
//! clone or when git fails, it removes nothing.
//!
//! It runs only `docker image rm`, never with `--force`, so Docker itself
//! refuses an image a container uses; volumes, containers, networks and the
//! build cache are never touched.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    process::{Command, Stdio},
};

use anyhow::{Context, bail};

use crate::{
    checkout::Checkout,
    compose::{self, Compose},
    env_schema::Environment,
};

/// The compose file every environment shares. It pins the images the
/// environments' pins files don't, such as stack-tools.
const SHARED: &str = "compose.yml";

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
    let previous = previous_pins(checkout, pins_file)
        .context("not removing images: the previous pins, kept for a rollback, aren't known")?;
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
    // Docker's message goes to the log, not into the error, which an alert
    // may send on.
    eprintln!("{}", stderr.trim());
    bail!(
        "docker image inspect {reference} failed{}: {}",
        no_space_note(&out.stderr),
        out.status
    )
}

/// The image `pins`, a compose file, names for `repository`.
pub fn pinned<'a>(pins: &'a str, repository: &str) -> Option<&'a str> {
    pins.lines()
        .filter_map(|line| line.trim().strip_prefix("image: "))
        .map(str::trim)
        .find(|image| Reference::parse(image).repository == repository)
}

/// The images of the stack's own repositories pinned before the current
/// ones, by compose.yml and `pins_file` together, searching every commit
/// that changed either. Fails when it can't be sure of them: a shallow
/// history may have lost the commit with the previous pin.
fn previous_pins(checkout: &Checkout, pins_file: &str) -> anyhow::Result<Vec<String>> {
    if checkout.is_shallow()? {
        bail!("the checkout's history is shallow, so it may not have the previous pins");
    }
    let files = [SHARED, pins_file];
    let at = |revision: &str| -> anyhow::Result<String> {
        let mut text = String::new();
        for file in files {
            if let Some(part) = checkout.show_if_present(revision, file)? {
                text.push_str(&part);
                text.push('\n');
            }
        }
        Ok(text)
    };
    let current = own_pins(&at("HEAD")?);
    let revisions = checkout.revisions(&files)?;
    previous_of(&current, revisions.iter().map(|revision| at(revision)))
}

/// For each image `current` pins now, the images of its repository pinned
/// at the newest revision of `history` (newest first) that didn't pin it,
/// leaving out those pinned now: what ran before it. Going by image, not
/// repository, a service still on an older pin of a repository that another
/// service has moved on from keeps its own previous image too. An image
/// pinned in every revision has none. Fails when a revision can't be read,
/// rather than skipping it and keeping an older image instead.
fn previous_of(
    current: &Pins,
    history: impl IntoIterator<Item = anyhow::Result<String>>,
) -> anyhow::Result<Vec<String>> {
    let mut wanted: Vec<(&String, &String)> = current
        .iter()
        .flat_map(|(repository, images)| images.iter().map(move |image| (repository, image)))
        .collect();
    let mut previous = BTreeSet::new();
    for text in history {
        if wanted.is_empty() {
            break;
        }
        let then = own_pins(&text?);
        wanted.retain(|(repository, image)| {
            let pinned_then = then.get(*repository);
            if pinned_then.is_some_and(|images| images.contains(*image)) {
                return true;
            }
            // Not pinned yet here: what the repository pinned then and
            // doesn't now is what ran before.
            previous.extend(
                pinned_then
                    .into_iter()
                    .flatten()
                    .filter(|then| !current[*repository].contains(*then))
                    .cloned(),
            );
            false
        });
    }
    for (_, image) in wanted {
        eprintln!(
            "{image} is pinned in every commit that changed the compose files, so no earlier image is kept"
        );
    }
    Ok(previous.into_iter().collect())
}

/// The images of the stack's own repositories, by repository.
type Pins = BTreeMap<String, BTreeSet<String>>;

/// The images of the stack's own repositories that `text`, compose files,
/// pins.
fn own_pins(text: &str) -> Pins {
    let mut pins = Pins::new();
    for image in text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("image: "))
        .map(str::trim)
    {
        let repository = Reference::parse(image).repository;
        if repository.starts_with(OWN) {
            pins.entry(repository).or_default().insert(image.to_owned());
        }
    }
    pins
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

    const TOOLS: &str = "ghcr.io/madgrades/stack-tools";

    /// compose.yml pinning stack-tools `tools` for two services, a
    /// public image, and site-v2 `site` when given.
    fn shared(tools: &str, site: Option<&str>) -> String {
        let site = site.map_or(String::new(), |site| {
            format!("  site:\n    image: {SITE}:{site}\n")
        });
        format!(
            "services:\n  caddy:\n    image: caddy:2@sha256:cc\n  \
             deployer:\n    image: {TOOLS}:{tools}\n  split:\n    image: {TOOLS}:{tools}\n{site}"
        )
    }

    fn history(texts: &[String]) -> Vec<anyhow::Result<String>> {
        texts.iter().map(|text| Ok(text.clone())).collect()
    }

    #[test]
    fn keeps_the_previous_pin_of_every_own_repository() {
        // Newest first: stack-tools changed in compose.yml at the newest
        // commit, site-v2 in the pins file two commits back.
        let texts = [
            shared("t3", Some("s2")),
            shared("t2", Some("s2")),
            shared("t2", Some("s2")),
            shared("t1", Some("s1")),
        ];
        let current = own_pins(&texts[0]);
        assert_eq!(
            current.keys().collect::<Vec<_>>(),
            [SITE, TOOLS],
            "public images aren't the stack's"
        );
        let mut previous = previous_of(&current, history(&texts)).unwrap();
        previous.sort();
        assert_eq!(previous, [format!("{SITE}:s1"), format!("{TOOLS}:t2")]);
    }

    #[test]
    fn a_pin_split_by_an_override_keeps_what_ran_before() {
        // Beta's pins file overrode the deployer's stack-tools with t2 while
        // split kept t1; then compose.yml moved both to t2 and the override
        // went. The previous image is t1, which split still runs at first.
        let beta = format!("services:\n  deployer:\n    image: {TOOLS}:t2\n");
        let texts = [
            shared("t2", None),
            shared("t1", None) + &beta,
            shared("t1", None),
        ];
        let previous = previous_of(&own_pins(&texts[0]), history(&texts)).unwrap();
        assert_eq!(previous, [format!("{TOOLS}:t1")]);
        // While the override is in place, t1 is still current: nothing older is
        // needed, and nothing current is listed as previous.
        let previous = previous_of(&own_pins(&texts[1]), history(&texts[1..])).unwrap();
        assert_eq!(previous, Vec::<String>::new());
    }

    #[test]
    fn a_service_left_on_the_shared_pin_keeps_its_own_previous_image() {
        // compose.yml moved stack-tools from t0 to t1, then beta's pins file
        // overrode only the deployer's with t2. split still runs t1, so t0,
        // what ran before t1, stays too.
        let beta = format!("services:\n  deployer:\n    image: {TOOLS}:t2\n");
        let texts = [
            shared("t1", None) + &beta,
            shared("t1", None),
            shared("t0", None),
        ];
        let previous = previous_of(&own_pins(&texts[0]), history(&texts)).unwrap();
        assert_eq!(previous, [format!("{TOOLS}:t0")]);
    }

    #[test]
    fn a_revert_keeps_the_image_it_reverted() {
        let texts = [shared("t1", None), shared("t2", None), shared("t1", None)];
        let previous = previous_of(&own_pins(&texts[0]), history(&texts)).unwrap();
        assert_eq!(previous, [format!("{TOOLS}:t2")]);
    }

    #[test]
    fn a_repository_added_later_or_never_changed_has_no_previous_pin() {
        let texts = [shared("t1", Some("s1")), shared("t1", None)];
        let previous = previous_of(&own_pins(&texts[0]), history(&texts)).unwrap();
        assert_eq!(previous, Vec::<String>::new());
    }

    #[test]
    fn a_revision_it_cannot_read_stops_the_search() {
        let current = own_pins(&shared("t2", None));
        let history = vec![
            Ok(shared("t2", None)),
            Err(anyhow::anyhow!("git show failed")),
            Ok(shared("t0", None)),
        ];
        assert!(previous_of(&current, history).is_err());
    }

    /// Runs git in `dir` without the user's config, failing the test on an
    /// error.
    fn git(dir: &std::path::Path, args: &[&str]) {
        let status = Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed: {status}");
    }

    #[test]
    fn finds_previous_pins_in_git_and_refuses_a_shallow_clone() {
        let root = std::env::temp_dir().join(format!("prune-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--quiet", "-b", "main"]);
        let pins = |site: &str| format!("services:\n  site:\n    image: {SITE}:{site}\n");
        for (tools, site) in [("t1", "s1"), ("t2", "s1"), ("t2", "s2")] {
            std::fs::write(repo.join(SHARED), shared(tools, None)).unwrap();
            std::fs::write(repo.join("compose.beta.yml"), pins(site)).unwrap();
            // A commit that changes neither file is skipped.
            std::fs::write(repo.join("README.md"), format!("{tools} {site}\n")).unwrap();
            git(&repo, &["add", "-A"]);
            git(&repo, &["commit", "--quiet", "-m", "pin"]);
        }
        std::fs::write(repo.join("README.md"), "docs\n").unwrap();
        git(&repo, &["commit", "--quiet", "-am", "docs"]);

        let checkout = Checkout::open(repo.clone()).unwrap();
        let mut previous = previous_pins(&checkout, "compose.beta.yml").unwrap();
        previous.sort();
        assert_eq!(previous, [format!("{SITE}:s1"), format!("{TOOLS}:t1")]);

        let url = format!("file://{}", repo.display());
        git(
            &root,
            &["clone", "--quiet", "--depth", "1", &url, "shallow"],
        );
        let shallow = Checkout::open(root.join("shallow")).unwrap();
        let error = previous_pins(&shallow, "compose.beta.yml").unwrap_err();
        assert!(format!("{error:#}").contains("shallow"), "{error:#}");
        std::fs::remove_dir_all(&root).unwrap();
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
