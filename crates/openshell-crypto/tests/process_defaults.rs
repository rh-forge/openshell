// SPDX-FileCopyrightText: Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! Process startup selection used by every Forge binary (own test executable:
//! the selection is process-global).

#![cfg(all(feature = "openssl", not(feature = "aws-lc")))]

mod common;

use common::handshake;
use openshell_crypto::{pki, tls};

#[test]
fn startup_selects_openssl_for_facade_rustls_and_jwt() {
    openshell_crypto::install_openssl_process_defaults().unwrap();
    // Idempotent: a second call (or a library calling it again) succeeds.
    openshell_crypto::install_openssl_process_defaults().unwrap();

    assert_eq!(
        openshell_crypto::default_context()
            .verify_posture(false)
            .unwrap()
            .backend,
        "openssl"
    );
    assert!(openshell_crypto::rustls_process_default_is_openssl());
    assert!(openshell_crypto::is_openssl_tls_provider(
        &tls::configuration_provider()
    ));

    // Dependency-owned clients (tonic, kube, sqlx, hyper-rustls, reqwest)
    // build their configs from the Rustls process default, not the facade.
    let ca_key = pki::generate_keypair().unwrap();
    let mut ca_params = rcgen::CertificateParams::default();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca = pki::self_signed(ca_params, &ca_key).unwrap();
    let leaf_key = pki::generate_keypair().unwrap();
    let leaf = pki::signed_by(
        rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap(),
        &leaf_key,
        &ca,
        &ca_key,
    )
    .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let client = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    assert!(openshell_crypto::is_openssl_tls_provider(
        client.crypto_provider()
    ));
    let server = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(leaf_key.serialize_der().unwrap().into()),
        )
        .unwrap();
    let (client, _) = handshake(client, server, "localhost").unwrap();
    assert!(client.negotiated_cipher_suite().is_some());

    // JWT signing and verification run on the installed OpenSSL provider.
    let jwt_key = pki::generate_jwt_keypair().unwrap();
    let signing =
        jsonwebtoken::EncodingKey::from_ed_pem(jwt_key.serialize_pem().unwrap().as_bytes())
            .unwrap();
    let verifying =
        jsonwebtoken::DecodingKey::from_ed_pem(jwt_key.public_key_pem().as_bytes()).unwrap();
    let claims = serde_json::json!({"sub": "sandbox", "exp": 4_000_000_000_u64});
    let token = jsonwebtoken::encode(
        &jsonwebtoken::Header::new(jsonwebtoken::Algorithm::EdDSA),
        &claims,
        &signing,
    )
    .unwrap();
    let mut validation = jsonwebtoken::Validation::new(jsonwebtoken::Algorithm::EdDSA);
    validation.required_spec_claims.clear();
    let decoded =
        jsonwebtoken::decode::<serde_json::Value>(&token, &verifying, &validation).unwrap();
    assert_eq!(decoded.claims, claims);
}
