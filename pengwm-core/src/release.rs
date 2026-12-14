//! Check GitHub for a newer PengWM release using system `curl`.
//! Only a strictly newer numeric core counts (prerelease/build suffixes are ignored).

use std::process::Command;

use serde::Deserialize;

const RELEASES_URL: &str = "https://api.github.com/repos/Penqguin/PengWM/releases/latest";

/// The answer to "is there a newer release than `current`?"
#[derive(Debug, PartialEq)]
pub enum UpdateCheck {
    /// A strictly newer release exists; `latest` names its tag.
    UpdateAvailable { latest: String },
    /// The newest published release is not newer than this build.
    UpToDate { latest: String },
    /// The check itself failed (network, HTTP, parse). `reason` explains
    /// why; callers treat this as "no update", possibly loudly.
    Failed { reason: String },
}

/// Ask GitHub for the latest release and compare it against `current`.
pub fn check(current: &str) -> UpdateCheck {
    check_with_curl(current, Command::new("/usr/bin/curl"))
}

/// Allow the daemon to apply its child environment policy to the update check.
pub fn check_with_curl(current: &str, curl: Command) -> UpdateCheck {
    let body = match fetch(curl) {
        Ok(body) => body,
        Err(reason) => return UpdateCheck::Failed { reason },
    };
    match parse_tag(&body) {
        Some(tag) => {
            if is_newer(&tag, current) {
                UpdateCheck::UpdateAvailable { latest: tag }
            } else {
                UpdateCheck::UpToDate { latest: tag }
            }
        }
        None => UpdateCheck::Failed {
            reason: format!("could not parse a release tag from {RELEASES_URL}"),
        },
    }
}

/// Fetch the latest-release JSON via the system curl.
fn fetch(mut curl: Command) -> Result<String, String> {
    let output = curl
        .args([
            "-fsSL",
            "--max-time",
            "30",
            "-H",
            "Accept: application/vnd.github+json",
        ])
        .arg(RELEASES_URL)
        .output()
        .map_err(|e| format!("curl failed to start: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "curl exited {} ({})",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|e| format!("non-UTF-8 response: {e}"))
}

fn parse_tag(body: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct ReleaseTag {
        tag_name: Option<String>,
    }
    serde_json::from_str::<ReleaseTag>(body)
        .ok()?
        .tag_name
        .filter(|tag| !tag.is_empty())
}

fn numeric_core(tag: &str) -> Option<Vec<u64>> {
    let trimmed = tag.trim();
    let tag = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let core = tag.split(['-', '+']).next().unwrap_or(tag);
    let parts: Vec<u64> = core
        .split('.')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    (!parts.is_empty()).then_some(parts)
}

fn is_newer(latest: &str, current: &str) -> bool {
    match (numeric_core(latest), numeric_core(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

#[cfg(test)]
#[path = "tests/release.rs"]
mod tests;
