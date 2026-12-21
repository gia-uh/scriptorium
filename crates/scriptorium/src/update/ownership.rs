use std::{
    collections::HashSet,
    env,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    process::Command,
};

use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{EXECUTABLE, REPOSITORY, Result, TARGET, metadata};

pub(super) const RECEIPT: &str = "scriptorium.install.json";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Receipt {
    pub(super) schema: u32,
    pub(super) repo: String,
    pub(super) channel: String,
    pub(super) version: String,
    pub(super) target: String,
    pub(super) path: PathBuf,
    pub(super) sha256: String,
}

impl Receipt {
    pub(super) fn check(&self, image: &Path) -> Result<()> {
        self.version.parse::<Version>()?;
        let expected_channel = if cfg!(windows) { "powershell" } else { "shell" };
        if self.schema != 1
            || self.repo != REPOSITORY
            || self.channel != expected_channel
            || self.target != TARGET
            || self.path != image
            || !metadata::digest(&self.sha256)
        {
            return Err("The installation receipt does not identify this installation.".into());
        }
        Ok(())
    }
}

pub(super) fn hash(path: &Path) -> Result<String> {
    let mut digest = Sha256::new();
    let mut file = File::open(path)?;
    std::io::copy(&mut file, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

pub(super) fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err("An installation record exceeds its maximum size.".into());
    }
    Ok(bytes)
}

pub(super) enum Manager {
    Brew,
    Cargo,
}

impl Manager {
    pub(super) fn advice(&self) -> &'static str {
        match self {
            Self::Brew => "Homebrew owns this executable. Run brew upgrade scriptorium.",
            Self::Cargo => {
                "Cargo owns this executable. Run cargo install --locked --path crates/scriptorium from the repository root (use the same root if customized)."
            }
        }
    }
}

fn on_path(name: &str) -> Option<PathBuf> {
    env::var_os("PATH").and_then(|path| {
        env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
    })
}

pub(super) fn manager(image: &Path) -> Result<Option<Manager>> {
    let claims = brew_owner(image)
        .and_then(|brew| cargo_owner(image).map(|cargo| (brew, cargo)))
        .map_err(|error| {
            format!("Package ownership is unknown: {error} Replace it manually with an independently verified archive.")
        })?;
    match claims {
        (true, false) => Ok(Some(Manager::Brew)),
        (false, true) => Ok(Some(Manager::Cargo)),
        (false, false) => Ok(None),
        (true, true) => Err("More than one package manager claims this executable. Replace it manually with an independently verified archive.".into()),
    }
}

fn cargo_owner(image: &Path) -> Result<bool> {
    let home = env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let configured = env::var_os("CARGO_INSTALL_ROOT")
        .or_else(|| env::var_os("CARGO_HOME"))
        .map(PathBuf::from);
    let default = home.map(|path| PathBuf::from(path).join(".cargo"));
    let cargo = on_path(if cfg!(windows) { "cargo.exe" } else { "cargo" });
    let mut roots = HashSet::new();
    roots.extend(configured);
    roots.extend(default);
    let tool_root = cargo.as_deref().and_then(Path::parent).and_then(|bin| {
        if bin.file_name().is_some_and(|name| name == "bin") {
            bin.parent()
        } else {
            None
        }
    });
    roots.extend(tool_root.map(Path::to_owned));
    if let Some(bin) = image.parent()
        && bin.file_name().is_some_and(|name| name == "bin")
        && let Some(root) = bin.parent()
        && (record(&root.join(".crates2.json"))?.is_some()
            || record(&root.join(".crates.toml"))?.is_some())
    {
        roots.insert(root.to_owned());
    }
    let mut matches = false;
    for root in roots {
        let modern = record(&root.join(".crates2.json"))?
            .map(|bytes| serde_json::from_slice::<CargoInventory>(&bytes))
            .transpose()?;
        let legacy = record(&root.join(".crates.toml"))?
            .map(|bytes| -> Result<_> {
                Ok(toml::from_str::<LegacyInventory>(std::str::from_utf8(
                    &bytes,
                )?)?)
            })
            .transpose()?;
        let bin_matches = root
            .join("bin")
            .join(EXECUTABLE)
            .canonicalize()
            .ok()
            .as_deref()
            == Some(image);
        if !bin_matches {
            continue;
        }
        let modern_match = modern.as_ref().map(|inventory| {
            inventory
                .installs
                .iter()
                .any(|(package, install)| cargo_claim(package, &install.bins))
        });
        let legacy_match = legacy.as_ref().map(|inventory| {
            inventory
                .v1
                .iter()
                .any(|(package, bins)| cargo_claim(package, bins))
        });
        match (modern_match, legacy_match) {
            (Some(true), None | Some(true)) | (None, Some(true)) => matches = true,
            _ => {
                return Err(
                    "Cargo's binary path has no unambiguous install inventory entry.".into(),
                );
            }
        }
    }
    // Other roots can establish ownership through an inventory match,
    // but their existence alone does not explain the detected tool.
    if cargo.is_some() && tool_root.is_none() && !matches {
        return Err("The detected Cargo executable has no established installation root.".into());
    }
    Ok(matches)
}

#[derive(Deserialize)]
struct CargoInventory {
    installs: std::collections::BTreeMap<String, CargoInstall>,
}

#[derive(Deserialize)]
struct CargoInstall {
    bins: Vec<String>,
}

#[derive(Deserialize)]
struct LegacyInventory {
    v1: std::collections::BTreeMap<String, Vec<String>>,
}

fn cargo_claim(package: &str, binaries: &[String]) -> bool {
    package
        .split_once(' ')
        .is_some_and(|(name, _)| name == "scriptorium-cli")
        && binaries.iter().any(|name| name == EXECUTABLE)
}

fn record(path: &Path) -> Result<Option<Vec<u8>>> {
    match read_limited(path, 4 * 1024 * 1024) {
        Ok(text) => Ok(Some(text)),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn brew_owner(image: &Path) -> Result<bool> {
    if cfg!(windows) {
        return Ok(false);
    }
    let brew = on_path("brew");
    let mut cellars = HashSet::new();
    if let Some(root) = env::var_os("HOMEBREW_CELLAR") {
        cellars.insert(PathBuf::from(root));
    }
    if let Some(root) = env::var_os("HOMEBREW_PREFIX") {
        cellars.insert(PathBuf::from(root).join("Cellar"));
    }
    if let Some(tool) = brew {
        let output = Command::new(tool)
            .arg("--cellar")
            .env("HOMEBREW_NO_AUTO_UPDATE", "1")
            .env("HOMEBREW_NO_ANALYTICS", "1")
            .output()?;
        if !output.status.success() {
            return Err("Homebrew's installed formula inventory could not be located.".into());
        }
        let root = PathBuf::from(std::str::from_utf8(&output.stdout)?.trim());
        if !root.is_absolute() {
            return Err("Homebrew reported an invalid Cellar path.".into());
        }
        cellars.insert(root);
    }
    cellars.extend(
        ["/opt/homebrew", "/usr/local", "/home/linuxbrew/.linuxbrew"]
            .map(|prefix| Path::new(prefix).join("Cellar")),
    );
    cellars.extend(
        image
            .ancestors()
            .filter(|path| path.file_name().is_some_and(|name| name == "Cellar"))
            .map(Path::to_owned),
    );
    let mut found = false;
    for root in cellars {
        let versions = match fs::read_dir(root.join("scriptorium")) {
            Ok(versions) => versions,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if image.starts_with(&root) {
                    return Err(
                        "The executable is in a Homebrew Cellar without a matching formula.".into(),
                    );
                }
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        let mut matched = false;
        for version in versions {
            let path = version?.path();
            let receipt = read_limited(&path.join("INSTALL_RECEIPT.json"), 4 * 1024 * 1024)?;
            let inventory: serde_json::Value = serde_json::from_slice(&receipt)?;
            if !inventory.is_object() {
                return Err("Homebrew's formula installation receipt is malformed.".into());
            }
            let candidate = path.join("bin").join(EXECUTABLE);
            if candidate.canonicalize().ok().as_deref() == Some(image) {
                matched = true;
            }
        }
        if image.starts_with(&root) && !matched {
            return Err("The executable has no matching Homebrew inventory entry.".into());
        }
        found |= matched;
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::Manager;

    #[test]
    fn cargo_advice_points_at_repository_install() {
        let advice = Manager::Cargo.advice();
        assert_eq!(
            advice,
            "Cargo owns this executable. Run cargo install --locked --path crates/scriptorium from the repository root (use the same root if customized)."
        );
        assert!(!advice.contains("cargo install --locked scriptorium-cli"));
    }

    #[test]
    fn brew_advice_is_unchanged() {
        assert_eq!(
            Manager::Brew.advice(),
            "Homebrew owns this executable. Run brew upgrade scriptorium."
        );
    }
}
