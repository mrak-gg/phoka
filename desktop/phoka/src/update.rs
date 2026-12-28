//! Looks for newer releases on GitHub. On Windows one click installs them, elsewhere the UI links to the page.

use crate::adb::command;
use crate::engine::Engine;
use serde::Deserialize;
use std::time::Duration;

const LATEST: &str = "https://api.github.com/repos/mrak-gg/phoka/releases/latest";
const DOWNLOADS: &str = "https://github.com/mrak-gg/phoka/releases/download/";
#[cfg(not(windows))]
pub const PAGE: &str = "https://github.com/mrak-gg/phoka/releases/latest";

#[derive(Clone, PartialEq, Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Update {
    pub version: String,
    url: String,
    sha256: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
}

/// Runs for as long as the app does.
pub fn watch(engine: &Engine) {
    loop {
        let hours = match check() {
            Ok(update) => {
                engine.state().update = update;
                engine.repaint();
                24
            }
            Err(e) => {
                // Usual right after signing in, when the network is not up yet.
                eprintln!("update check: {e}");
                1
            }
        };
        std::thread::sleep(Duration::from_secs(hours * 3600));
    }
}

fn check() -> Result<Option<Update>, String> {
    newer(&curl(&["--max-time", "30", "--retry", "5", "--retry-all-errors", LATEST])?, env!("CARGO_PKG_VERSION"))
}

fn numbers(version: &str) -> Option<Vec<u32>> {
    version.split('.').map(|n| n.parse().ok()).collect()
}

/// The release if it is newer than `current` and its installer can be checked.
fn newer(release: &[u8], current: &str) -> Result<Option<Update>, String> {
    let release: Release = serde_json::from_slice(release).map_err(|e| e.to_string())?;
    let version = release.tag_name.trim_start_matches('v');
    if numbers(version).is_none_or(|v| Some(v) <= numbers(current)) {
        return Ok(None);
    }
    let name = format!("Phoka-Setup-{version}.exe");
    Ok(release.assets.into_iter().find(|a| a.name == name && a.browser_download_url.starts_with(DOWNLOADS)).and_then(|a| {
        let sha256 = a.digest?.strip_prefix("sha256:")?.to_owned();
        Some(Update { version: version.into(), url: a.browser_download_url, sha256 })
    }))
}

/// Comes with Windows 11, which saves a whole HTTPS library.
fn curl(args: &[&str]) -> Result<Vec<u8>, String> {
    #[cfg(windows)]
    let program = std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("Windows folder not found")?).join(r"System32\curl.exe");
    #[cfg(not(windows))]
    let program = "curl";
    let out = command(program).args(["-fsSL", "--proto", "=https", "--connect-timeout", "20"]).args(args).output().map_err(|e| format!("curl: {e}"))?;
    if out.status.success() { Ok(out.stdout) } else { Err(String::from_utf8_lossy(&out.stderr).trim().into()) }
}

#[cfg(any(windows, test))]
fn download(update: &Update) -> Result<std::path::PathBuf, String> {
    let path = std::env::temp_dir().join("Phoka-Setup.exe");
    curl(&["--max-time", "900", "-o", &path.to_string_lossy(), &update.url]).map_err(|e| format!("Could not download the update: {e}"))?;
    let data = std::fs::read(&path).map_err(|e| e.to_string())?;
    let sha256: String = ring::digest::digest(&ring::digest::SHA256, &data).as_ref().iter().map(|b| format!("{b:02x}")).collect();
    if sha256 != update.sha256 {
        let _ = std::fs::remove_file(&path);
        return Err("The downloaded update is damaged. Try again later.".into());
    }
    Ok(path)
}

/// The installer closes this copy, and starts the new one when it is done.
#[cfg(windows)]
pub fn install(update: &Update) -> Result<(), String> {
    crate::windows_app::run_as_admin(&download(update)?, "/S /relaunch")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, file: &str, url: &str, digest: &str) -> Vec<u8> {
        format!(r#"{{"tag_name":"{tag}","assets":[{{"name":"Phoka.apk","browser_download_url":"x","digest":null}},{{"name":"{file}","browser_download_url":"{url}","digest":{digest}}}]}}"#).into()
    }

    #[test]
    fn offers_only_newer_releases_it_can_check() {
        let url = format!("{DOWNLOADS}v0.10.0/Phoka-Setup-0.10.0.exe");
        let good = release("v0.10.0", "Phoka-Setup-0.10.0.exe", &url, r#""sha256:ab""#);
        assert_eq!(newer(&good, "0.9.1"), Ok(Some(Update { version: "0.10.0".into(), url: url.clone(), sha256: "ab".into() })));
        for current in ["0.10.0", "0.10.1", "1.0.0"] {
            assert_eq!(newer(&good, current), Ok(None));
        }
        for bad in [
            release("v0.10.0", "Phoka-Setup-0.10.0.exe", &url, "null"),
            release("v0.10.0", "Phoka-Setup-0.10.0.exe", "https://example.com/Phoka-Setup-0.10.0.exe", r#""sha256:ab""#),
            release("v0.10.0", "other.exe", &url, r#""sha256:ab""#),
            release("nightly", "Phoka-Setup-nightly.exe", &url, r#""sha256:ab""#),
        ] {
            assert_eq!(newer(&bad, "0.9.1"), Ok(None));
        }
        assert!(newer(b"<html>", "0.9.1").is_err());
    }

    /// The real latest release, as an old version would see it.
    #[test]
    #[ignore = "needs the internet"]
    fn downloads_the_latest_release() {
        let mut update = newer(&curl(&[LATEST]).unwrap(), "0.0.1").unwrap().unwrap();
        let path = download(&update).unwrap();
        assert!(std::fs::read(&path).unwrap().starts_with(b"MZ"));
        update.sha256 = "00".into();
        assert!(download(&update).is_err() && !path.exists());
    }
}
