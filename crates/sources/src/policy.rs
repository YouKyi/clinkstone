use std::{
    env,
    fs::File,
    io::{self, Read},
    net::IpAddr,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::Arc,
};
use tokio_rustls::rustls::{
    RootCertStore,
    pki_types::{CertificateDer, pem::PemObject},
};

/// Apply to each DNS response, then connect the socket to that precise address.
/// The exceptions name a whole host, without scheme, port or wildcard.
pub fn address_allowed(host: &str, ip: IpAddr, allowed_hosts: &[String]) -> bool {
    if !host.is_empty() && allowed_hosts.iter().any(|h| h.eq_ignore_ascii_case(host)) {
        return true;
    }
    // IANA registries of special addresses. In IPv6, limiting to global unicast
    // also rules out IPv4-mapped, NAT64, site addresses and future zones.
    match ip {
        IpAddr::V4(v) => !matches!(
            v.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 31, 196, _]
                | [192, 52, 193, _]
                | [192, 88, 99, _]
                | [192, 168, ..]
                | [192, 175, 48, _]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
        ),
        IpAddr::V6(v) => {
            let parts = v.segments();
            (0x2000..=0x3fff).contains(&parts[0])
                && !matches!(
                    parts,
                    [0x2001, 0..=0x1ff | 0xdb8, ..]
                        | [0x2002, ..]
                        | [0x2620, 0x4f, 0x8000, ..]
                        | [0x3fff, 0..=0xfff, ..]
                )
        }
    }
}

/// To be built only once at startup and shared between HTTP and voice.
pub fn tls_roots() -> io::Result<Arc<RootCertStore>> {
    let mut store = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(path) = env::var_os("SSL_CERT_FILE") {
        add_pem(&mut store, Path::new(&path)).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("SSL_CERT_FILE unreadable or invalid: {e}"),
            )
        })?;
    }
    Ok(Arc::new(store))
}

fn add_pem(store: &mut RootCertStore, path: &Path) -> io::Result<()> {
    const MAX_PEM: u64 = 4 << 20;
    let file = File::options()
        .read(true)
        .custom_flags(rustix::fs::OFlags::NONBLOCK.bits() as i32)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("regular file required"));
    }
    let mut data = Vec::new();
    file.take(MAX_PEM + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_PEM {
        return Err(io::Error::other("PEM file too large"));
    }
    let before = store.len();
    for cert in CertificateDer::pem_slice_iter(&data) {
        store
            .add(cert.map_err(io::Error::other)?)
            .map_err(io::Error::other)?;
    }
    if before == store.len() {
        return Err(io::Error::other("no PEM certificate"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn special_addresses_and_exact_exceptions() {
        let exceptions = ["site.test".to_owned()];
        for input in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.31.255.255",
            "192.168.0.1",
            "192.0.2.7",
            "192.88.99.1",
            "198.18.0.0",
            "198.51.100.8",
            "203.0.113.1",
            "224.1.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:10.0.0.1",
            "::ffff:1.1.1.1",
            "64:ff9b::a00:1",
            "2001::a",
            "2001:db8::1",
            "2002:7f00:1::",
            "3fff::1",
            "fd00::1",
            "fe80::a",
            "fec0::a",
            "ff02::1",
        ] {
            let ip = input.parse().expect("witness address");
            assert!(!address_allowed("x.site.test", ip, &exceptions), "{input}");
            assert!(address_allowed("SITE.test", ip, &exceptions));
        }
        for input in ["1.1.1.1", "2606:4700:4700::1111"] {
            assert!(address_allowed(
                "site.test",
                input.parse().expect("IP"),
                &[]
            ));
        }
    }
    #[test]
    #[ignore = "crates/sources/check provides the PEM files"]
    fn empty_bundle() {
        let mut roots = RootCertStore::empty();
        assert!(add_pem(&mut roots, Path::new("/work/empty.pem")).is_err());
        add_pem(&mut roots, Path::new("/work/ca.pem")).expect("CA");
        assert_eq!(roots.len(), 1);
    }
    #[test]
    fn invalid_bundle() {
        let mut roots = RootCertStore::empty();
        assert!(add_pem(&mut roots, Path::new("Cargo.toml")).is_err());
        assert!(add_pem(&mut roots, Path::new("absent.pem")).is_err());
    }
}
