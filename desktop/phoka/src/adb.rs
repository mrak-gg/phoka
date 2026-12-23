//! USB transport: finds adb, installs the phone app and forwards its socket.

use std::path::PathBuf;
use std::process::{Command, Stdio};

const APK: &[u8] = include_bytes!("../../../android/app/build/outputs/apk/release/app-release.apk");
/// Keep in step with versionCode in android/app/build.gradle.kts.
const APK_VERSION: u32 = 5;

pub enum Device {
    /// adb itself is missing.
    NoAdb,
    None,
    /// Plugged in, but the debugging prompt has not been accepted.
    Unauthorized,
    /// Phone app missing or a different version.
    NeedsApp(String),
    Ready(String),
}

fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // CREATE_NO_WINDOW
    c.stdin(Stdio::null());
    c
}

fn find() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "adb.exe" } else { "adb" };
    let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let mut dirs: Vec<PathBuf> = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.to_owned())).into_iter().collect();
    dirs.extend(var("PATH").iter().flat_map(|p| std::env::split_paths(p).collect::<Vec<_>>()));
    // winget's shim folder: only on PATH for programs started after the install.
    dirs.extend(var("LOCALAPPDATA").map(|p| p.join("Microsoft/WinGet/Links")));
    // Where winget puts it when it may not create shims.
    dirs.extend(var("LOCALAPPDATA").map(|p| p.join("Microsoft/WinGet/Packages/Google.PlatformTools_Microsoft.Winget.Source_8wekyb3d8bbwe/platform-tools")));
    dirs.extend(var("LOCALAPPDATA").map(|p| p.join("Android/Sdk/platform-tools")));
    dirs.extend(var("ANDROID_HOME").map(|p| p.join("platform-tools")));
    dirs.extend(var("HOME").map(|p| p.join("Android/Sdk/platform-tools")));
    dirs.into_iter().map(|d| d.join(exe)).find(|p| p.is_file())
}

fn adb(args: &[&str]) -> Result<String, String> {
    let path = find().ok_or("adb not found")?;
    let out = command(path).args(args).output().map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if out.status.success() {
        Ok(text)
    } else {
        Err(format!("{} {}", text, String::from_utf8_lossy(&out.stderr).trim()).trim().to_string())
    }
}

/// Serials (USB only) and their adb state.
fn parse_devices(list: &str) -> Vec<(&str, &str)> {
    list.lines()
        .skip_while(|l| !l.starts_with("List of devices"))
        .skip(1)
        .filter_map(|l| l.split_once('\t').map(|(a, b)| (a, b.trim())))
        .filter(|(serial, _)| !serial.contains(':') && !serial.starts_with("emulator-"))
        .collect()
}

pub fn detect() -> Device {
    if find().is_none() {
        return Device::NoAdb;
    }
    let Ok(list) = adb(&["devices"]) else { return Device::None };
    let devices = parse_devices(&list);
    if let Some((serial, _)) = devices.iter().find(|(_, state)| *state == "device") {
        let version = adb(&["-s", serial, "shell", "dumpsys package dev.phoka | grep -m1 versionCode="]).unwrap_or_default();
        let current = version.trim().starts_with(&format!("versionCode={APK_VERSION} "));
        return if current { Device::Ready(serial.to_string()) } else { Device::NeedsApp(serial.to_string()) };
    }
    if devices.iter().any(|(_, state)| *state == "unauthorized") { Device::Unauthorized } else { Device::None }
}

pub fn install_app(serial: &str) -> Result<(), String> {
    let path = std::env::temp_dir().join(format!("phoka-{}.apk", std::process::id()));
    std::fs::write(&path, APK).map_err(|e| e.to_string())?;
    // -g grants the camera permission, so the phone needs no tapping at all.
    let result = adb(&["-s", serial, "install", "-r", "-g", &path.to_string_lossy()]);
    let _ = std::fs::remove_file(&path);
    result.map(drop)
}

/// Local port that reaches the phone app.
pub fn forward(serial: &str) -> Result<u16, String> {
    // Reuse an existing forward: adb would otherwise collect a new one per reconnect.
    let existing = adb(&["forward", "--list"])?;
    let port = existing.lines().find_map(|l| match l.split_whitespace().collect::<Vec<_>>()[..] {
        [s, local, "localabstract:dev.phoka"] if s == serial => local.strip_prefix("tcp:")?.parse().ok(),
        _ => None,
    });
    match port {
        Some(p) => Ok(p),
        None => adb(&["-s", serial, "forward", "tcp:0", "localabstract:dev.phoka"])?.parse().map_err(|_| "adb forward failed".into()),
    }
}

pub fn launch_app(serial: &str) -> Result<(), String> {
    adb(&["-s", serial, "shell", "am", "start", "-n", "dev.phoka/.MainActivity"]).map(drop)
}

/// Google's own adb package, through the package manager built into Windows 11.
#[cfg(windows)]
pub fn install_adb() -> Result<(), String> {
    let args = ["install", "--exact", "--id", "Google.PlatformTools", "--accept-package-agreements", "--accept-source-agreements"];
    let out = command("winget").args(args).output().map_err(|e| format!("winget: {e}"))?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stdout).lines().last().unwrap_or("winget failed").into()) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions_match() {
        let gradle = include_str!("../../../android/app/build.gradle.kts");
        assert!(gradle.contains(&format!("versionCode = {}\n", super::APK_VERSION)));
        let (rc, version) = (include_str!("../phoka.rc"), env!("CARGO_PKG_VERSION"));
        assert!(rc.contains(&format!("\"FileVersion\", \"{version}\"")));
        assert!(rc.contains(&format!("FILEVERSION {},0\n", version.replace('.', ","))));
    }

    #[test]
    fn parses_device_list() {
        let list = "* daemon started successfully\nList of devices attached\nABC123\tdevice\n192.168.1.5:5555\tdevice\nXYZ\tunauthorized\n";
        assert_eq!(super::parse_devices(list), [("ABC123", "device"), ("XYZ", "unauthorized")]);
    }
}
