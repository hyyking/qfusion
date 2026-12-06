use super::*;

#[test]
fn global_limit_rejects_seventeenth_connection_across_ips() {
    let limiter = Arc::new(Limiter {
        state: Mutex::new(LimiterState::default()),
    });
    let mut guards = Vec::new();
    for host in 1..=16 {
        let ip = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, host));
        guards.push(
            limiter
                .acquire(ip)
                .expect("connection is under the global cap"),
        );
    }

    let seventeenth_ip = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 1, 1));
    assert!(limiter.acquire(seventeenth_ip).is_none());

    drop(guards);
    assert!(limiter.acquire(seventeenth_ip).is_some());
}
