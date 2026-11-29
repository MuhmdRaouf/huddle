//! Who may reach the model picker (`/huddle-router/models`): the dashboard page on this machine's
//! loopback, or the page served through a configured dashboard host. Decided from the method and
//! the headers alone, so the whole rule is one table test.

use hyper::header::{CONTENT_TYPE, HOST, HeaderName, ORIGIN};
use hyper::{HeaderMap, Method};

const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

/// Why a request to the picker is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerRefusal {
    /// The Host is neither the loopback on this port nor exactly a configured dashboard host.
    WrongHost,
    /// A method other than GET and POST.
    OnlyGetAndPost,
    /// The Origin is not the one page that Host serves, or a POST sends none.
    WrongOrigin,
    /// The browser says another origin started the request.
    CrossSite,
    /// A POST whose body is not `application/json`.
    JsonOnly,
}

/// The refusal for a request to the picker, or `None` when it passes.
///
/// - Host: exactly one header, compared without case. `127.0.0.1:<port>`, `localhost:<port>` and
///   `[::1]:<port>` are the loopback page, whose Origin is `http://` and any of those three. A
///   configured dashboard host matches only bare (no port, no trailing dot), and its page's
///   Origin is `https://<that host>` alone: the reverse proxy in front of it serves TLS on 443.
/// - Origin: at most one, compared without case, equal to that page's Origin. A GET may send
///   none (a same-origin read); a POST must send it, since a browser puts it on every POST.
/// - `sec-fetch-site`: every value `same-origin`, when sent.
/// - A POST's body is `application/json`, which no page can send cross-origin without a
///   preflight, and the picker answers no preflight.
pub fn picker_refusal(
    method: &Method,
    headers: &HeaderMap,
    port: u16,
    dashboard_hosts: &[String],
) -> Option<PickerRefusal> {
    let Some(pages) = page_origins(headers, port, dashboard_hosts) else {
        return Some(PickerRefusal::WrongHost);
    };
    let write = match *method {
        Method::GET => false,
        Method::POST => true,
        _ => return Some(PickerRefusal::OnlyGetAndPost),
    };
    let mut origins = headers.get_all(ORIGIN).iter();
    let origin_ok = match (origins.next(), origins.next()) {
        (None, _) => !write,
        // `to_str` takes only printable ASCII; any other byte is refused like a wrong Origin.
        (Some(origin), None) => origin
            .to_str()
            .is_ok_and(|origin| pages.contains(&origin.to_ascii_lowercase())),
        (Some(_), Some(_)) => false,
    };
    if !origin_ok {
        return Some(PickerRefusal::WrongOrigin);
    }
    if headers
        .get_all(SEC_FETCH_SITE)
        .iter()
        .any(|site| !site.as_bytes().eq_ignore_ascii_case(b"same-origin"))
    {
        return Some(PickerRefusal::CrossSite);
    }
    let json = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"));
    if write && !json {
        return Some(PickerRefusal::JsonOnly);
    }
    None
}

/// The Origins, in lower case, of the page the Host serves, or `None` when the Host is not one of
/// the two kinds the picker answers.
fn page_origins(headers: &HeaderMap, port: u16, dashboard_hosts: &[String]) -> Option<Vec<String>> {
    let mut hosts = headers.get_all(HOST).iter();
    let (Some(host), None) = (hosts.next(), hosts.next()) else {
        return None;
    };
    let host = host.to_str().ok()?.to_ascii_lowercase();
    let loopback = [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ];
    if loopback.contains(&host) {
        return Some(loopback.iter().map(|a| format!("http://{a}")).collect());
    }
    dashboard_hosts
        .iter()
        .any(|listed| !listed.is_empty() && *listed == host)
        .then(|| vec![format!("https://{host}")])
}

#[cfg(test)]
mod tests {
    use super::PickerRefusal::{self, *};
    use super::picker_refusal;
    use hyper::header::{HeaderName, HeaderValue};
    use hyper::{HeaderMap, Method};

    const PORT: u16 = 4999;
    const HUB: &str = "hub.example";
    const OTHER: &str = "other.example";

    fn verdict(method: &str, headers: &[(&str, &[u8])]) -> Option<PickerRefusal> {
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            map.append(
                HeaderName::from_bytes(name.as_bytes()).expect("name"),
                HeaderValue::from_bytes(value).expect("value"),
            );
        }
        let method = Method::from_bytes(method.as_bytes()).expect("method");
        picker_refusal(&method, &map, PORT, &[HUB.to_string(), OTHER.to_string()])
    }

    /// A GET with this Host, judged against this host list.
    fn get_with_hosts(host: &str, hosts: &[&str]) -> Option<PickerRefusal> {
        let mut map = HeaderMap::new();
        map.append("host", HeaderValue::from_str(host).expect("host"));
        let hosts: Vec<String> = hosts.iter().map(|h| h.to_string()).collect();
        picker_refusal(&Method::GET, &map, PORT, &hosts)
    }

    /// A POST as the page sends it, with these Host and Origin.
    fn post(host: &str, origin: &str) -> Option<PickerRefusal> {
        verdict(
            "POST",
            &[
                ("host", host.as_bytes()),
                ("origin", origin.as_bytes()),
                ("content-type", b"application/json"),
                ("sec-fetch-site", b"same-origin"),
            ],
        )
    }

    #[test]
    fn p6_the_loopback_page_passes_as_before() {
        for authority in ["127.0.0.1:4999", "localhost:4999", "[::1]:4999"] {
            let origin = format!("http://{authority}");
            assert_eq!(post(authority, &origin), None, "{authority}");
            assert_eq!(
                post(&authority.to_uppercase(), &origin.to_uppercase()),
                None
            );
            assert_eq!(verdict("GET", &[("host", authority.as_bytes())]), None);
            assert_eq!(
                verdict(
                    "GET",
                    &[
                        ("host", authority.as_bytes()),
                        ("origin", origin.as_bytes())
                    ]
                ),
                None
            );
        }
        let charset = verdict(
            "POST",
            &[
                ("host", b"127.0.0.1:4999"),
                ("origin", b"http://127.0.0.1:4999"),
                ("content-type", b"APPLICATION/JSON; charset=utf-8"),
            ],
        );
        assert_eq!(charset, None);
    }

    #[test]
    fn p6_a_configured_host_passes_with_its_own_https_origin() {
        assert_eq!(post(HUB, "https://hub.example"), None);
        assert_eq!(post(OTHER, "https://other.example"), None);
        assert_eq!(
            post("HUB.Example", "HTTPS://HUB.EXAMPLE"),
            None,
            "case is ignored"
        );
        assert_eq!(verdict("GET", &[("host", HUB.as_bytes())]), None);
        assert_eq!(
            verdict(
                "GET",
                &[
                    ("host", HUB.as_bytes()),
                    ("origin", b"https://hub.example"),
                    ("sec-fetch-site", b"same-origin"),
                ]
            ),
            None
        );
    }

    #[test]
    fn p6_any_other_host_is_wrong_host() {
        for host in [
            "hub.example.",
            "hub.example:4999",
            "hub.example:443",
            "hub.example.evil.example",
            "evil.hub.example",
            "evil.example:4999",
            "127.0.0.1",
            "127.0.0.1:1",
            "localhost",
            "",
        ] {
            assert_eq!(
                post(host, &format!("https://{host}")),
                Some(WrongHost),
                "{host}"
            );
            assert_eq!(
                verdict("GET", &[("host", host.as_bytes())]),
                Some(WrongHost),
                "{host}"
            );
        }
        assert_eq!(verdict("GET", &[]), Some(WrongHost), "no Host");
        assert_eq!(
            verdict("GET", &[("host", b"hub.example"), ("host", b"hub.example")]),
            Some(WrongHost),
            "two Hosts"
        );
        assert_eq!(
            verdict("GET", &[("host", b"hub.\xc3\xa9xample")]),
            Some(WrongHost)
        );
    }

    #[test]
    fn p6_only_the_pages_own_origin_passes() {
        let wrong_for_hub = [
            "https://other.example",
            "http://hub.example",
            "https://hub.example:443",
            "https://hub.example.",
            "https://hub.example.evil.example",
            "https://evil.example",
            "http://127.0.0.1:4999",
            "null",
            "",
        ];
        for origin in wrong_for_hub {
            assert_eq!(post(HUB, origin), Some(WrongOrigin), "{origin}");
            let get = verdict(
                "GET",
                &[("host", HUB.as_bytes()), ("origin", origin.as_bytes())],
            );
            assert_eq!(get, Some(WrongOrigin), "GET {origin}");
        }
        let wrong_for_loopback = [
            "https://hub.example",
            "http://hub.example:4999",
            "https://127.0.0.1:4999",
            "http://127.0.0.1:1",
            "http://localhost:4999.evil.com",
            "http://localhost.evil.com",
            "http://127.0.0.1.evil.com",
            "null",
        ];
        for origin in wrong_for_loopback {
            assert_eq!(
                post("127.0.0.1:4999", origin),
                Some(WrongOrigin),
                "{origin}"
            );
        }
        assert_eq!(
            post("localhost:4999", "http://127.0.0.1:4999"),
            None,
            "any loopback Origin on any loopback Host, as before"
        );
        for host in [HUB, "127.0.0.1:4999"] {
            let missing = verdict(
                "POST",
                &[
                    ("host", host.as_bytes()),
                    ("content-type", b"application/json"),
                ],
            );
            assert_eq!(
                missing,
                Some(WrongOrigin),
                "a POST with no Origin to {host}"
            );
        }
        let two = verdict(
            "POST",
            &[
                ("host", b"hub.example"),
                ("origin", b"https://hub.example"),
                ("origin", b"https://hub.example"),
                ("content-type", b"application/json"),
            ],
        );
        assert_eq!(two, Some(WrongOrigin), "two Origins");
        let binary = verdict(
            "POST",
            &[
                ("host", b"hub.example"),
                ("origin", b"https://hub.\xc3\xa9xample"),
                ("content-type", b"application/json"),
            ],
        );
        assert_eq!(binary, Some(WrongOrigin));
    }

    #[test]
    fn p6_fetch_metadata_method_and_body_type_hold_for_every_host() {
        for (host, origin) in [
            (HUB, "https://hub.example"),
            ("127.0.0.1:4999", "http://127.0.0.1:4999"),
        ] {
            for site in ["cross-site", "same-site", "none"] {
                for method in ["GET", "POST"] {
                    let refused = verdict(
                        method,
                        &[
                            ("host", host.as_bytes()),
                            ("origin", origin.as_bytes()),
                            ("content-type", b"application/json"),
                            ("sec-fetch-site", site.as_bytes()),
                        ],
                    );
                    assert_eq!(refused, Some(CrossSite), "{host} {method} {site}");
                }
            }
            let mixed = verdict(
                "GET",
                &[
                    ("host", host.as_bytes()),
                    ("sec-fetch-site", b"same-origin"),
                    ("sec-fetch-site", b"cross-site"),
                ],
            );
            assert_eq!(mixed, Some(CrossSite), "{host} two values");
            for typ in [
                None,
                Some("text/plain"),
                Some("application/x-www-form-urlencoded"),
                Some("multipart/form-data; boundary=x"),
                Some("text/plain; application/json"),
            ] {
                let mut headers: Vec<(&str, &[u8])> =
                    vec![("host", host.as_bytes()), ("origin", origin.as_bytes())];
                if let Some(typ) = typ {
                    headers.push(("content-type", typ.as_bytes()));
                }
                assert_eq!(verdict("POST", &headers), Some(JsonOnly), "{host} {typ:?}");
            }
            for method in ["PUT", "DELETE", "PATCH", "OPTIONS", "HEAD"] {
                let refused = verdict(
                    method,
                    &[("host", host.as_bytes()), ("origin", origin.as_bytes())],
                );
                assert_eq!(refused, Some(OnlyGetAndPost), "{host} {method}");
            }
        }
    }

    #[test]
    fn p7_an_origin_with_a_path_userinfo_or_trailing_slash_is_wrong_origin() {
        for origin in [
            "https://hub.example/",
            "https://hub.example/path",
            "https://x@hub.example",
            "https://x:y@hub.example",
        ] {
            assert_eq!(post(HUB, origin), Some(WrongOrigin), "{origin}");
        }
        for origin in ["http://127.0.0.1:4999/", "http://x@127.0.0.1:4999"] {
            assert_eq!(
                post("127.0.0.1:4999", origin),
                Some(WrongOrigin),
                "{origin}"
            );
        }
    }

    #[test]
    fn p7_a_non_canonical_ipv6_loopback_host_is_wrong_host() {
        for host in [
            "[0:0:0:0:0:0:0:1]:4999",
            "[0000::1]:4999",
            "[::ffff:127.0.0.1]:4999",
            "[::1]",
        ] {
            assert_eq!(
                post(host, &format!("http://{host}")),
                Some(WrongHost),
                "{host}"
            );
        }
    }

    #[test]
    fn p7_a_configured_host_post_without_sec_fetch_site_passes() {
        let plain = verdict(
            "POST",
            &[
                ("host", HUB.as_bytes()),
                ("origin", b"https://hub.example"),
                ("content-type", b"application/json"),
            ],
        );
        assert_eq!(plain, None);
    }

    #[test]
    fn p7_an_empty_host_entry_matches_nothing() {
        assert_eq!(get_with_hosts("", &[""]), Some(WrongHost));
        assert_eq!(get_with_hosts("", &["", HUB]), Some(WrongHost));
        assert_eq!(get_with_hosts(HUB, &["", HUB]), None);
    }

    #[test]
    fn p7_a_zero_host_list_answers_loopback_only() {
        for authority in ["127.0.0.1:4999", "localhost:4999", "[::1]:4999"] {
            assert_eq!(get_with_hosts(authority, &[]), None, "{authority}");
        }
        for host in [HUB, "", "127.0.0.1"] {
            assert_eq!(get_with_hosts(host, &[]), Some(WrongHost), "{host}");
        }
    }
}
