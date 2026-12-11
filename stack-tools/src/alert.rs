//! Tells the owner a deploy failed, beyond the deployer's log: a POST of
//! the message to MADGRADES_ALERT_URL, such as an ntfy.sh topic, when set.
//! Messages name variables and services, never secret values.

use std::process::Command;

/// Sends `message`, or only logs that it couldn't: an alert that fails must
/// not hide the failure it reports, which is logged anyway.
pub fn send(url: Option<&str>, message: &str) {
    let Some(url) = url.filter(|url| !url.is_empty()) else {
        return;
    };
    let status = Command::new("curl")
        .args(["-fsS", "-m", "10", "-H", "Title: Madgrades deploy failed"])
        .args(["--data-binary", message, url])
        .status();
    match status {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("error: could not send the alert: curl {status}"),
        Err(error) => eprintln!("error: could not send the alert: {error}"),
    }
}
