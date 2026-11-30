// SPDX-FileCopyrightText: Copyright (c) 2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! A supervisor in its own container resolves policy binary symlinks against
//! the mounted workload image root (own test executable: the root is
//! process-global).

#![cfg(target_os = "linux")]

use openshell_core::proto::{NetworkBinary, NetworkEndpoint, NetworkPolicyRule};
use openshell_policy_runtime_interface::binary_resolution::set_workload_root;
use openshell_supervisor_network::opa::OpaEngine;
use openshell_supervisor_network::policy_types::NetworkInput;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

fn input(binary: &str) -> NetworkInput {
    NetworkInput {
        host: "registry.npmjs.org".into(),
        port: 443,
        binary_path: PathBuf::from(binary),
        binary_sha256: "unused".into(),
        ancestors: vec![],
        cmdline_paths: vec![],
    }
}

#[test]
fn policy_symlink_matches_the_canonical_binary_in_the_workload_image() {
    // Workload image: /usr/bin/node -> node-26 (the "node-26" deployment case).
    let image = tempfile::tempdir().unwrap();
    let bin = image.path().join("usr/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("node-26"), b"node").unwrap();
    symlink("node-26", bin.join("node")).unwrap();

    let mut policy = openshell_policy::restrictive_default_policy();
    policy.network_policies.insert(
        "npm".into(),
        NetworkPolicyRule {
            name: "npm".into(),
            endpoints: vec![NetworkEndpoint {
                host: "registry.npmjs.org".into(),
                port: 443,
                ..Default::default()
            }],
            binaries: vec![NetworkBinary {
                path: "/usr/bin/node".into(),
            }],
        },
    );

    // Without a workload root (separate supervisor, pid 0) the canonical
    // binary the sandbox reports does not match.
    let literal = OpaEngine::from_proto_with_pid(&policy, 0).unwrap();
    assert!(
        !literal
            .evaluate_network(&input("/usr/bin/node-26"))
            .unwrap()
            .allowed
    );

    assert!(set_workload_root(image.path()));
    let resolved = OpaEngine::from_proto_with_pid(&policy, 0).unwrap();
    assert!(
        resolved
            .evaluate_network(&input("/usr/bin/node-26"))
            .unwrap()
            .allowed
    );
    // The authored path keeps matching, unrelated binaries stay denied.
    assert!(
        resolved
            .evaluate_network(&input("/usr/bin/node"))
            .unwrap()
            .allowed
    );
    assert!(
        !resolved
            .evaluate_network(&input("/usr/bin/curl"))
            .unwrap()
            .allowed
    );

    // Live policy reloads (pid 0 in the separate-supervisor topology) resolve too.
    literal.reload_from_proto_with_pid(&policy, 0).unwrap();
    assert!(
        literal
            .evaluate_network(&input("/usr/bin/node-26"))
            .unwrap()
            .allowed
    );
}
