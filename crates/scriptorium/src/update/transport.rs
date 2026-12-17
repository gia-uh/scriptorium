use std::{
    io::{self, Read, Write},
    time::Duration,
};

use ed25519_dalek::VerifyingKey;
use sha2::{Digest, Sha256};
use ureq::{Agent, Body, http::Response};
use url::Url;

use super::{
    REPOSITORY, Result,
    metadata::{DISCOVERY_LIMIT, MANIFEST_LIMIT, Manifest, Release, SIGNATURE_BYTES, Target},
};

const PRODUCTION_KEY: Option<[u8; 32]> = None;
const MANIFEST: &str = "scriptorium-update-v1.json";
const SIGNATURE: &str = "scriptorium-update-v1.json.sig";
const API: &str = "https://api.github.com";
const RELEASE_ASSETS: &str = "https://release-assets.githubusercontent.com";

pub(super) struct Profile {
    pub(super) name: &'static str,
    pub(super) api: Url,
    pub(super) redirect: Url,
    key: VerifyingKey,
}

impl Profile {
    pub(super) fn embedded() -> Result<Option<Self>> {
        #[cfg(not(feature = "staging-update"))]
        let Some(key) = PRODUCTION_KEY else {
            return Ok(None);
        };
        #[cfg(not(feature = "staging-update"))]
        let (name, api, redirect) = ("production", Url::parse(API)?, Url::parse(RELEASE_ASSETS)?);

        #[cfg(feature = "staging-update")]
        let (name, api, redirect, key) = {
            use base64::{Engine as _, engine::general_purpose::STANDARD};
            let key = STANDARD.decode(env!("SCRIPTORIUM_STAGING_PUBLIC_KEY"))?;
            let key = <[u8; 32]>::try_from(key.as_slice())
                .map_err(|_| "The embedded staging public key must have 32 bytes.")?;
            let api_port: u16 = env!("SCRIPTORIUM_STAGING_API_PORT").parse()?;
            let asset_port: u16 = env!("SCRIPTORIUM_STAGING_ASSET_PORT").parse()?;
            if api_port == 0 || asset_port == 0 || api_port == asset_port {
                return Err("The embedded staging origins must use distinct nonzero ports.".into());
            }
            (
                "staging",
                Url::parse(&format!("http://127.0.0.1:{api_port}"))?,
                Url::parse(&format!("http://127.0.0.1:{asset_port}"))?,
                key,
            )
        };
        Ok(Some(Self {
            name,
            api,
            redirect,
            key: VerifyingKey::from_bytes(&key)?,
        }))
    }

    pub(super) fn key_digest(&self) -> String {
        format!("{:x}", Sha256::digest(self.key.as_bytes()))
    }
}

pub(super) struct Service<'a> {
    agent: Agent,
    profile: &'a Profile,
}

impl<'a> Service<'a> {
    pub(super) fn new(profile: &'a Profile) -> Self {
        let timeout = Some(Duration::from_secs(30));
        let agent = Agent::config_builder()
            .max_redirects(0)
            .max_redirects_will_error(false)
            // Each update makes only a few requests. Avoid reusing a socket
            // while the peer closes its previous response.
            .max_idle_connections(0)
            .http_status_as_error(false)
            .proxy(None)
            .timeout_resolve(timeout)
            .timeout_connect(timeout)
            .timeout_send_request(timeout)
            .timeout_recv_response(timeout)
            .timeout_per_read(timeout)
            .build()
            .into();
        Self { agent, profile }
    }

    fn get(&self, url: &Url, accept: &str) -> Result<Response<Body>> {
        self.agent
            .get(url.as_str())
            .header(
                "User-Agent",
                concat!("scriptorium/", env!("CARGO_PKG_VERSION")),
            )
            .header("Accept", accept)
            .header("Accept-Encoding", "identity")
            .call()
            .map_err(|_| "The update service request failed or timed out.".into())
    }

    pub(super) fn manifest(&self) -> Result<(Release, Manifest)> {
        let url = self
            .profile
            .api
            .join(&format!("/repos/{REPOSITORY}/releases/latest"))?;
        let mut response = self.get(&url, "application/vnd.github+json")?;
        if response.status() != 200 {
            return Err("Latest release discovery did not return HTTP 200.".into());
        }
        let mut discovery = Vec::new();
        copy_limited(&mut response, &mut discovery, DISCOVERY_LIMIT)?;
        let release = Release::parse(&discovery)?;
        let manifest_id = release.asset_id(MANIFEST)?;
        let signature_id = release.asset_id(SIGNATURE)?;
        let mut bytes = Vec::new();
        self.asset(manifest_id, &mut bytes, MANIFEST_LIMIT)?;
        let mut signature = Vec::new();
        self.asset(signature_id, &mut signature, SIGNATURE_BYTES)?;
        let manifest = release.verify(&self.profile.key, &bytes, &signature)?;
        Ok((release, manifest))
    }

    pub(super) fn archive(
        &self,
        release: &Release,
        target: &Target,
        file: &mut impl Write,
    ) -> Result<()> {
        let id = release.asset_id(&target.asset)?;
        let (size, digest) = self.asset(id, file, target.bytes)?;
        if size != target.bytes || digest != target.sha256 {
            return Err("The archive length or SHA-256 does not match the signed manifest.".into());
        }
        Ok(())
    }

    fn asset(&self, id: u64, output: &mut impl Write, limit: u64) -> Result<(u64, String)> {
        let url = self
            .profile
            .api
            .join(&format!("/repos/{REPOSITORY}/releases/assets/{id}"))?;
        let mut response = self.get(&url, "application/octet-stream")?;
        if response.status() == 302 {
            let mut locations = response.headers().get_all("Location").iter();
            let location = locations
                .next()
                .and_then(|value| value.to_str().ok())
                .ok_or("The update asset redirect has an invalid destination.")?;
            let redirect = Url::parse(location)
                .map_err(|_| "The update asset redirect has an invalid destination.")?;
            if locations.next().is_some()
                || !allowed_redirect(&self.profile.redirect, location, &redirect)
            {
                return Err("The update asset redirect does not match the approved origin.".into());
            }
            response = self.get(&redirect, "application/octet-stream")?;
        }
        if response.status() != 200 {
            return Err("The update asset request did not return HTTP 200.".into());
        }
        copy_limited(&mut response, output, limit)
    }
}

fn allowed_redirect(expected: &Url, raw: &str, received: &Url) -> bool {
    let Some((_, address)) = raw.split_once("://") else {
        return false;
    };
    let authority = address.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.is_empty()
        && !authority.contains(['@', '%', '\\'])
        && expected.origin() == received.origin()
        && received.username().is_empty()
        && received.password().is_none()
        && received.fragment().is_none()
}

fn copy_limited(
    response: &mut Response<Body>,
    output: &mut impl Write,
    limit: u64,
) -> Result<(u64, String)> {
    if response.headers().contains_key("Content-Encoding") {
        return Err("The update service returned an unexpected content encoding.".into());
    }
    let size = response
        .headers()
        .get("Content-Length")
        .map(|value| Ok::<u64, Box<dyn std::error::Error>>(value.to_str()?.parse()?))
        .transpose()?;
    if size.is_some_and(|size| size > limit) {
        return Err("The update response exceeds its size limit.".into());
    }

    let mut reader = response.body_mut().as_reader().take(limit + 1);
    let mut digest = Sha256::new();
    let mut total = 0;
    let mut buffer = [0; 32 * 1024];
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("The update response was interrupted or timed out.".into()),
        };
        total += read as u64;
        if total > limit {
            return Err("The update response exceeds its size limit.".into());
        }
        digest.update(&buffer[..read]);
        output.write_all(&buffer[..read])?;
    }
    if size.is_some_and(|expected| expected != total) {
        return Err("The update response ended before its declared length.".into());
    }
    Ok((total, format!("{:x}", digest.finalize())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricts_redirect_to_exact_origin_without_credentials() {
        let expected = Url::parse(RELEASE_ASSETS).unwrap();
        for (url, allowed) in [
            (
                "https://release-assets.githubusercontent.com:443/a?token=test",
                true,
            ),
            ("https://release-assets.githubusercontent.com:444/a", false),
            ("http://release-assets.githubusercontent.com/a", false),
            (
                "https://release-assets.githubusercontent.com.example.test/a",
                false,
            ),
            ("https://user@release-assets.githubusercontent.com/a", false),
            ("https://@release-assets.githubusercontent.com/a", false),
        ] {
            assert_eq!(
                allowed_redirect(&expected, url, &Url::parse(url).unwrap()),
                allowed
            );
        }
    }
}
