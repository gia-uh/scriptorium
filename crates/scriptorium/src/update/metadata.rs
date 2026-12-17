use ed25519_dalek::{Signature, VerifyingKey};
use semver::Version;
use serde::{
    Deserialize, Deserializer,
    de::{self, MapAccess, SeqAccess, Visitor},
};
use serde_json::Value;
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    fmt,
    time::{SystemTime, UNIX_EPOCH},
};
use time::{PrimitiveDateTime, macros::format_description};

use super::{REPOSITORY, Result};

pub(super) const DISCOVERY_LIMIT: u64 = 4 * 1024 * 1024;
pub(super) const MANIFEST_LIMIT: u64 = 1024 * 1024;
pub(super) const SIGNATURE_BYTES: u64 = 64;
const ARTIFACT_LIMIT: u64 = 512 * 1024 * 1024;

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    id: u64,
    state: String,
}

pub(super) struct Release {
    tag: String,
    uploaded_assets: HashMap<String, u64>,
}

impl Release {
    pub(super) fn parse(bytes: &[u8]) -> Result<Self> {
        let UniqueJson(value) = serde_json::from_slice(bytes)?;
        let release: GitHubRelease = serde_json::from_value(value)?;
        stable_tag(&release.tag_name)?;
        if release.draft || release.prerelease {
            return Err("The latest release is a draft or prerelease.".into());
        }

        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        let mut uploaded_assets = HashMap::new();
        for asset in release.assets {
            if !basename(&asset.name)
                || asset.id == 0
                || !ids.insert(asset.id)
                || !names.insert(asset.name.clone())
            {
                return Err("The release contains invalid or duplicate asset identifiers.".into());
            }
            if asset.state == "uploaded" {
                uploaded_assets.insert(asset.name, asset.id);
            }
        }
        Ok(Self {
            tag: release.tag_name,
            uploaded_assets,
        })
    }

    pub(super) fn asset_id(&self, name: &str) -> Result<u64> {
        self.uploaded_assets
            .get(name)
            .copied()
            .ok_or_else(|| format!("The latest release is missing uploaded asset {name}.").into())
    }

    pub(super) fn verify(
        &self,
        key: &VerifyingKey,
        bytes: &[u8],
        signature: &[u8],
    ) -> Result<Manifest> {
        let signature = Signature::from_slice(signature)
            .map_err(|_| "The manifest signature must contain exactly 64 bytes.")?;
        key.verify_strict(bytes, &signature)
            .map_err(|_| "The manifest signature is invalid.")?;
        let manifest: Manifest = serde_json::from_slice(bytes)?;
        manifest.validate(&self.tag)?;
        Ok(manifest)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    schema: u32,
    repo: String,
    channel: String,
    tag: String,
    version: String,
    expires: String,
    targets: Vec<Target>,
}

impl Manifest {
    fn validate(&self, tag: &str) -> Result<()> {
        if self.schema != 1
            || self.repo != REPOSITORY
            || self.channel != "stable"
            || self.tag != tag
            || stable_tag(tag)? != self.version.parse::<Version>()?
        {
            return Err("The signed manifest does not describe the latest stable release.".into());
        }

        let mut triples = HashSet::new();
        for target in &self.targets {
            target.validate()?;
            if !triples.insert(&target.triple) {
                return Err("The signed manifest repeats a target triple.".into());
            }
        }

        const UTC: &[time::format_description::BorrowedFormatItem<'_>] =
            format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]Z");
        let timestamp = self.expires.as_bytes();
        if timestamp.len() != 20
            || [4, 7, 10, 13, 16, 19]
                .iter()
                .zip(b"--T::Z")
                .any(|(&index, delimiter)| timestamp[index] != *delimiter)
            || timestamp.iter().enumerate().any(|(index, byte)| {
                ![4, 7, 10, 13, 16, 19].contains(&index) && !byte.is_ascii_digit()
            })
        {
            return Err("The signed manifest expiry must use UTC YYYY-MM-DDTHH:MM:SSZ.".into());
        }
        let expiry = PrimitiveDateTime::parse(&self.expires, UTC)?
            .assume_utc()
            .unix_timestamp();
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?;
        if expiry < 0 || now.as_secs() >= expiry as u64 {
            return Err("The signed manifest has expired.".into());
        }
        Ok(())
    }

    pub(super) fn version(&self) -> Result<Version> {
        Ok(self.version.parse()?)
    }

    pub(super) fn target(&self, triple: &str, host: &str) -> Result<&Target> {
        let entry = self
            .targets
            .iter()
            .find(|target| target.triple == triple)
            .ok_or("The latest stable release has no archive for this target.")?;
        let host = host_version(triple, host)?;
        let floor = dotted(&entry.min_os)?;
        let width = host.len().max(floor.len());
        let host_fields = host.into_iter().chain(std::iter::repeat(0)).take(width);
        let floor_fields = floor.into_iter().chain(std::iter::repeat(0)).take(width);
        if host_fields.cmp(floor_fields) == Ordering::Less {
            return Err(format!(
                "The latest stable release requires OS version {}.",
                entry.min_os
            )
            .into());
        }
        Ok(entry)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    pub(super) triple: String,
    min_os: String,
    pub(super) asset: String,
    pub(super) bytes: u64,
    pub(super) sha256: String,
    pub(super) executable: String,
    pub(super) exe_bytes: u64,
    pub(super) exe_sha256: String,
}

impl Target {
    fn validate(&self) -> Result<()> {
        let (extension, executable) = match self.triple.as_str() {
            "x86_64-pc-windows-msvc" => (".zip", "scriptorium.exe"),
            "x86_64-unknown-linux-gnu" | "aarch64-apple-darwin" => (".tar.gz", "scriptorium"),
            _ => return Err("The signed manifest names an unsupported target.".into()),
        };
        dotted(&self.min_os)?;
        if !basename(&self.asset)
            || !self.asset.ends_with(extension)
            || !member_path(&self.executable)
            || self.executable.rsplit('/').next() != Some(executable)
            || !(1..=ARTIFACT_LIMIT).contains(&self.bytes)
            || !(1..=ARTIFACT_LIMIT).contains(&self.exe_bytes)
            || !digest(&self.sha256)
            || !digest(&self.exe_sha256)
        {
            return Err(
                "The signed manifest contains invalid archive or executable metadata.".into(),
            );
        }
        Ok(())
    }
}

pub(super) fn member_path(path: &str) -> bool {
    path.split('/').all(basename)
}

fn basename(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'+'))
}

pub(super) fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn stable_tag(tag: &str) -> Result<Version> {
    let version = tag
        .strip_prefix('v')
        .ok_or("The latest release tag must start with lowercase v.")?
        .parse::<Version>()?;
    if !version.pre.is_empty() || !version.build.is_empty() {
        return Err("The latest release tag must contain only major, minor and patch.".into());
    }
    Ok(version)
}

fn dotted(value: &str) -> Result<Vec<u32>> {
    value
        .split('.')
        .map(|field| {
            if field.is_empty() || !field.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err("Invalid dotted OS version.".into());
            }
            Ok(field.parse()?)
        })
        .collect()
}

fn host_version(triple: &str, value: &str) -> Result<Vec<u32>> {
    if triple.ends_with("-linux-gnu") {
        let numeric = if let Some(offset) = value.find(['-', '+']) {
            let suffix = &value[offset + 1..];
            if suffix.is_empty() || suffix.chars().any(char::is_whitespace) {
                return Err("Invalid Linux kernel release suffix.".into());
            }
            &value[..offset]
        } else {
            value
        };
        let fields = dotted(numeric)?;
        if fields.len() < 2 {
            return Err("The Linux kernel release requires at least two numeric fields.".into());
        }
        return Ok(fields);
    }
    let fields = dotted(value)?;
    if triple.ends_with("-msvc") && fields.len() != 3 {
        return Err("The Windows version requires major, minor and build fields.".into());
    }
    Ok(fields)
}

// Reject duplicates even inside ignored GitHub response fields.
#[derive(Deserialize)]
#[serde(transparent)]
struct UniqueJson(#[serde(deserialize_with = "unique_value")] Value);

fn unique_value<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Value, D::Error> {
    struct Unique;
    impl<'de> Visitor<'de> for Unique {
        type Value = Value;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("JSON without duplicate keys")
        }

        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> std::result::Result<Value, M::Error> {
            let mut values = serde_json::Map::new();
            while let Some((key, UniqueJson(value))) = map.next_entry()? {
                if values.insert(key, value).is_some() {
                    return Err(de::Error::custom("Duplicate JSON key"));
                }
            }
            Ok(Value::Object(values))
        }

        fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> std::result::Result<Value, S::Error> {
            let mut values = Vec::new();
            while let Some(UniqueJson(value)) = seq.next_element()? {
                values.push(value);
            }
            Ok(Value::Array(values))
        }

        fn visit_bool<E: de::Error>(self, value: bool) -> std::result::Result<Value, E> {
            Ok(value.into())
        }

        fn visit_i64<E: de::Error>(self, value: i64) -> std::result::Result<Value, E> {
            Ok(value.into())
        }

        fn visit_u64<E: de::Error>(self, value: u64) -> std::result::Result<Value, E> {
            Ok(value.into())
        }

        fn visit_f64<E: de::Error>(self, value: f64) -> std::result::Result<Value, E> {
            Ok(value.into())
        }

        fn visit_str<E: de::Error>(self, value: &str) -> std::result::Result<Value, E> {
            Ok(value.into())
        }

        fn visit_unit<E: de::Error>(self) -> std::result::Result<Value, E> {
            Ok(Value::Null)
        }
    }
    deserializer.deserialize_any(Unique)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_recursive_duplicate_keys_and_invalid_stable_tags() {
        let response = br#"{"tag_name":"v1.0.0","draft":false,"prerelease":false,"assets":[]}"#;
        assert!(Release::parse(response).is_ok());
        let duplicate = br#"{"tag_name":"v1.0.0","draft":false,"prerelease":false,"assets":[],"extra":{"id":1,"id":2}}"#;
        assert!(Release::parse(duplicate).is_err());
        for tag in ["1.0.0", "v01.0.0", "v1.0.0-rc.1", "v1.0.0+build", "V1.0.0"] {
            assert!(stable_tag(tag).is_err(), "{tag}");
        }
    }

    #[test]
    fn parses_linux_suffixes_without_weakening_signed_floors() {
        let linux = "x86_64-unknown-linux-gnu";
        let mut manifest: Manifest = serde_json::from_value(serde_json::json!({
            "schema": 1, "repo": REPOSITORY, "channel": "stable", "tag": "v1.0.0",
            "version": "1.0.0", "expires": "2099-12-31T23:59:59Z",
            "targets": [{
                "triple": linux, "min_os": "6.8", "asset": "scriptorium.tar.gz",
                "bytes": 10, "sha256": "0".repeat(64), "executable": "scriptorium",
                "exe_bytes": 1, "exe_sha256": "0".repeat(64)
            }]
        }))
        .unwrap();
        for value in ["6.8.0-52-generic", "6.8.0+local"] {
            assert_eq!(host_version(linux, value).unwrap(), [6, 8, 0]);
            assert!(dotted(value).is_err());
            manifest.targets[0].min_os = "6.8".into();
            assert!(manifest.target(linux, value).is_ok());
            manifest.targets[0].min_os = "6.8.1".into();
            assert!(manifest.target(linux, value).is_err());
        }
        for value in [
            "",
            "6",
            "6..8",
            "6.8x",
            "6.4294967296",
            "6.8-",
            "6.8+ local",
        ] {
            assert!(host_version(linux, value).is_err(), "{value}");
        }
    }
}
