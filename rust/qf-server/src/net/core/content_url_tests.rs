use super::{builtin_content_url_for_peer_with_route, content_http_url_for_peer};
use std::net::{IpAddr, SocketAddr};

fn addr(value: &str) -> SocketAddr {
    value.parse().unwrap()
}

#[test]
fn wildcard_udp_does_not_expose_explicit_loopback_http_to_remote_peers() {
    let http_listener = addr("127.0.0.2:40123");
    assert_eq!(
        content_http_url_for_peer(None, Some(http_listener), addr("127.0.0.1:27960")),
        Some("http://127.0.0.2:40123".into())
    );
    assert_eq!(
        content_http_url_for_peer(None, Some(http_listener), addr("192.0.2.10:27960")),
        None
    );
    assert_eq!(
        content_http_url_for_peer(None, Some(http_listener), addr("[2001:db8::2]:27960")),
        None
    );
    assert_eq!(
        builtin_content_url_for_peer_with_route(
            addr("[::1]:40123"),
            addr("[::1]:27960"),
            |_| panic!("explicit loopback listeners do not use route discovery"),
        )
        .as_deref(),
        Some("http://[::1]:40123")
    );
}

#[test]
fn wildcard_listener_uses_the_peer_specific_route() {
    let listener = addr("0.0.0.0:40123");
    let first_peer = addr("198.51.100.10:27960");
    let second_peer = addr("203.0.113.20:27960");
    let first_url = builtin_content_url_for_peer_with_route(listener, first_peer, |peer| {
        assert_eq!(peer, first_peer);
        Some("192.0.2.10".parse::<IpAddr>().unwrap())
    });
    let second_url = builtin_content_url_for_peer_with_route(listener, second_peer, |peer| {
        assert_eq!(peer, second_peer);
        Some("192.0.2.20".parse::<IpAddr>().unwrap())
    });
    assert_eq!(first_url.as_deref(), Some("http://192.0.2.10:40123"));
    assert_eq!(second_url.as_deref(), Some("http://192.0.2.20:40123"));
}

#[test]
fn external_url_is_advertised_verbatim() {
    let url = "http://content.example.invalid/qf/paks/?channel=stable";
    assert_eq!(
        content_http_url_for_peer(Some(url), None, addr("203.0.113.20:27960")),
        Some(url.to_owned())
    );
}

#[test]
fn builtin_listener_advertisement_supports_ipv4_and_ipv6() {
    assert_eq!(
        builtin_content_url_for_peer_with_route(
            addr("0.0.0.0:40123"),
            addr("198.51.100.10:27960"),
            |_| Some("192.0.2.10".parse().unwrap()),
        )
        .as_deref(),
        Some("http://192.0.2.10:40123")
    );
    assert_eq!(
        builtin_content_url_for_peer_with_route(
            addr("[::]:40123"),
            addr("[2001:db8::10]:27960"),
            |_| Some("2001:db8::20".parse().unwrap()),
        )
        .as_deref(),
        Some("http://[2001:db8::20]:40123")
    );
    assert_eq!(
        builtin_content_url_for_peer_with_route(addr("[::]:40123"), addr("[::1]:27960"), |_| None,)
            .as_deref(),
        Some("http://[::1]:40123")
    );
    assert_eq!(
        builtin_content_url_for_peer_with_route(
            addr("0.0.0.0:40123"),
            addr("127.0.0.1:27960"),
            |_| None,
        )
        .as_deref(),
        Some("http://127.0.0.1:40123")
    );
}

#[test]
fn explicit_unicast_listener_requires_matching_peer_family() {
    assert_eq!(
        builtin_content_url_for_peer_with_route(
            addr("192.0.2.10:40123"),
            addr("198.51.100.20:27960"),
            |_| panic!("route lookup is unnecessary for a unicast listener"),
        )
        .as_deref(),
        Some("http://192.0.2.10:40123")
    );
    assert_eq!(
        builtin_content_url_for_peer_with_route(
            addr("192.0.2.10:40123"),
            addr("[2001:db8::20]:27960"),
            |_| panic!("a different address family cannot reach this listener"),
        ),
        None
    );
}
