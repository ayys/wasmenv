use chrono::DateTime;
use directories::BaseDirs;
use dirs::{cache_dir, config_dir, data_dir};

use anyhow::Context;
use flate2::read::GzDecoder;
use is_executable::IsExecutable;
use semver_eq::{Op, Version, VersionReq};
use serde::{Deserialize, Serialize};
use std::fs::{create_dir_all, File};
use std::io::{copy, Write};
use which::which;

use std::{env, fs};

use std::path::{Path, PathBuf};
use std::{
    env::consts::{ARCH, OS},
    process::Command,
};
use tar::Archive;

use std::time::Duration;

use indicatif::{ProgressBar, ProgressStyle};

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ReleaseAsset {
    pub name: String,
    pub browser_download_url: String,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct Release {
    pub tag_name: String,
    pub prerelease: bool,
    pub published_at: String,
    pub assets: Vec<ReleaseAsset>,
}

impl Release {
    pub fn version(&self) -> Version {
        let tag_name = self.tag_name.trim_start_matches('v');
        Version::parse(tag_name).unwrap()
    }

    pub fn download_url(&self) -> Option<&str> {
        let filename = get_filename_for_system_architecture(OS, ARCH);
        self.assets
            .iter()
            .find(|asset| asset.name == filename)
            .map(|asset| &asset.browser_download_url)
            .map(|x| x.as_str())
    }

    pub fn published_time(&self) -> String {
        let date_time = DateTime::parse_from_rfc3339(&self.published_at).unwrap();
        date_time.format("%B %e %Y %r").to_string()
    }

    pub fn tags(&self) -> Vec<&str> {
        let mut tags: Vec<&str> = Vec::new();
        if self.prerelease {
            tags.push("prerelease");
        }
        if let Some(system_wasmer_version) = find_system_wasmer() {
            if system_wasmer_version == self.version() {
                tags.push("system")
            }
        }
        tags
    }
}

/// Fetches the list of releases from the Wasmer GitHub repository and returns them as a vector
/// of `Release` objects.
///
/// # Examples
///
/// ```
/// use wasmenv::Release;
///
/// let releases = wasmenv::list_releases().unwrap();
/// for release in releases {
///     println!("{} ({})", release.tag_name, release.published_time());
/// }
/// ```
pub fn list_releases() -> Result<Vec<Release>, reqwest::Error> {
    let url = "https://api.github.com/repos/wasmerio/wasmer/releases";
    let client = reqwest::blocking::Client::new();
    let response = client.get(url).header("User-Agent", "wasmenv").send()?;
    response.json()
}

pub fn list_releases_interactively() -> Result<Vec<Release>, reqwest::Error> {
    let progress_bar = create_progress_bar(String::from("Fetching wasmer releases..."));
    let releases = list_releases().expect("A list of wasmer releases from github.");
    progress_bar.finish_and_clear();
    Ok(releases)
}

pub fn get_filename_for_system_architecture(target_os: &str, target_arch: &str) -> String {
    let filename = match (target_os, target_arch) {
        ("linux", "x86_64") => "wasmer-linux-amd64.tar.gz",
        ("linux", "aarch64") => "wasmer-linux-aarch64.tar.gz",
        ("linux", "mips64") => "wasmer-linux-mips64.tar.gz",
        ("linux", "riscv64") => "wasmer-linux-riscv64.tar.gz",
        ("macos", "x86_64") => "wasmer-darwin-amd64.tar.gz",
        ("macos", "aarch64") => "wasmer-darwin-arm64.tar.gz",
        ("windows", "x86_64") => "wasmer-windows-amd64.tar.gz",
        ("windows", "gnu") => "wasmer-windows-gnu64.tar.gz",
        ("windows", _) => "wasmer-windows.exe",
        _ => panic!("Unsupported architecture: {}-{}", target_os, target_arch),
    };
    filename.to_string()
}

fn version_from_version_string(version_string: String) -> anyhow::Result<Version> {
    match version_string
        .trim()
        .trim_start_matches("wasmer ")
        .parse::<Version>()
    {
        Ok(version) => Ok(version),
        Err(_) => Err(anyhow::anyhow!(
            "Could not get wasmer version form the version string"
        )),
    }
}

/// Searches for the system Wasmer binary and returns its version.
///
/// Returns `None` if Wasmer is not installed or the installed version is not compatible.
pub fn find_system_wasmer() -> Option<Version> {
    // Try to locate the Wasmer binary in the user's home directory.
    let wasmer_path = BaseDirs::new().map(|base_dirs| {
        let wasmer_path = base_dirs.home_dir().join(".wasmer/bin/wasmer");
        if wasmer_path.is_executable() {
            Some(wasmer_path)
        } else {
            None
        }
    })?;

    if let Some(wasmer_path) = wasmer_path {
        let output = Command::new(wasmer_path).arg("--version").output().ok()?;
        if output.status.success() {
            let version_str = String::from_utf8_lossy(&output.stdout).to_string();
            if let Ok(version) = version_from_version_string(version_str) {
                return Some(version);
            } else {
                return None;
            }
        }
    }
    None
}

/// Searches for the system Wasmer binary and returns its version.
///
/// Returns `None` if Wasmer is not installed or the installed version is not compatible.
pub fn find_current_wasmer() -> Option<Version> {
    let output = Command::new("wasmer").arg("--version").output().ok()?;
    if output.status.success() {
        let version_str = String::from_utf8_lossy(&output.stdout).to_string();
        if let Ok(version) = version_from_version_string(version_str) {
            return Some(version);
        }
    }
    None
}

/// Finds the location of current wasmer executable
pub fn find_current_wasmer_dir() -> anyhow::Result<PathBuf> {
    Ok(which("wasmer")?
        .parent()
        .expect("path to wasmer executable")
        .to_path_buf())
}

pub fn wasmenv_cache_dir() -> anyhow::Result<PathBuf> {
    Ok(cache_dir()
        .expect("Cache directory should be present")
        .join("wasmenv"))
}

pub fn wasmenv_data_dir() -> anyhow::Result<PathBuf> {
    Ok(data_dir()
        .expect("Cache directory should be present")
        .join("wasmenv"))
}

fn archive_path(cache_dir: &Path, version: &Version) -> PathBuf {
    let filename = get_filename_for_system_architecture(OS, ARCH);
    cache_dir.join(format!("{version}-{filename}"))
}

fn download_wasmer_to_cache(release: &Release) -> anyhow::Result<PathBuf> {
    let url = release
        .download_url()
        .expect("Download url for wasmer release");
    let filepath = archive_path(&wasmenv_cache_dir()?, &release.version());

    if filepath.is_file() {
        return Ok(filepath);
    }
    println!("downloading to {}", filepath.to_str().unwrap());

    create_dir_all(filepath.parent().unwrap())?;

    let client = reqwest::blocking::Client::new();
    let progress_bar = create_progress_bar(format!("Downloading wasmer {}...", release.version()));

    let mut response = &mut client.get(url).send()?;

    let mut tmp_file = File::create(&filepath)?;

    copy(&mut response, &mut tmp_file)?;
    progress_bar.finish_and_clear();

    Ok(filepath)
}

pub fn download_and_install_wasmer(
    release: &InstallSource,
    dest_dir: &PathBuf,
) -> anyhow::Result<()> {
    let filepath = match release {
        InstallSource::Cached { path, .. } => path.clone(),
        InstallSource::Remote(release) => download_wasmer_to_cache(release)?,
    };

    let progress_bar = create_progress_bar(format!("Installing wasmer {}...", release.version()));

    if !dest_dir.exists() {
        std::fs::create_dir_all(dest_dir).context(format!("Create {:?}", dest_dir))?;
    }
    let file = File::open(filepath)?;
    let decoder = GzDecoder::new(file);
    let mut archive = Archive::new(decoder);

    archive.unpack(dest_dir)?;
    progress_bar.finish_and_clear();

    Ok(())
}

fn create_progress_bar(message: String) -> ProgressBar {
    let progress_bar = ProgressBar::new_spinner();
    progress_bar.set_style(ProgressStyle::default_spinner().tick_strings(&[
        "(●     )",
        "( ●    )",
        "(  ●   )",
        "(   ●  )",
        "(    ● )",
        "(     ●)",
        "(    ● )",
        "(   ●  )",
        "(  ●   )",
        "( ●    )",
        "(●     )",
    ]));
    progress_bar.set_message(message);
    progress_bar.enable_steady_tick(Duration::from_millis(100));

    progress_bar
}

fn create_config_files(config_dir: &Path, wasmer_current_dir: &str) -> anyhow::Result<()> {
    let filepath = config_dir.join("wasmenv.sh");
    if !filepath.exists() {
        fs::create_dir_all(config_dir)?;
        let mut wasmenv_sh = File::create(filepath)?;
        let wasmenv_sh_contents = format!(
            "\
            # wasmer config\n\
            export WASMER_DIR=\"{}\"\n\
            export PATH=\"$WASMER_DIR/bin\":$PATH\n",
            wasmer_current_dir
        );
        wasmenv_sh.write_all(wasmenv_sh_contents.as_bytes())?;
    }
    let filepath = config_dir.join("wasmenv.fish");
    if !filepath.exists() {
        fs::create_dir_all(config_dir)?;
        let mut wasmenv_sh = File::create(filepath)?;
        let wasmenv_sh_contents = format!(
            "\
            # wasmer config for fish\n\
            set -x WASMER_DIR \"{}\"\n\
            set -x PATH $WASMER_DIR/bin $PATH\n",
            wasmer_current_dir
        );
        wasmenv_sh.write_all(wasmenv_sh_contents.as_bytes())?;
    }

    Ok(())
}

/// returns path to wasmenv config directory
pub fn wasmenv_config_dir() -> anyhow::Result<PathBuf> {
    let (config_dir, _) = setup_config_directory()?;
    Ok(config_dir)
}

fn setup_config_directory() -> anyhow::Result<(PathBuf, PathBuf)> {
    let config_dir = config_dir()
        .expect("Config directory should be present")
        .join("wasmenv");
    if !config_dir.exists() {
        fs::create_dir_all(&config_dir)?;
    }
    let data_dir = data_dir().expect("Data directory should be present");
    let wasmer_current_dir = data_dir.join("wasmenv/current");
    if !wasmer_current_dir.exists() {
        fs::create_dir_all(&wasmer_current_dir)?;
    }

    create_config_files(
        &config_dir,
        wasmer_current_dir
            .to_str()
            .expect("String containing wasmer current path"),
    )?;

    Ok((config_dir, wasmer_current_dir))
}

/// check if WASMENV_DIR exists, because that means wasmenv has been properly setup
pub fn verify_wasmenv_is_in_path() -> anyhow::Result<()> {
    match env::var("WASMENV_DIR") {
        Ok(_) => Ok(()),
        Err(_) => Err(anyhow::anyhow!(
            "Looks like you haven't initialized wasmenv.\n\
                run `wasmenv shell | source` to initialize it.\n"
        )),
    }
}

pub enum InstallSource {
    Cached { version: Version, path: PathBuf },
    Remote(Release),
}

impl InstallSource {
    pub fn version(&self) -> Version {
        match self {
            Self::Cached { version, .. } => version.clone(),
            Self::Remote(release) => release.version(),
        }
    }
}

fn exact_version(req: &VersionReq) -> Option<Version> {
    let [cmp] = req.comparators.as_slice() else {
        return None;
    };
    if cmp.op != Op::Exact {
        return None;
    }
    let mut version = Version::new(cmp.major, cmp.minor?, cmp.patch?);
    version.pre = cmp.pre.clone();
    Some(version)
}

pub fn release_to_install(
    version: &Option<VersionReq>,
    install_prerelease: bool,
) -> anyhow::Result<Option<InstallSource>> {
    resolve_release(
        version.as_ref(),
        install_prerelease,
        &wasmenv_cache_dir()?,
        list_releases_interactively,
    )
}

fn resolve_release(
    version: Option<&VersionReq>,
    install_prerelease: bool,
    cache_dir: &Path,
    fetch: impl FnOnce() -> Result<Vec<Release>, reqwest::Error>,
) -> anyhow::Result<Option<InstallSource>> {
    // Partial versions and ranges still need the release list to pick the latest match.
    if let Some(version) = version.and_then(exact_version) {
        let path = archive_path(cache_dir, &version);
        if (install_prerelease || version.pre.is_empty()) && path.is_file() {
            return Ok(Some(InstallSource::Cached { version, path }));
        }
    }

    let mut releases = fetch()?;
    if !install_prerelease {
        releases.retain(|rel| !rel.prerelease);
    }
    let release = if let Some(req) = version {
        releases.into_iter().find(|rel| req.matches(&rel.version()))
    } else {
        releases.first().cloned()
    };
    Ok(release.map(InstallSource::Remote))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    #[test]
    fn exact_release_uses_cached_archive_without_fetching() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let asset = get_filename_for_system_architecture(OS, ARCH);
        for (spec, expected, prerelease) in [
            ("4.3.2", "4.3.2", false),
            ("=4.3.2", "4.3.2", false),
            ("4.3.2-rc.1", "4.3.2-rc.1", true),
        ] {
            let archive = dir.path().join(format!("{expected}-{asset}"));
            File::create(&archive)?;
            let req = VersionReq::parse(spec)?;
            let source = resolve_release(Some(&req), prerelease, dir.path(), || {
                panic!("unexpected release lookup for {spec}")
            })?;
            let Some(InstallSource::Cached { version, path }) = source else {
                panic!("expected a cached archive for {spec}")
            };
            assert_eq!(version.to_string(), expected);
            assert_eq!(path, archive);
        }
        Ok(())
    }

    #[test]
    fn fetches_releases_for_misses_and_non_exact_requests() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        for version in ["4.3.2", "4.3.2-rc.1"] {
            File::create(archive_path(dir.path(), &Version::parse(version)?))?;
        }
        for spec in [
            None,
            Some("4.3"),
            Some("^4.3.2"),
            Some("*"),
            Some("4.3.3"),
            Some("4.3.2-rc.1"),
        ] {
            let req = spec.map(VersionReq::parse).transpose()?;
            let mut fetched = false;
            let source = resolve_release(req.as_ref(), false, dir.path(), || {
                fetched = true;
                Ok(vec![])
            })?;
            assert!(fetched, "expected release lookup for {spec:?}");
            assert!(source.is_none());
        }
        Ok(())
    }

    #[test]
    fn test_wasmenv_config_dir() -> anyhow::Result<()> {
        let result = wasmenv_config_dir()?;
        assert!(result.exists());
        assert!(result.ends_with("wasmenv"));
        Ok(())
    }

    #[test]
    fn test_list_releases() -> anyhow::Result<()> {
        let releases = list_releases()?;
        assert!(!releases.is_empty());
        Ok(())
    }

    #[test]
    fn test_verify_wasmenv_is_in_path() {
        // Test the case where WASMENV_DIR is set
        env::set_var("WASMENV_DIR", "/path/to/wasmenv");
        assert!(verify_wasmenv_is_in_path().is_ok());

        // Test the case where WASMENV_DIR is not set
        env::remove_var("WASMENV_DIR");
        let result = verify_wasmenv_is_in_path();
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err().to_string(),
            "Looks like you haven't initialized wasmenv.\n\
            run `wasmenv shell | source` to initialize it.\n"
        );
    }

    #[test]
    fn test_version_from_version_string() {
        // Test the case where the version string is valid
        let version_string = "wasmer 1.0.0".to_string();
        let version = version_from_version_string(version_string).unwrap();
        assert_eq!(version.to_string(), "1.0.0");

        // Test the case where the version string is invalid
        let version_string = "invalid version string".to_string();
        let result = version_from_version_string(version_string);
        assert!(result.is_err());
        assert_eq!(
            result.unwrap_err().to_string(),
            "Could not get wasmer version form the version string"
        );
    }
}
