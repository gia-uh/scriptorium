/// Validate browser-origin constraints before routing to document state.
/// Keep raw header occurrences so duplicate authority or credentials fail closed.
pub(super) fn allowed(
    host: &str,
    origin: &str,
    capability: &[u8],
    method: &str,
    target: &str,
    headers: &[(&str, &str)],
) -> bool {
    let single = |key: &str| {
        let mut values = headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(key))
            .map(|&(_, value)| value);
        let value = values.next();
        if values.next().is_some() {
            Err(())
        } else {
            Ok(value)
        }
    };
    if single("host") != Ok(Some(host))
        || headers.iter().any(|(name, _)| {
            ["forwarded", "x-forwarded-host", "x-original-host"]
                .iter()
                .any(|proxy| name.eq_ignore_ascii_case(proxy))
        })
    {
        return false;
    }

    let (Ok(request_origin), Ok(site)) = (single("origin"), single("sec-fetch-site")) else {
        return false;
    };
    if request_origin.is_some_and(|value| value != origin)
        || !matches!(site, None | Some("none" | "same-origin"))
    {
        return false;
    }

    if method == "GET" && target == "/" {
        return request_origin == Some(origin) || matches!(site, Some("none" | "same-origin"));
    }

    let Ok(Some(authorization)) = single("authorization") else {
        return false;
    };
    let Some(token) = authorization.strip_prefix("Bearer ") else {
        return false;
    };
    if !matches_token(token.as_bytes(), capability) {
        return false;
    }

    match method {
        "GET" => request_origin == Some(origin) || site == Some("same-origin"),
        "POST" => {
            request_origin == Some(origin)
                && single("content-type").is_ok_and(|content_type| {
                    content_type.is_some_and(|value| value.eq_ignore_ascii_case("application/json"))
                })
        }
        _ => false,
    }
}

fn matches_token(provided: &[u8], expected: &[u8]) -> bool {
    provided.len() == expected.len()
        && provided
            .iter()
            .zip(expected)
            .fold(0, |difference, (left, right)| difference | (left ^ right))
            == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "127.0.0.1:49152";
    const ORIGIN: &str = "http://127.0.0.1:49152";
    const SYNTHETIC: &str = "test-capability";

    fn permits(method: &str, target: &str, specific: &[(&str, &str)]) -> bool {
        let mut headers = vec![("Host", HOST)];
        headers.extend_from_slice(specific);
        allowed(HOST, ORIGIN, SYNTHETIC.as_bytes(), method, target, &headers)
    }

    #[test]
    fn only_exact_root_can_bootstrap_without_credentials() {
        let navigation = [("Sec-Fetch-Site", "none")];
        assert!(permits("GET", "/", &navigation));
        for target in ["/?x=1", "/.", "//", "/state", "/assets/1", "/book"] {
            assert!(!permits("GET", target, &navigation));
        }
        assert!(!permits("GET", "/", &[("Sec-Fetch-Site", "cross-site")]));
        assert!(!permits("GET", "/", &[("Host", HOST), navigation[0]]));
        assert!(!permits(
            "GET",
            "/",
            &[("Forwarded", "host=example.test"), navigation[0]]
        ));
        assert!(!permits("GET", "/", &[("Origin", "null"), navigation[0]]));
        assert!(!allowed(
            HOST,
            ORIGIN,
            SYNTHETIC.as_bytes(),
            "GET",
            "/",
            &[("Host", "localhost:49152"), navigation[0]],
        ));
    }

    #[test]
    fn protected_reads_require_capability_and_origin_evidence() {
        let auth = ("Authorization", "Bearer test-capability");
        let same_origin = ("Sec-Fetch-Site", "same-origin");
        assert!(permits("GET", "/state", &[auth, same_origin]));
        assert!(permits("GET", "/state", &[auth, ("Origin", ORIGIN)]));
        for denied in [
            vec![same_origin],
            vec![auth],
            vec![("Authorization", "Bearer old-capability"), same_origin],
            vec![auth, auth, same_origin],
            vec![auth, same_origin, ("Origin", "null")],
            vec![auth, same_origin, ("Origin", "https://example.test")],
            vec![auth, ("Origin", ORIGIN), ("Sec-Fetch-Site", "cross-site")],
        ] {
            assert!(!permits("GET", "/state", &denied));
        }
    }

    #[test]
    fn state_changes_require_origin_and_json_and_never_grant_preflight() {
        let auth = ("Authorization", "Bearer test-capability");
        let origin = ("Origin", ORIGIN);
        let json = ("Content-Type", "application/json");
        assert!(permits("POST", "/export", &[auth, origin, json]));
        assert!(!permits("OPTIONS", "/export", &[auth, origin, json]));
        assert!(!permits("POST", "/export", &[auth, json]));
        assert!(!permits("POST", "/export", &[origin, json]));
        assert!(!permits("POST", "/export", &[auth, origin, json, json]));
        assert!(!permits(
            "POST",
            "/export",
            &[
                auth,
                origin,
                ("Content-Type", "application/x-www-form-urlencoded"),
            ]
        ));
    }
}
