use std::fs;
use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use crossbeam_channel::Sender;
use log::{info, warn};
use serde::Deserialize;
use winit::event_loop::EventLoopProxy;

use crate::protocol::UiEvent;

const LATEST_RELEASE_API: &str =
    "https://api.github.com/repos/DevilunaMoon/Screen-Mirror/releases/latest";
const USER_AGENT: &str = "ScreenMirror-Updater";
const WINDOWS_ASSET_NAME: &str = "screen-mirror.exe";

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

/// Removes any leftover `*.old` binary created by a previous self-update.
pub fn cleanup_old_binary() {
    if let Ok(exe_path) = std::env::current_exe() {
        let old_path = append_ext(&exe_path, "old");
        if old_path.exists() {
            match fs::remove_file(&old_path) {
                Ok(()) => info!("Cleaned up previous binary: {}", old_path.display()),
                Err(e) => warn!("Could not remove old binary {}: {}", old_path.display(), e),
            }
        }
    }
}

fn append_ext(path: &std::path::Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".");
    os.push(suffix);
    PathBuf::from(os)
}

/// Compares `remote_tag` (e.g. "v1.0.5") against `local_ver` (e.g. "1.0.0").
/// Returns true iff remote is strictly newer.
pub fn is_newer_version(remote_tag: &str, local_ver: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.trim()
            .trim_start_matches('v')
            .trim_start_matches('V')
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect()
    };
    let r = parse(remote_tag);
    let l = parse(local_ver);
    let max_len = r.len().max(l.len());
    for i in 0..max_len {
        let rv = *r.get(i).unwrap_or(&0);
        let lv = *l.get(i).unwrap_or(&0);
        if rv != lv {
            return rv > lv;
        }
    }
    false
}

/// Spawns a non-blocking startup check against GitHub Releases.
pub fn spawn_update_checker(ui_tx: Sender<UiEvent>, render_wakeup: EventLoopProxy<()>) {
    std::thread::Builder::new()
        .name("update-checker".into())
        .spawn(move || {
            let current_ver = env!("CARGO_PKG_VERSION");
            let agent = ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(6))
                .timeout_read(Duration::from_secs(10))
                .build();

            let resp = match agent
                .get(LATEST_RELEASE_API)
                .set("User-Agent", USER_AGENT)
                .set("Accept", "application/vnd.github+json")
                .call()
            {
                Ok(r) => r,
                Err(e) => {
                    info!("Update check skipped ({})", e);
                    return;
                }
            };

            let release: GithubRelease = match resp.into_json() {
                Ok(r) => r,
                Err(e) => {
                    warn!("Failed to parse GitHub release JSON: {}", e);
                    return;
                }
            };

            if !is_newer_version(&release.tag_name, current_ver) {
                info!(
                    "Screen Mirror v{} is up to date (latest: {})",
                    current_ver, release.tag_name
                );
                return;
            }

            let asset = match release
                .assets
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(WINDOWS_ASSET_NAME))
            {
                Some(a) => a,
                None => {
                    warn!(
                        "Release {} does not contain {}",
                        release.tag_name, WINDOWS_ASSET_NAME
                    );
                    return;
                }
            };

            let display_ver = if release.tag_name.starts_with('v') {
                release.tag_name.clone()
            } else {
                format!("v{}", release.tag_name)
            };

            println!("============================================================");
            println!("  UPDATE AVAILABLE: {} (current: v{})", display_ver, current_ver);
            println!("  Press 'U' in the Screen Mirror window to update now!");
            println!("============================================================");

            let _ = ui_tx.send(UiEvent::UpdateAvailable {
                version: display_ver,
                download_url: asset.browser_download_url.clone(),
            });
            let _ = render_wakeup.send_event(());
        })
        .ok();
}

/// Downloads the new `screen-mirror.exe`, atomically swaps it in place of the running
/// binary, spawns the updated executable, and instructs the current process to exit.
pub fn spawn_self_update(
    version: String,
    download_url: String,
    ui_tx: Sender<UiEvent>,
    render_wakeup: EventLoopProxy<()>,
) {
    std::thread::Builder::new()
        .name("self-updater".into())
        .spawn(move || {
            let notify = |msg: String| {
                info!("{}", msg);
                let _ = ui_tx.send(UiEvent::UpdateStatus(msg));
                let _ = render_wakeup.send_event(());
            };

            notify(format!("Downloading {}...", version));

            let current_exe = match std::env::current_exe() {
                Ok(p) => p,
                Err(e) => {
                    notify(format!("Update failed: {}", e));
                    return;
                }
            };

            let new_exe = append_ext(&current_exe, "new");
            let old_exe = append_ext(&current_exe, "old");

            let agent = ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(10))
                .timeout_read(Duration::from_secs(120))
                .build();

            let resp = match agent
                .get(&download_url)
                .set("User-Agent", USER_AGENT)
                .call()
            {
                Ok(r) => r,
                Err(e) => {
                    notify(format!("Download failed: {}", e));
                    return;
                }
            };

            let mut reader = resp.into_reader();
            let mut out_file = match fs::File::create(&new_exe) {
                Ok(f) => f,
                Err(e) => {
                    notify(format!("Cannot write {}: {}", new_exe.display(), e));
                    return;
                }
            };

            if let Err(e) = io::copy(&mut reader, &mut out_file) {
                let _ = fs::remove_file(&new_exe);
                notify(format!("Download interrupted: {}", e));
                return;
            }
            drop(out_file);

            notify(format!("Installing {}...", version));

            if old_exe.exists() {
                let _ = fs::remove_file(&old_exe);
            }

            // Windows allows renaming a currently executing .exe
            if let Err(e) = fs::rename(&current_exe, &old_exe) {
                let _ = fs::remove_file(&new_exe);
                notify(format!("Failed to swap current binary: {}", e));
                return;
            }

            if let Err(e) = fs::rename(&new_exe, &current_exe) {
                // Rollback if rename fails
                let _ = fs::rename(&old_exe, &current_exe);
                notify(format!("Failed to install new binary: {}", e));
                return;
            }

            info!("Launching updated binary: {}", current_exe.display());
            if let Err(e) = Command::new(&current_exe).spawn() {
                notify(format!("Updated, but failed to restart: {}", e));
                return;
            }

            let _ = ui_tx.send(UiEvent::UpdateReadyToExit);
            let _ = render_wakeup.send_event(());
        })
        .ok();
}

