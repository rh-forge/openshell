// SPDX-FileCopyrightText: Copyright (c) 2025-2026 NVIDIA CORPORATION & AFFILIATES. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! Resolution of policy binary paths through a sandbox's root filesystem.
//!
//! Policies name binaries by the path a user writes (e.g. `/usr/bin/python3`),
//! while the kernel reports the canonical executable (e.g.
//! `/usr/bin/python3.11`). Both policy engines resolve each authored path
//! through `/proc/<pid>/root/` with [`resolve_policy_binary`] once the
//! entrypoint process is known: YAML adds the target as another binary
//! entry, and Cedar exposes it in `context.binary_aliases`.
//!
//! A supervisor in its own container (separate PID and mount namespaces, as
//! with the Podman and Kubernetes isolation backends) cannot reach the
//! workload's `/proc/<pid>/root`. The driver then gives it a read-only view of
//! the workload image's root filesystem and the supervisor selects it with
//! [`set_workload_root`]; resolution walks symlinks under that root instead,
//! independent of any PID. Only paths in the image are resolved; paths that
//! exist only at runtime (installed into the container's writable layer) are
//! matched literally, as an absent candidate.
//!
//! [`compile_binary_glob`] builds the matcher the Rego rules apply to a YAML
//! binary glob, which Cedar reuses for `context.binary_globs`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static WORKLOAD_ROOT: OnceLock<PathBuf> = OnceLock::new();

/// Resolve policy binary symlinks under `root` (a read-only view of the
/// workload's root filesystem) instead of `/proc/<pid>/root`.
///
/// Process-wide and set once, at supervisor startup, before any policy engine
/// is built. Returns `false` when a different root was already selected.
pub fn set_workload_root(root: impl Into<PathBuf>) -> bool {
    let root = root.into();
    WORKLOAD_ROOT.get_or_init(|| root.clone()) == &root
}

/// The workload root selected with [`set_workload_root`], if any.
pub fn workload_root() -> Option<&'static Path> {
    WORKLOAD_ROOT.get().map(PathBuf::as_path)
}

/// Compiles a YAML binary glob as the Rego rules match it.
///
/// The rules call `glob.match(pattern, ["/"], path)`, which builds the glob
/// with a literal `/` separator: `*` stays within one path segment and `**`
/// spans segments only as a whole segment.
///
/// # Errors
///
/// Returns the `globset` error for a pattern that does not compile, which
/// fails Rego evaluation.
pub fn compile_binary_glob(pattern: &str) -> Result<globset::GlobMatcher, globset::Error> {
    Ok(globset::GlobBuilder::new(pattern)
        .literal_separator(true)
        .build()?
        .compile_matcher())
}

/// Normalize a path by resolving `.` and `..` components without touching
/// the filesystem. Only works correctly for absolute paths.
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                result.pop();
            }
            std::path::Component::CurDir => {}
            other => result.push(other),
        }
    }
    result
}

// Only the Linux resolver constructs the non-`Literal` variants; on other
// platforms the stub returns `Literal`, so the rest look dead there.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, PartialEq, Eq)]
pub enum BinaryResolution {
    /// Symlink resolved to a different canonical target — add it to policy.
    Resolved(String),
    /// Nothing to add: glob, pid 0, not a symlink, or already canonical.
    Literal,
    /// Candidate absent under an accessible process root — expected, quiet.
    Absent,
    /// The process root `/proc/<pid>/root` itself is unreachable (pid gone or
    /// denied) — actionable, and `CAP_SYS_PTRACE` guidance is relevant.
    Inaccessible(std::io::ErrorKind),
    /// The process root is reachable but the candidate path itself failed for a
    /// non-NotFound reason (a parent component is permission-denied, or the path
    /// forms a symlink loop) — actionable, but a target-path problem rather than
    /// a process-root one, so `CAP_SYS_PTRACE` guidance does not apply.
    CandidateInaccessible(std::io::ErrorKind),
    /// A component mid symlink-chain failed to resolve.
    ChainBroken(std::io::ErrorKind),
}

impl BinaryResolution {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub const fn classify_first_probe_error(kind: std::io::ErrorKind) -> Self {
        // Callers reach this only after confirming the process root is
        // reachable, so a non-NotFound failure here is specific to the
        // candidate path, not the process root.
        match kind {
            std::io::ErrorKind::NotFound => Self::Absent,
            _ => Self::CandidateInaccessible(kind),
        }
    }
}

/// Resolve a policy binary path through the container's root filesystem.
///
/// On Linux, `/proc/<pid>/root/` provides access to the container's mount
/// namespace. If the policy path is a symlink inside the container
/// (e.g., `/usr/bin/python3` → `/usr/bin/python3.11`), the canonical target is
/// returned as [`BinaryResolution::Resolved`]. The outcome is classified as:
/// - [`BinaryResolution::Literal`] — not on Linux, `entrypoint_pid` is 0
///   (container not yet started), the path contains glob characters, it is not
///   a symlink, or the resolved path equals the original.
/// - [`BinaryResolution::Absent`] — the candidate does not exist under an
///   otherwise reachable process root (expected; the caller logs it quietly).
/// - [`BinaryResolution::Inaccessible`] — `/proc/<pid>/root` itself is
///   unreachable (pid gone or access denied).
/// - [`BinaryResolution::CandidateInaccessible`] — the process root is
///   reachable but the candidate path failed for a non-NotFound reason.
/// - [`BinaryResolution::ChainBroken`] — a component mid symlink-chain failed,
///   or the chain forms a cycle / exceeds the kernel symlink limit.
///
/// When a workload root was selected with [`set_workload_root`], the walk
/// runs under that root and `entrypoint_pid` is ignored.
#[cfg(target_os = "linux")]
pub fn resolve_binary_in_container(policy_path: &str, entrypoint_pid: u32) -> BinaryResolution {
    if policy_path.contains('*') {
        return BinaryResolution::Literal;
    }
    if let Some(root) = workload_root() {
        return resolve_binary_under_root(policy_path, root);
    }
    if entrypoint_pid == 0 {
        return BinaryResolution::Literal;
    }
    resolve_binary_under_root(
        policy_path,
        Path::new(&format!("/proc/{entrypoint_pid}/root")),
    )
}

/// Resolve `policy_path` by walking its symlink chain under `root`, a view of
/// the workload's root filesystem (`/proc/<pid>/root` or a mounted image).
///
/// Absolute symlink targets are interpreted inside the workload namespace,
/// so they are re-rooted under `root` rather than followed on the host.
#[cfg(target_os = "linux")]
pub fn resolve_binary_under_root(policy_path: &str, root: &Path) -> BinaryResolution {
    if policy_path.contains('*') || !policy_path.starts_with('/') {
        return BinaryResolution::Literal;
    }
    let root = root.to_string_lossy();

    // Confirm the process root itself is reachable before probing candidates.
    // A leaf `ENOENT` (absent candidate) and an unreachable process root
    // (pid gone -> `ENOENT`, or denied -> `EACCES`) are indistinguishable at
    // the leaf path, so check the root first. Any failure here is an access
    // problem, not an absent candidate, and must stay actionable.
    if let Err(e) = std::fs::metadata(&*root) {
        return BinaryResolution::Inaccessible(e.kind());
    }

    // Walk the symlink chain inside the container filesystem using
    // read_link rather than canonicalize. canonicalize resolves
    // /proc/<pid>/root itself (a kernel pseudo-symlink to /) which
    // strips the prefix we need. read_link only reads the target of
    // the specified symlink, keeping us in the container's namespace.
    let mut resolved = PathBuf::from(policy_path);

    // Set once the walk reaches a real (non-symlink) target or a terminal
    // dead end. If the iteration cap is hit while every component is still a
    // symlink, this stays false and the chain is treated as broken.
    let mut reached_target = false;

    // Linux SYMLOOP_MAX is 40; stop before infinite loops
    for _ in 0..40 {
        let container_path = format!("{root}{}", resolved.display());

        tracing::debug!(
            "Symlink resolution: probing container_path={container_path} for policy_path={policy_path} root={root}"
        );

        let meta = match std::fs::symlink_metadata(&container_path) {
            Ok(m) => m,
            Err(e) => {
                // First iteration is the original policy path: an absent
                // candidate (NotFound) is expected, any other error means the
                // process root itself is unreachable. Later iterations are
                // chain components, so a failure there is a broken symlink
                // chain. Classify without logging; the caller emits the log at
                // the appropriate level.
                if resolved.as_os_str() == policy_path {
                    // The up-front root check and this probe are separate
                    // syscalls; if the process exited in between, the whole
                    // `/proc/<pid>` tree is gone and the leaf probe also
                    // reports NotFound. Re-check the root so a vanished process
                    // stays classified as Inaccessible (actionable) rather than
                    // being masked as an absent candidate (quiet).
                    if e.kind() == std::io::ErrorKind::NotFound
                        && let Err(root_error) = std::fs::metadata(&*root)
                    {
                        return BinaryResolution::Inaccessible(root_error.kind());
                    }
                    return BinaryResolution::classify_first_probe_error(e.kind());
                }
                return BinaryResolution::ChainBroken(e.kind());
            }
        };

        if !meta.file_type().is_symlink() {
            // Reached a non-symlink — this is the final resolved target
            reached_target = true;
            break;
        }

        let target = match std::fs::read_link(&container_path) {
            Ok(t) => t,
            // A symlink whose target can't be read is a broken chain; the
            // caller logs it.
            Err(e) => return BinaryResolution::ChainBroken(e.kind()),
        };

        if target.is_absolute() {
            resolved = target;
        } else if let Some(parent) = resolved.parent() {
            // Relative symlink: resolve against the containing directory
            // e.g., /usr/bin/python3 -> python3.11 becomes /usr/bin/python3.11
            resolved = normalize_path(&parent.join(&target));
        } else {
            // No parent to resolve a relative target against — terminal.
            reached_target = true;
            break;
        }
    }

    if !reached_target {
        // The cap was exhausted while following symlinks. Linux SYMLOOP_MAX is
        // 40, so a chain of exactly 40 symlinks ending at a real file is still
        // valid — after the 40th hop `resolved` may already point at that file.
        // Inspect it once more without following another link: a non-symlink is
        // the valid final target (fall through to the Literal/Resolved logic
        // below), while another symlink (or an error) is a genuine cycle
        // (a -> b -> a) or a chain deeper than the kernel allows. read_link
        // resolves one hop at a time, so the kernel never surfaces ELOOP; treat
        // those as a broken chain so the caller logs it and matches literally.
        let container_path = format!("{root}{}", resolved.display());

        match std::fs::symlink_metadata(&container_path) {
            Ok(meta) if !meta.file_type().is_symlink() => {}
            Ok(_) => {
                return BinaryResolution::ChainBroken(
                    std::io::Error::from_raw_os_error(libc::ELOOP).kind(),
                );
            }
            Err(e) => return BinaryResolution::ChainBroken(e.kind()),
        }
    }

    let resolved_str = resolved.to_string_lossy().into_owned();

    if resolved_str == policy_path {
        BinaryResolution::Literal
    } else {
        // The caller logs the resolution at info level.
        BinaryResolution::Resolved(resolved_str)
    }
}

#[cfg(not(target_os = "linux"))]
pub fn resolve_binary_in_container(_policy_path: &str, _entrypoint_pid: u32) -> BinaryResolution {
    BinaryResolution::Literal
}

#[cfg(not(target_os = "linux"))]
pub fn resolve_binary_under_root(_policy_path: &str, _root: &Path) -> BinaryResolution {
    BinaryResolution::Literal
}

/// Resolves a policy binary path through the container's root filesystem
/// and logs the outcome.
///
/// Returns the canonical target when `policy_path` is a symlink inside the
/// container that resolves to a different path, which YAML adds as another
/// binary entry; see [`resolve_binary_in_container`]. A Cedar sandbox
/// resolves the paths its policies test in `context.binary_aliases` with
/// this same function.
pub fn resolve_policy_binary(policy_path: &str, entrypoint_pid: u32) -> Option<String> {
    let resolution = resolve_binary_in_container(policy_path, entrypoint_pid);
    if let Some(root) = workload_root() {
        log_workload_root_resolution(policy_path, root, &resolution);
        return match resolution {
            BinaryResolution::Resolved(resolved) => Some(resolved),
            _ => None,
        };
    }
    match resolution {
        BinaryResolution::Resolved(resolved) => {
            tracing::info!(
                "Resolved policy binary symlink: original={policy_path} resolved={resolved} pid={entrypoint_pid}"
            );
            return Some(resolved);
        }
        BinaryResolution::Absent => {
            tracing::debug!(
                "Policy binary candidate not present in container: path={policy_path} pid={entrypoint_pid}. Matched literally."
            );
        }
        BinaryResolution::Inaccessible(kind) => {
            tracing::warn!(
                "Cannot access container filesystem for symlink resolution: path={policy_path} pid={entrypoint_pid} \
                error_kind={kind:?}. Binary paths in policy will be matched literally. \
                If this binary is a symlink (e.g., /usr/bin/python3 -> python3.11), \
                use the canonical path instead, or run with CAP_SYS_PTRACE."
            );
        }
        BinaryResolution::CandidateInaccessible(kind) => {
            tracing::warn!(
                "Cannot access policy binary candidate path: path={policy_path} pid={entrypoint_pid} \
                error_kind={kind:?}. Binary path will be matched literally. \
                A parent component is permission-denied or the path forms a symlink loop; \
                the process root itself is reachable."
            );
        }
        BinaryResolution::ChainBroken(kind) => {
            tracing::warn!(
                "Symlink chain broken during resolution: path={policy_path} pid={entrypoint_pid} error_kind={kind:?}. \
                Matched by original path only."
            );
        }
        BinaryResolution::Literal => {}
    }
    None
}

fn log_workload_root_resolution(policy_path: &str, root: &Path, resolution: &BinaryResolution) {
    let root = root.display();
    match resolution {
        BinaryResolution::Resolved(resolved) => tracing::info!(
            "Resolved policy binary symlink: original={policy_path} resolved={resolved} workload_root={root}"
        ),
        BinaryResolution::Absent => tracing::debug!(
            "Policy binary candidate not present in workload image: path={policy_path} workload_root={root}. Matched literally."
        ),
        BinaryResolution::Inaccessible(kind) => tracing::warn!(
            "Cannot access workload root filesystem for symlink resolution: path={policy_path} workload_root={root} \
            error_kind={kind:?}. Binary paths in policy will be matched literally; \
            use the canonical path (readlink -f inside the sandbox)."
        ),
        BinaryResolution::CandidateInaccessible(kind) | BinaryResolution::ChainBroken(kind) => {
            tracing::warn!(
                "Policy binary symlink did not resolve in workload image: path={policy_path} workload_root={root} \
                error_kind={kind:?}. Matched by original path only."
            );
        }
        BinaryResolution::Literal => {}
    }
}

#[cfg(all(test, target_os = "linux"))]
mod workload_root_tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A workload image root: `usr/bin/node -> node-26` (relative),
    /// `usr/local/bin/python3 -> /usr/bin/python3.12` (absolute, in the
    /// workload namespace), and a two-hop chain.
    fn image_root() -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("usr/bin");
        let local = root.path().join("usr/local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(bin.join("node-26"), b"node").unwrap();
        std::fs::write(bin.join("python3.12"), b"python").unwrap();
        symlink("node-26", bin.join("node")).unwrap();
        symlink("/usr/bin/python3.12", local.join("python3")).unwrap();
        symlink("../../bin/node", local.join("nodejs")).unwrap();
        symlink("missing-target", bin.join("dangling")).unwrap();
        root
    }

    #[test]
    fn relative_symlink_resolves_inside_the_image() {
        let root = image_root();
        assert_eq!(
            resolve_binary_under_root("/usr/bin/node", root.path()),
            BinaryResolution::Resolved("/usr/bin/node-26".into())
        );
    }

    #[test]
    fn absolute_symlink_is_rerooted_not_followed_on_the_host() {
        let root = image_root();
        // `/usr/bin/python3.12` exists only under the image root.
        assert_eq!(
            resolve_binary_under_root("/usr/local/bin/python3", root.path()),
            BinaryResolution::Resolved("/usr/bin/python3.12".into())
        );
    }

    #[test]
    fn chains_resolve_to_the_final_target() {
        let root = image_root();
        assert_eq!(
            resolve_binary_under_root("/usr/local/bin/nodejs", root.path()),
            BinaryResolution::Resolved("/usr/bin/node-26".into())
        );
    }

    #[test]
    fn canonical_globbed_absent_and_broken_paths_stay_literal() {
        let root = image_root();
        assert_eq!(
            resolve_binary_under_root("/usr/bin/node-26", root.path()),
            BinaryResolution::Literal
        );
        assert_eq!(
            resolve_binary_under_root("/usr/bin/*", root.path()),
            BinaryResolution::Literal
        );
        assert_eq!(
            resolve_binary_under_root("/opt/runtime-only/tool", root.path()),
            BinaryResolution::Absent
        );
        assert!(matches!(
            resolve_binary_under_root("/usr/bin/dangling", root.path()),
            BinaryResolution::ChainBroken(_)
        ));
        assert!(matches!(
            resolve_binary_under_root("/usr/bin/node", &root.path().join("no-such-root")),
            BinaryResolution::Inaccessible(_)
        ));
    }
}
