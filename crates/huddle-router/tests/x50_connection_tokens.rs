use huddle_router::upstream::forward_headers;
use hyper::Uri;
use hyper::header::{CONNECTION, CONTENT_LENGTH, HOST, HeaderMap, HeaderValue};

fn target() -> Uri {
    "https://api.z.ai/api/anthropic".parse().expect("uri")
}

#[test]
fn x50_a_header_named_by_connection_is_dropped() {
    let mut h = HeaderMap::new();
    h.insert(CONNECTION, HeaderValue::from_static("close, X-Hop"));
    h.insert("x-hop", HeaderValue::from_static("1"));
    h.insert("x-keep", HeaderValue::from_static("2"));
    let out = forward_headers(&h, &target(), 0);
    assert!(out.get("x-hop").is_none(), "{out:?}");
    assert_eq!(out.get("x-keep").expect("keep"), "2");
}

#[test]
fn x50_tokens_match_any_case_and_across_several_connection_headers() {
    let mut h = HeaderMap::new();
    h.append(CONNECTION, HeaderValue::from_static("keep-alive, X-ONE"));
    h.append(
        CONNECTION,
        HeaderValue::from_static("  x-Two ,,not a name, "),
    );
    h.insert("x-one", HeaderValue::from_static("1"));
    h.insert("x-two", HeaderValue::from_static("2"));
    h.insert("x-three", HeaderValue::from_static("3"));
    let out = forward_headers(&h, &target(), 0);
    assert!(out.get("x-one").is_none(), "{out:?}");
    assert!(out.get("x-two").is_none(), "{out:?}");
    assert_eq!(out.get("x-three").expect("three"), "3");
}

#[test]
fn x50_a_request_without_connection_passes_every_header_unchanged() {
    let mut h = HeaderMap::new();
    h.append("x-rep", HeaderValue::from_static("a"));
    h.append("x-rep", HeaderValue::from_static("b"));
    h.append("x-rep", HeaderValue::from_static("c"));
    h.insert("x-hop", HeaderValue::from_static("1"));
    let out = forward_headers(&h, &target(), 0);
    let reps: Vec<_> = out.get_all("x-rep").iter().map(|v| v.as_bytes()).collect();
    assert_eq!(reps, [b"a" as &[u8], b"b", b"c"]);
    assert_eq!(out.get("x-hop").expect("hop"), "1");
}

#[test]
fn x50_host_and_content_length_are_the_routers_own() {
    let mut h = HeaderMap::new();
    h.insert(CONNECTION, HeaderValue::from_static("host, content-length"));
    h.insert(HOST, HeaderValue::from_static("client.example"));
    h.insert(CONTENT_LENGTH, HeaderValue::from_static("999"));
    let out = forward_headers(&h, &target(), 5);
    assert_eq!(out.get(HOST).expect("host"), "api.z.ai");
    assert_eq!(out.get(CONTENT_LENGTH).expect("len"), "5");
    assert_eq!(out.get_all(HOST).iter().count(), 1);
}

#[test]
fn x50_the_websocket_pass_through_still_upgrades() {
    // The upgrade handshake itself runs in pass_through.rs (an_upgrade_is_relayed_both_ways):
    // the caller puts `connection` and `upgrade` back after this function drops them.
    let mut h = HeaderMap::new();
    h.insert(CONNECTION, HeaderValue::from_static("Upgrade"));
    h.insert("upgrade", HeaderValue::from_static("websocket"));
    h.insert("sec-websocket-key", HeaderValue::from_static("k"));
    let out = forward_headers(&h, &target(), 0);
    assert!(out.get(CONNECTION).is_none());
    assert!(out.get("upgrade").is_none());
    assert_eq!(out.get("sec-websocket-key").expect("key"), "k");
}
