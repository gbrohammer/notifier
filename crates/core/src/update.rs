//! Updates the app from its published GitHub releases. With a signed-in `gh` the origin of the
//! file is verified as well; without it, `curl` is enough.

use crate::tools::{command, run};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const REPO: &str = "gbrohammer/notifier";
/// Release file with the checksums of the others.
const SUMS: &str = "SHA256SUMS";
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

/// What changed in this version.
pub fn notes_page() -> String {
    format!("https://github.com/{REPO}/releases/tag/v{VERSION}")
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
    // "latest" leaves out drafts and pre-releases.
    let mut c = command(gh);
    c.args(["api", "--hostname", "github.com", &format!("repos/{REPO}/releases/latest")]).env("GH_PROMPT_DISABLED", "1");
    let release = match run(c, None, Duration::from_secs(60)) {
        Ok(out) if out.status.success() => serde_json::from_slice(&out.stdout).context("unexpected answer from GitHub")?,
        _ => latest_page(file)?,
    };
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

/// Is `gh` signed in, and new enough to check where a file was built?
fn can_verify(gh: &str) -> bool {
    let works = |args: &[&str]| {
        let mut c = command(gh);
        c.args(args).env("GH_PROMPT_DISABLED", "1");
        run(c, None, Duration::from_secs(30)).is_ok_and(|o| o.status.success())
    };
    works(&["attestation", "verify", "--help"]) && works(&["auth", "token", "--hostname", "github.com"])
}

/// Part of Windows and macOS, and of nearly every Linux.
fn curl(url: &str, seconds: u32) -> std::process::Command {
    let mut c = command("curl");
    c.args(["-fsS", "--proto", "=https", "--proto-redir", "=https", "--max-time", &seconds.to_string(), url]);
    c
}

fn checksum(data: &[u8]) -> String {
    use sha2::Digest;
    let hex: String = sha2::Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect();
    hex
}

/// Is this the checksum of the file in a list made by `sha256sum`?
fn listed(sums: &str, file: &str, sum: &str) -> bool {
    sums.lines().any(|l| l.split_once(' ').is_some_and(|(s, f)| s == sum && f.trim_start_matches([' ', '*']) == file))
}

/// The newest release according to the web page, which sends its visitors to
/// `…/releases/tag/v1.2.3`. GitHub's API would allow only a few questions an hour to a whole
/// office that is not signed in.
fn latest_page(file: &str) -> Result<Release> {
    let mut c = curl(&format!("https://github.com/{REPO}/releases/latest"), 60);
    c.arg("--head");
    let out = run(c, None, Duration::from_secs(60))?;
    ensure!(out.status.success(), "could not ask GitHub for new versions: {}", String::from_utf8_lossy(&out.stderr).trim());
    let tag_name = tag(&String::from_utf8_lossy(&out.stdout)).context("GitHub did not name a release")?;
    Ok(Release { tag_name, draft: false, prerelease: false, assets: vec![Asset { name: file.into() }] })
}

fn tag(headers: &str) -> Option<String> {
    let line = headers.lines().find(|l| l.to_ascii_lowercase().starts_with("location:"))?;
    let tag = line.trim().strip_prefix(line.split_once(' ')?.0)?.trim().strip_prefix(&format!("https://github.com/{REPO}/releases/tag/"))?;
    number(tag).map(|_| tag.to_string())
}

fn fetch(gh: &str, release: &Release, folder: &Path, file: &str) -> Result<PathBuf> {
    let path = folder.join(file);
    let ok = |c| -> Result<()> {
        let out = run(c, None, Duration::from_secs(600))?;
        ensure!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr).trim());
        Ok(())
    };
    if can_verify(gh) {
        let mut c = command(gh);
        c.args(["release", "download", &release.tag_name, "-R", &format!("github.com/{REPO}"), "-p", file, "-O"]).arg(&path);
        ok(c).context("downloading the update")?;
        // GitHub signs a statement of which workflow built the file, and from which tag.
        let mut c = command(gh);
        c.args(["attestation", "verify"]).arg(&path);
        c.args(["--hostname", "github.com", "-R", REPO, "--signer-workflow", WORKFLOW, "--deny-self-hosted-runners"]);
        c.args(["--source-ref", &format!("refs/tags/{}", release.tag_name)]);
        ok(c).context("the update could not be verified and was not installed")?;
    } else {
        let home = format!("https://github.com/{REPO}/releases/download/{}", release.tag_name);
        let mut c = curl(&format!("{home}/{file}"), 600);
        c.arg("-L").arg("-o").arg(&path);
        ok(c).context("downloading the update")?;
        let mut c = curl(&format!("{home}/{SUMS}"), 60);
        c.arg("-L");
        let sums = run(c, None, Duration::from_secs(60))?;
        ensure!(sums.status.success(), "the release has no list of checksums");
        let sum = checksum(&std::fs::read(&path)?);
        ensure!(listed(&String::from_utf8_lossy(&sums.stdout), file, &sum), "the update was damaged on the way and was not installed");
    }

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
    fn finds_a_release_without_the_api() {
        let page = |to: &str| format!("HTTP/2 302 \r\nserver: github.com\r\nlocation: {to}\r\n\r\n");
        assert_eq!(tag(&page("https://github.com/gbrohammer/notifier/releases/tag/v0.2.0")).as_deref(), Some("v0.2.0"));
        assert_eq!(tag(&page("https://github.com/gbrohammer/notifier/releases/tag/v1/../../x")), None);
        assert_eq!(tag(&page("https://example.com/v0.2.0")), None);
        assert_eq!(tag("HTTP/2 200\r\n"), None);
        assert!(listed("aa  other\nbb  N.exe\n", "N.exe", "bb"));
        assert!(!listed("aa  other\nbb  N.exe\n", "N.exe", "aa"));
    }

    #[test]
    fn checksums_look_like_those_of_github() {
        assert_eq!(checksum(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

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
