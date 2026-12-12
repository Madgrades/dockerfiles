//! Putting the site back on the image it ran before a deploy whose watch
//! failed (src/watch.rs), until main pins another.
//!
//! The deployer writes `compose.rollback.yml` (gitignored) beside the
//! checkout's own files, naming the previous image for the site and the bad
//! one it replaces, and adds it to every `docker compose` it runs
//! (src/compose.rs). So the rollback survives a restart of the deployer and
//! commits that change something else, and it is dropped as soon as main
//! pins another site image: a fix, or the previous image again.

use std::path::Path;

use anyhow::{Context, bail};

/// The override's name, in the checkout.
pub const FILE: &str = "compose.rollback.yml";

const BAD_PREFIX: &str = "# bad: ";

/// The override for a rollback from `bad`, deployed at commit `head`, to
/// `previous`.
pub fn render(head: &str, bad: &str, previous: &str, reason: &str) -> String {
    // The reason is one comment line; it names services and numbers only.
    let reason = reason.replace('\n', " ");
    format!(
        "# Written by the deployer: the site's watch after deploying {head} failed\n\
         # ({reason}), so the site runs the image it replaced until main pins\n\
         # another than the one below. Removed then, by the deployer.\n\
         {BAD_PREFIX}{bad}\n\
         services:\n  site:\n    image: {previous}\n"
    )
}

/// The bad image an override replaces.
pub fn bad_of(text: &str) -> Option<&str> {
    text.lines()
        .find_map(|line| line.strip_prefix(BAD_PREFIX))
        .map(str::trim)
}

/// Whether a rollback is in place.
pub fn active(dir: &Path) -> bool {
    dir.join(FILE).exists()
}

/// Whether `image` can go into the override as is: a pinned reference, so
/// nothing in it reads as YAML.
pub fn check_image(image: &str) -> anyhow::Result<()> {
    let ok = !image.is_empty()
        && image
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/:@._-".contains(c));
    if !ok {
        bail!("{image:?} isn't an image reference");
    }
    Ok(())
}

/// Removes the override once main pins a site image other than the bad
/// one, `pinned` being the image the checkout's own files name.
pub fn clear_unless_pinned(dir: &Path, pinned: &str) -> anyhow::Result<()> {
    let path = dir.join(FILE);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    if bad_of(&text) == Some(pinned) {
        eprintln!("Keeping the rollback in {FILE}: main still pins {pinned}");
        return Ok(());
    }
    eprintln!("Main pins another site image; removing {FILE}");
    std::fs::remove_file(&path).with_context(|| format!("could not remove {}", path.display()))
}

/// Writes the override.
pub fn write(dir: &Path, text: &str) -> anyhow::Result<()> {
    let path = dir.join(FILE);
    std::fs::write(&path, text).with_context(|| format!("could not write {}", path.display()))
}

/// `COMPOSE_FILE` with the override added to the files `.env` names, or
/// `None` when there is no override.
pub fn compose_file(dir: &Path, env_compose_file: Option<&str>) -> Option<String> {
    if !dir.join(FILE).exists() {
        return None;
    }
    let base = env_compose_file
        .filter(|files| !files.is_empty())
        .unwrap_or("compose.yml");
    Some(format!("{base}:{FILE}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PREVIOUS: &str = "ghcr.io/madgrades/site-v2:sha-aaaa@sha256:bbbb";

    #[test]
    fn the_override_names_its_commit_and_image() {
        let text = render(
            "abc123",
            "ghcr.io/madgrades/site-v2:sha-cccc",
            PREVIOUS,
            "a\nb",
        );
        assert_eq!(bad_of(&text), Some("ghcr.io/madgrades/site-v2:sha-cccc"));
        assert!(text.ends_with(&format!("services:\n  site:\n    image: {PREVIOUS}\n")));
        assert!(text.contains("(a b)"));
    }

    #[test]
    fn only_image_references_go_in() {
        assert!(check_image(PREVIOUS).is_ok());
        assert!(check_image("").is_err());
        assert!(check_image("x\nservices: {}").is_err());
    }

    #[test]
    fn clears_the_override_once_main_pins_another_image() {
        let dir = std::env::temp_dir().join(format!("rollback-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        write(&dir, &render("old", "bad", PREVIOUS, "why")).unwrap();
        assert_eq!(
            compose_file(&dir, Some("compose.yml:compose.production.yml")).as_deref(),
            Some("compose.yml:compose.production.yml:compose.rollback.yml")
        );
        assert!(active(&dir));
        clear_unless_pinned(&dir, "bad").unwrap();
        assert!(active(&dir));
        clear_unless_pinned(&dir, "fixed").unwrap();
        assert!(!active(&dir));
        assert_eq!(compose_file(&dir, None), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
