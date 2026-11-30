// SPDX-FileCopyrightText: Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! A foreign Rustls process provider installed before startup selection is a
//! conflict, never silently kept (own test executable: process-global state).

#![cfg(all(feature = "openssl", not(feature = "aws-lc")))]

use openshell_crypto::{CryptoError, OpenSsl, ProtocolBackend};

#[derive(Debug)]
struct ForeignRandom;
impl rustls::crypto::SecureRandom for ForeignRandom {
    fn fill(&self, buf: &mut [u8]) -> Result<(), rustls::crypto::GetRandomFailed> {
        buf.fill(4);
        Ok(())
    }
}
static FOREIGN_RANDOM: ForeignRandom = ForeignRandom;

#[test]
fn foreign_rustls_default_is_a_provider_conflict() {
    let mut foreign = OpenSsl.tls_provider();
    foreign.secure_random = &FOREIGN_RANDOM;
    foreign.install_default().unwrap();
    assert!(!openshell_crypto::rustls_process_default_is_openssl());
    assert_eq!(
        openshell_crypto::install_openssl_process_defaults(),
        Err(CryptoError::ProviderConflict)
    );
}
