//! Keeps the app up to date from its published GitHub releases, through `gh`.

use crate::tools::{command, run};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const REPO: &str = "gbrohammer/notifier";
/// Only files built by this workflow are installed.
const WORKFLOW: &str = "gbrohammer/notifier/.github/workflows/release.yml";
/// Files of an update, next to the program so that they can be moved into place.
const FOLDER: &str = ".notifier-update";

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
struct Asset {
    name: String,
}

impl Release {
    pub fn version(&self) -> &str {
        self.tag_name.trim_start_matches('v')
    }
}

/// What an update replaces: the AppImage, the .exe or the .app, with the name of its release
/// file. None for a program built from source.
fn target() -> Option<(PathBuf, &'static str)> {
    let exe = std::env::current_exe().ok()?;
    if cfg!(windows) {
        return Some((exe, "Notifier-windows-x86_64.exe"));
    }
    if cfg!(target_os = "macos") {
        let app = exe.ancestors().nth(3)?;
        return app.extension().is_some_and(|e| e == "app").then(|| (app.into(), "Notifier-macos-universal.zip"));
    }
    std::env::var_os("APPIMAGE").map(|p| (p.into(), "Notifier-linux-x86_64.AppImage"))
}

/// Can this copy replace itself?
pub fn supported() -> bool {
    target().is_some()
}

fn number(version: &str) -> Option<[u32; 3]> {
    let mut parts = version.trim_start_matches('v').split('.').map(|p| p.parse().ok());
    let out = [parts.next()??, parts.next()??, parts.next()??];
    parts.next().is_none().then_some(out)
}

/// Is this a published release for this system that is newer than `current`?
fn wanted(r: &Release, current: &str, file: &str) -> bool {
    !r.draft && !r.prerelease && r.assets.iter().any(|a| a.name == file) && number(&r.tag_name) > number(current)
}

/// The newest published release, if it is newer than this program.
pub fn find(gh: &str) -> Result<Option<Release>> {
    let (_, file) = target().context("this copy was built from source; update it the same way")?;
    let mut c = command(gh);
    // "latest" leaves out drafts and pre-releases.
    c.args(["api", "--hostname", "github.com", &format!("repos/{REPO}/releases/latest")]);
    let out = run(c, None, Duration::from_secs(60))?;
    ensure!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr).trim());
    let release: Release = serde_json::from_slice(&out.stdout).context("unexpected answer from GitHub")?;
    Ok(wanted(&release, VERSION, file).then_some(release))
}

/// Download, verify and put in place. The running program is not affected until it restarts.
pub fn install(gh: &str, release: &Release) -> Result<()> {
    let (old, file) = target().context("this copy cannot replace itself")?;
    let folder = old.parent().context("no folder")?.join(FOLDER);
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).with_context(|| {
        format!("cannot write to {}; move Notifier to a folder of your own, such as Applications", folder.display())
    })?;
    let result = fetch(gh, release, &folder, file).and_then(|new| swap(&old, &new, &folder));
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&folder);
    }
    result
}

fn fetch(gh: &str, release: &Release, folder: &Path, file: &str) -> Result<PathBuf> {
    let path = folder.join(file);
    let ok = |c| -> Result<()> {
        let out = run(c, None, Duration::from_secs(600))?;
        ensure!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr).trim());
        Ok(())
    };
    let mut c = command(gh);
    c.args(["release", "download", &release.tag_name, "-R", &format!("github.com/{REPO}"), "-p", file, "-O"]).arg(&path);
    ok(c).context("downloading the update")?;
    // GitHub signs a statement of which workflow built the file, and from which tag.
    let mut c = command(gh);
    c.args(["attestation", "verify"]).arg(&path);
    c.args(["--hostname", "github.com", "-R", REPO, "--signer-workflow", WORKFLOW, "--deny-self-hosted-runners"]);
    c.args(["--source-ref", &format!("refs/tags/{}", release.tag_name)]);
    ok(c).context("the update could not be verified and was not installed")?;

    let (new, program) = if cfg!(target_os = "macos") {
        let mut c = command("ditto");
        c.args(["-x", "-k"]).arg(&path).arg(folder);
        ok(c).context("unpacking the update")?;
        let app = folder.join("Notifier.app");
        (app.clone(), app.join("Contents/MacOS/notifier"))
    } else {
        (path.clone(), path)
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))?;
    }
    // A program that does not even start here must not replace one that works.
    let mut c = command(program.to_str().context("the path is not valid text")?);
    c.arg("--version").env_remove("APPIMAGE").env_remove("APPDIR");
    let out = run(c, None, Duration::from_secs(60)).context("trying the update")?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() || text.split_whitespace().last() != Some(release.version()) {
        bail!("the update does not start on this computer: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(new)
}

/// A running program cannot be overwritten on Windows, but it can be moved.
fn swap(old: &Path, new: &Path, folder: &Path) -> Result<()> {
    let aside = folder.join("previous");
    std::fs::rename(old, &aside).context("replacing the program")?;
    if let Err(e) = std::fs::rename(new, old) {
        std::fs::rename(&aside, old).context("putting the previous version back")?;
        return Err(e).context("replacing the program");
    }
    Ok(())
}

/// Remove what an earlier update left behind.
pub fn clean() {
    if let Some(folder) = target().and_then(|(p, _)| Some(p.parent()?.join(FOLDER))) {
        let _ = std::fs::remove_dir_all(folder);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_only_newer_published_releases() {
        let release = |tag: &str, extra: &str| -> Release {
            serde_json::from_str(&format!(r#"{{"tag_name":"{tag}","assets":[{{"name":"x"}}]{extra}}}"#)).unwrap()
        };
        assert!(wanted(&release("v0.10.0", ""), "0.9.1", "x"));
        assert!(!wanted(&release("v0.9.1", ""), "0.9.1", "x"));
        assert!(!wanted(&release("v0.9.0", ""), "0.9.1", "x"));
        assert!(!wanted(&release("v1.0.0", ""), "0.9.1", "other"));
        assert!(!wanted(&release("v1.0.0", r#","draft":true"#), "0.9.1", "x"));
        assert!(!wanted(&release("v1.0.0", r#","prerelease":true"#), "0.9.1", "x"));
        assert!(!wanted(&release("v1.0.0-rc1", ""), "0.9.1", "x"));
        assert!(!wanted(&release("nightly", ""), "0.9.1", "x"));
    }

    #[test]
    fn swap_keeps_the_previous_version_aside() {
        let dir = std::env::temp_dir().join(format!("notifier-swap-{}", std::process::id()));
        let folder = dir.join(FOLDER);
        std::fs::create_dir_all(&folder).unwrap();
        let (old, new) = (dir.join("app"), folder.join("app"));
        std::fs::write(&old, "1").unwrap();
        assert!(swap(&old, &new, &folder).is_err());
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "1");
        std::fs::write(&new, "2").unwrap();
        swap(&old, &new, &folder).unwrap();
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "2");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
