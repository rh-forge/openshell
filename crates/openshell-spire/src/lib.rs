// SPDX-FileCopyrightText: Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! Gateway-owned sandbox identities obtained through the SPIFFE Broker API.

mod broker;

/// Offline JWT-SVID validation against a set of SPIFFE JWT bundles.
///
/// Same policy as `spiffe::JwtSvid::parse_and_validate`, but the signature is
/// checked through `openshell-crypto`'s jsonwebtoken provider (system OpenSSL)
/// instead of a `spiffe` `jwt-verify-*` backend (AWS-LC or RustCrypto): the
/// SPIFFE header/claim shape (`typ`, SPIFFE `alg` set, `kid`, SPIFFE ID `sub`,
/// `exp`) is checked by the untrusted parse; the authority named by `kid` must
/// be in the bundle of the subject's trust domain and verify the signature,
/// with `exp` (no leeway) and `aud` enforced. Returns `None` on any failure.
#[must_use]
pub fn verify_jwt_svid(
    token: &str,
    bundles: &spiffe::JwtBundleSet,
    audience: &str,
) -> Option<spiffe::JwtSvid> {
    let untrusted: spiffe::JwtSvid = token.parse().ok()?;
    let bundle = bundles.get(untrusted.spiffe_id().trust_domain())?;
    let authority = bundle.find_jwt_authority(untrusted.key_id())?;
    let header = jsonwebtoken::decode_header(token).ok()?;
    let jwk: jsonwebtoken::jwk::Jwk = serde_json::from_slice(authority.jwk_json()).ok()?;
    let key = jsonwebtoken::DecodingKey::from_jwk(&jwk).ok()?;
    let mut validation = jsonwebtoken::Validation::new(header.alg);
    validation.validate_exp = true;
    validation.leeway = 0;
    validation.set_required_spec_claims(&["exp", "sub", "aud"]);
    validation.set_audience(&[audience]);
    openshell_crypto::jwt::decode::<serde_json::Value>(token, &key, &validation).ok()?;
    Some(untrusted)
}

use openshell_core::config::SpiffeBrokerConfig;
use openshell_core::token_grant_failure::{
    TokenGrantFailure, TokenGrantFailureKind, TokenGrantStage,
};
use openshell_spiffe::{SandboxIdentityProvider, SandboxJwtSvid, SandboxSpiffeIdPrefix};

/// SPIRE Broker API adapter. Each acquisition gets current Workload API
/// credentials and verifies an exact sandbox identity and audience.
#[derive(Debug)]
pub struct SpireSandboxIdentity {
    config: SpiffeBrokerConfig,
    prefix: SandboxSpiffeIdPrefix,
    endpoint: String,
}

impl SpireSandboxIdentity {
    /// Parse the stable identity prefix; startup also validates the transport.
    ///
    /// # Errors
    /// Rejects an invalid SPIFFE ID prefix or missing/invalid node address.
    pub fn new(config: &SpiffeBrokerConfig) -> Result<Self, String> {
        Ok(Self {
            config: config.clone(),
            prefix: SandboxSpiffeIdPrefix::parse(&config.spiffe_id_prefix)?,
            endpoint: config
                .endpoint_for_node(std::env::var("OPENSHELL_NODE_IP").ok().as_deref())?,
        })
    }
}

#[async_trait::async_trait]
impl SandboxIdentityProvider for SpireSandboxIdentity {
    type Error = TokenGrantFailure;

    async fn fetch_jwt_svid(
        &self,
        gateway_id: &str,
        sandbox_id: &str,
        audience: &str,
        runtime_identity: &str,
    ) -> Result<SandboxJwtSvid, TokenGrantFailure> {
        let expected = self
            .prefix
            .sandbox_spiffe_id(gateway_id, sandbox_id)
            .map_err(|_| configuration_failure())?;
        broker::fetch(
            &self.config,
            &self.endpoint,
            runtime_identity,
            &expected,
            audience,
        )
        .await
    }
}

fn configuration_failure() -> TokenGrantFailure {
    TokenGrantFailure::new(
        TokenGrantFailureKind::Configuration,
        TokenGrantStage::Configuration,
    )
}
fn identity_rejected() -> TokenGrantFailure {
    TokenGrantFailure::new(
        TokenGrantFailureKind::WorkloadIdentityRejected,
        TokenGrantStage::WorkloadIdentity,
    )
}
