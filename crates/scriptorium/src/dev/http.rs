use super::access;
use serde_json::Value;
use std::{
    io::{Cursor, Read},
    sync::Arc,
};
use tiny_http::{Header, Request, Response, StatusCode};

pub(super) const REPORTER: &str = include_str!("reporter.js");
const SHELL: &str = include_str!("shell.html");
const BOOTSTRAP: &str = include_str!("shell.js");
const BOOTSTRAP_HASH: &str = include_str!("shell.sha256");
const REPORTER_HASH: &str = include_str!("reporter.sha256");

pub(super) fn allowed(request: &Request, host: &str, origin: &str, capability: &[u8]) -> bool {
    let headers: Vec<_> = request
        .headers()
        .iter()
        .map(|header| (header.field.as_str().as_str(), header.value.as_str()))
        .collect();
    access::allowed(
        host,
        origin,
        capability,
        request.method().as_str(),
        request.url(),
        &headers,
    )
}

fn parent_policy() -> String {
    format!(
        "default-src 'none'; script-src 'sha256-{}' 'sha256-{}'; style-src 'unsafe-inline'; img-src data:; font-src data:; media-src data:; connect-src 'self'; frame-src 'self' blob:; frame-ancestors 'none'; base-uri 'none'; form-action 'none'; object-src 'none'",
        BOOTSTRAP_HASH.trim(),
        REPORTER_HASH.trim(),
    )
}

pub(super) fn child_policy() -> String {
    format!(
        "default-src 'none'; script-src 'sha256-{}'; style-src 'unsafe-inline'; img-src data:; font-src data:; media-src data:; frame-src 'none'; base-uri 'none'; form-action 'none'; object-src 'none'",
        REPORTER_HASH.trim()
    )
}

pub(super) fn bootstrap(request: Request) {
    let html = format!("{SHELL}<script>{BOOTSTRAP}</script></body></html>");
    send(
        request,
        200,
        "text/html; charset=utf-8",
        Arc::from(html.into_bytes()),
    );
}

pub(super) fn json(request: Request, value: &Value) {
    send(
        request,
        200,
        "application/json",
        Arc::from(value.to_string().into_bytes()),
    );
}

pub(super) fn body(request: &mut Request) -> Option<Value> {
    let length = request.body_length()?;
    if length > 4096 {
        return None;
    }
    let mut bytes = Vec::with_capacity(length);
    request
        .as_reader()
        .take(length as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() == length)
        .then(|| serde_json::from_slice(&bytes).ok())
        .flatten()
}

pub(super) fn text(request: Request, code: u16, text: &str) {
    send(
        request,
        code,
        "text/plain; charset=utf-8",
        Arc::from(text.as_bytes()),
    );
}

pub(super) fn send(request: Request, code: u16, media_type: &str, bytes: Arc<[u8]>) {
    let length = bytes.len();
    let mut response = Response::new(
        StatusCode(code),
        Vec::new(),
        Cursor::new(bytes),
        Some(length),
        None,
    );
    let policy = parent_policy();
    for (name, value) in [
        ("Content-Type", media_type),
        ("Content-Security-Policy", policy.as_str()),
        ("Cache-Control", "no-store"),
        ("Referrer-Policy", "no-referrer"),
        ("Cross-Origin-Resource-Policy", "same-origin"),
        ("X-Content-Type-Options", "nosniff"),
        ("X-Frame-Options", "DENY"),
    ] {
        response.add_header(Header::from_bytes(name, value).expect("static response header"));
    }
    // A client waiting to read a committed PDF cannot delay observations or
    // prevent the coordinator from cancelling other uncommitted downloads.
    std::thread::spawn(move || {
        let _ = request.respond(response);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};

    #[test]
    fn exact_script_bytes_match_the_child_and_parent_policy_hashes() {
        assert_eq!(
            STANDARD.encode(Sha256::digest(BOOTSTRAP)),
            BOOTSTRAP_HASH.trim()
        );
        assert_eq!(
            STANDARD.encode(Sha256::digest(REPORTER)),
            REPORTER_HASH.trim()
        );
    }
}
