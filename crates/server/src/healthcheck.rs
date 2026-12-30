//! TCP probe, without shell or password over the network.
use crate::Config;
use std::{net::IpAddr, time::Duration};
use tokio::{net::TcpStream, time::timeout};

pub(super) fn address(configured: &str) -> &str {
    match configured.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) if ip.is_unspecified() => "127.0.0.1",
        Ok(IpAddr::V6(ip)) if ip.is_unspecified() => "::1",
        _ => configured,
    }
}

pub async fn ready() -> bool {
    timeout(Duration::from_secs(4), async {
        let Ok(cfg) = Config::load().await else {
            return false;
        };
        TcpStream::connect((address(&cfg.address), cfg.port))
            .await
            .is_ok()
    })
    .await
    .unwrap_or(false)
}

#[test]
fn wildcard_listeners() {
    assert_eq!(address("0.0.0.0"), "127.0.0.1");
    assert_eq!(address("::"), "::1");
    assert_eq!(address("127.0.0.2"), "127.0.0.2");
}
