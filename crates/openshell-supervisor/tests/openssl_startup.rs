// SPDX-FileCopyrightText: Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! `main` selects system OpenSSL before anything else (own test executable:
//! the selection is process-global).

#[test]
fn startup_selects_system_openssl_for_every_crypto_path() {
    openshell_supervisor::install_crypto().unwrap();

    assert_eq!(
        openshell_crypto::default_context()
            .verify_posture(false)
            .unwrap()
            .backend,
        "openssl"
    );
    // The Rustls process default is what tonic, kube, sqlx, hyper-rustls and
    // reqwest pick up; the facade builders use the same provider.
    assert!(openshell_crypto::rustls_process_default_is_openssl());
    let client = rustls::ClientConfig::builder()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    assert!(openshell_crypto::is_openssl_tls_provider(
        client.crypto_provider()
    ));
    let facade = openshell_crypto::tls::try_client_builder()
        .unwrap()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth();
    assert!(openshell_crypto::is_openssl_tls_provider(
        facade.crypto_provider()
    ));
    // Idempotent.
    openshell_supervisor::install_crypto().unwrap();
}
