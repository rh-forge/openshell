// SPDX-FileCopyrightText: Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! AWS SDK HTTP client over the selected Rustls provider.
//!
//! The SDK's `default-https-client` is rustls-on-AWS-LC, and its only
//! provider-agnostic mode is behind the `aws_sdk_unstable` cfg. This adapter
//! sends SDK requests through `reqwest` (Rustls without a built-in provider),
//! so TLS uses the process provider that `openshell-crypto` installed (system
//! OpenSSL in the Forge build) and native trust roots.

use aws_smithy_runtime_api::client::http::{
    HttpClient, HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpClient,
    SharedHttpConnector,
};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use aws_smithy_runtime_api::client::result::ConnectorError;
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_types::body::SdkBody;

/// HTTP client for `aws_config::ConfigLoader::http_client`.
pub fn client() -> SharedHttpClient {
    SharedHttpClient::new(ReqwestHttpClient)
}

#[derive(Debug, Clone, Copy)]
struct ReqwestHttpClient;

impl HttpClient for ReqwestHttpClient {
    fn http_connector(
        &self,
        settings: &HttpConnectorSettings,
        _components: &RuntimeComponents,
    ) -> SharedHttpConnector {
        openshell_crypto::tls::ensure_default_provider();
        let mut builder = reqwest::Client::builder();
        if let Some(timeout) = settings.connect_timeout() {
            builder = builder.connect_timeout(timeout);
        }
        if let Some(timeout) = settings.read_timeout() {
            builder = builder.read_timeout(timeout);
        }
        SharedHttpConnector::new(ReqwestConnector {
            client: builder.build().map_err(|error| error.to_string()),
        })
    }
}

#[derive(Debug)]
struct ReqwestConnector {
    client: Result<reqwest::Client, String>,
}

impl HttpConnector for ReqwestConnector {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let client = self.client.clone();
        HttpConnectorFuture::new(async move {
            let client = client.map_err(|error| ConnectorError::user(error.into()))?;
            let request = request
                .try_into_http1x()
                .map_err(|error| ConnectorError::user(error.into()))?;
            let (parts, body) = request.into_parts();
            // SDK operations used here (STS, credential providers) send
            // in-memory bodies; a streaming body is a caller error.
            let body = body
                .bytes()
                .ok_or_else(|| {
                    ConnectorError::user("streaming request bodies are unsupported".into())
                })?
                .to_vec();
            let response = client
                .request(parts.method, parts.uri.to_string())
                .headers(parts.headers)
                .body(body)
                .send()
                .await
                .map_err(classify)?;
            let status = response.status();
            let headers = response.headers().clone();
            let body = response.bytes().await.map_err(classify)?;
            let mut converted = http::Response::new(SdkBody::from(body));
            *converted.status_mut() = status;
            *converted.headers_mut() = headers;
            HttpResponse::try_from(converted)
                .map_err(|error| ConnectorError::other(error.into(), None))
        })
    }
}

fn classify(error: reqwest::Error) -> ConnectorError {
    if error.is_timeout() {
        ConnectorError::timeout(error.into())
    } else if error.is_connect() || error.is_request() || error.is_body() {
        ConnectorError::io(error.into())
    } else {
        ConnectorError::other(error.into(), None)
    }
}
