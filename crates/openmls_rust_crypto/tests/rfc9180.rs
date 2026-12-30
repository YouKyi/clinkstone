use openmls_rust_crypto::RustCrypto;
use openmls_traits::{
    crypto::OpenMlsCrypto,
    types::{Ciphersuite, CryptoError, HpkeCiphertext},
};

const SUITE: Ciphersuite = Ciphersuite::MLS_128_DHKEMP256_AES128GCM_SHA256_P256;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("RFC 9180 vector"))
        .collect()
}

// RFC 9180, A.3.1, Base mode. OpenMLS uses a new context for each send.
#[test]
fn rfc9180_a3_1() -> Result<(), CryptoError> {
    let p = RustCrypto::default();
    let pair = p.derive_hpke_keypair(
        SUITE.hpke_config(),
        &hex("668b37171f1072f3cf12ea8a236a45df23fc13b82af3609ad1e354f6ef817550"),
    )?;
    assert_eq!(
        &*pair.private,
        hex("f3ce7fdae57e1a310d87f1ebbde6f328be0a99cdbcadf4d6589cf29de4b8ffd2")
    );
    assert_eq!(
        pair.public,
        hex(
            "04fe8c19ce0905191ebc298a9245792531f26f0cece2460639e8bc39cb7f706a826a779b4cf969b8a0e539c7f62fb3d30ad6aa8f80e30f1d128aafd68a2ce72ea0"
        )
    );
    let enc = hex(
        "04a92719c6195d5085104f469a8b9814d5838ff72b60501e2c4466e5e67b325ac98536d7b61a1af4b78e5b7f951c0900be863c403ce65c9bfcb9382657222d18c4",
    );
    let info = b"Ode on a Grecian Urn";
    let input = HpkeCiphertext {
        kem_output: enc.clone().into(),
        ciphertext: hex(
            "5ad590bb8baa577f8619db35a36311226a896e7342a6d836d8b7bcd2f20b6c7f9076ac232e3ab2523f39513434",
        ).into(),
    };
    assert_eq!(
        p.hpke_open(SUITE.hpke_config(), &input, &pair.private, info, b"Count-0")?,
        b"Beauty is truth, truth beauty"
    );
    assert_eq!(
        p.hpke_open(SUITE.hpke_config(), &input, &pair.private, info, b"Count-1"),
        Err(CryptoError::HpkeDecryptionError)
    );
    for (context, expected) in [
        (
            &b""[..],
            "5e9bc3d236e1911d95e65b576a8a86d478fb827e8bdfe77b741b289890490d4d",
        ),
        (
            b"\x00",
            "6cff87658931bda83dc857e6353efe4987a201b849658d9b047aab4cf216e796",
        ),
        (
            b"TestContext",
            "d8f1ea7942adbba7412c6d431c62d01371ea476b823eb697e1f6e6cae1dab85a",
        ),
    ] {
        let secret = p.hpke_setup_receiver_and_export(
            SUITE.hpke_config(),
            &enc,
            &pair.private,
            info,
            context,
            32,
        )?;
        assert_eq!(&*secret, hex(expected));
    }
    Ok(())
}

#[test]
fn only_dave() -> Result<(), CryptoError> {
    let p = RustCrypto::default();
    assert_eq!(p.supported_ciphersuites(), [SUITE]);
    let other = Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519;
    assert_eq!(p.supports(other), Err(CryptoError::UnsupportedCiphersuite));
    assert_eq!(
        p.derive_hpke_keypair(other.hpke_config(), &[0; 32])
            .unwrap_err(),
        CryptoError::UnsupportedCiphersuite
    );
    let pair = p.derive_hpke_keypair(SUITE.hpke_config(), &[17; 32])?;
    let ct = p.hpke_seal(SUITE.hpke_config(), &pair.public, b"info", b"aad", b"MLS")?;
    assert_eq!(
        p.hpke_open(SUITE.hpke_config(), &ct, &pair.private, b"info", b"aad")?,
        b"MLS"
    );
    let (enc, secret) =
        p.hpke_setup_sender_and_export(SUITE.hpke_config(), &pair.public, b"i", b"x", 16)?;
    let received =
        p.hpke_setup_receiver_and_export(SUITE.hpke_config(), &enc, &pair.private, b"i", b"x", 16)?;
    assert_eq!(&*secret, &*received);
    assert!(
        p.hpke_seal(SUITE.hpke_config(), &pair.public, &[0; 65536], b"", b"")
            .is_err()
    );
    Ok(())
}
