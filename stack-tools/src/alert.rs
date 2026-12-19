//! Tells the owner a deploy failed, or the deployer is stuck, beyond the
//! deployer's log: a POST of the message to MADGRADES_ALERT_URL, such as an
//! ntfy.sh topic, when set.
//! Messages name variables and services, never secret values.

use std::process::Command;

/// Sends `message`, or only logs that it couldn't: an alert that fails must
/// not hide the failure it reports, which is logged anyway.
pub fn send(url: Option<&str>, message: &str) {
    send_titled(url, FAILED, message);
}

/// The alerts' titles.
pub const FAILED: &str = "Madgrades deploy failed";
pub const STUCK: &str = "Madgrades deployer stuck";
pub const LOW_DISK: &str = "Madgrades deployer: disk nearly full";
pub const PRUNE_FAILED: &str = "Madgrades deployer: old images not removed";
pub const RECOVERED: &str = "Madgrades deployer recovered";
pub const ABUSER_BLOCKED: &str = "Madgrades: abusive client blocked for a day";
pub const ABUSER_NOT_BLOCKED: &str = "Madgrades: abusive client not blocked";
pub const ABUSER_PAST_BLOCK: &str = "Madgrades: blocked client still calling";
pub const ABUSERS_STUCK: &str = "Madgrades abuse detector failing";

/// Sends `message` under `title`, as [`send`] does.
pub fn send_titled(url: Option<&str>, title: &str, message: &str) {
    let Some(url) = url.filter(|url| !url.is_empty()) else {
        return;
    };
    let status = Command::new("curl")
        .args(["-fsS", "-m", "10", "-H", &format!("Title: {title}")])
        .args(["--data-binary", message, url])
        .status();
    match status {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("error: could not send the alert: curl {status}"),
        Err(error) => eprintln!("error: could not send the alert: {error}"),
    }
}
