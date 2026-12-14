// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Concrete facade factories for local filesystem adapters.

use std::path::Path;

use qubit_atomic::atomic::primitive::AtomicU64;
use qubit_fs::FileSystem;
use qubit_fs::Path as LogicalPath;
use qubit_fs::error::FsOperation;
use qubit_fs::error::FsResult;
use qubit_fs::metadata::FileSystemId;
use qubit_local_files as native_files;
#[cfg(feature = "registry")]
use qubit_spi::ProviderId;

use crate::LocalResourcePolicy;
use crate::LocalTempCleanupControl;
use crate::spi::LocalFileSystemSpi;

/// Monotonic process-local suffix for generated rooted filesystem identities.
static ROOTED_COUNTER: AtomicU64 = AtomicU64::const_new(0);

/// Factory for concrete host and rooted local filesystem facades.
///
/// # Examples
///
/// ```
/// use qubit_fs_local::{LocalFileSystems, LocalResourcePolicy};
///
/// let filesystem = LocalFileSystems::host(LocalResourcePolicy::standard())?;
/// assert_eq!(filesystem.properties().info().id().as_str(), "local-host");
/// # Ok::<(), qubit_fs::error::FsError>(())
/// ```
pub enum LocalFileSystems {}

impl LocalFileSystems {
    /// Creates a filesystem in the process host namespace.
    ///
    /// This does not snapshot the process working directory. Host paths passed
    /// to this adapter must be absolute logical paths.
    ///
    /// # Parameters
    ///
    /// - `policy`: Resource ceilings for local operations.
    ///
    /// # Returns
    ///
    /// A concrete synchronous filesystem using the process host namespace.
    ///
    /// # Examples
    ///
    /// ```
    /// use qubit_fs_local::{LocalFileSystems, LocalResourcePolicy};
    ///
    /// let filesystem = LocalFileSystems::host(LocalResourcePolicy::standard())?;
    /// assert_eq!(filesystem.properties().info().id().as_str(), "local-host");
    /// # Ok::<(), qubit_fs::error::FsError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error if native host construction fails, or if the resource
    /// policy and portable filesystem properties cannot be assembled. The
    /// current native host constructor is infallible; its result type is
    /// retained to report initialization failures on targets that need them.
    pub fn host(policy: LocalResourcePolicy) -> FsResult<FileSystem> {
        FileSystem::from_spi(LocalFileSystemSpi::new(policy)?)
    }

    /// Creates the process host filesystem with shared temporary cleanup
    /// limits.
    ///
    /// Clones of `cleanup` share one configuration. Each newly created
    /// temporary directory retains a clone, and an attempt uses the limits
    /// snapshot taken when that attempt starts. `None` leaves cleanup
    /// unbounded. This does not change ordinary list, copy, or delete limits.
    ///
    /// # Parameters
    ///
    /// - `policy`: Resource ceilings for ordinary local operations.
    /// - `cleanup`: Shared limits for temporary-directory cleanup.
    ///
    /// # Returns
    ///
    /// The process-host filesystem using the supplied cleanup control.
    ///
    /// # Errors
    ///
    /// Returns an error if the host SPI cannot be assembled into a filesystem.
    pub fn host_with_temp_cleanup(
        policy: LocalResourcePolicy,
        cleanup: LocalTempCleanupControl,
    ) -> FsResult<FileSystem> {
        FileSystem::from_spi(LocalFileSystemSpi::new(policy)?.with_temp_cleanup_control(cleanup))
    }

    /// Opens `root` as a descriptor-backed rooted filesystem with a
    /// process-local identity.
    ///
    /// This performs native filesystem I/O to retain `root`.
    ///
    /// # Parameters
    ///
    /// - `root`: Native directory to retain as filesystem authority.
    /// - `policy`: Recursive resource and lifecycle policy.
    ///
    /// # Returns
    ///
    /// A rooted synchronous filesystem with a process-local unique identity.
    ///
    /// # Errors
    ///
    /// Returns an error when `root` cannot be opened or the rooted filesystem
    /// cannot be assembled.
    ///
    /// # Panics
    ///
    /// Panics only if the decimal process identifier and monotonic counter
    /// unexpectedly fail the static filesystem-identity syntax.
    pub fn rooted(root: &Path, policy: LocalResourcePolicy) -> FsResult<FileSystem> {
        let id = {
            let value = format!(
                "local-rooted-{}-{}",
                std::process::id(),
                ROOTED_COUNTER.relaxed().fetch_inc()
            );
            FileSystemId::new(&value).expect("process id and monotonic counter form a valid filesystem id")
        };
        Self::rooted_with_id(id, root, policy)
    }

    /// Opens `root` with caller-specified stable identity.
    ///
    /// This performs native filesystem I/O to retain `root`.
    ///
    /// # Parameters
    ///
    /// - `id`: Stable identity exposed by the rooted filesystem.
    /// - `root`: Native directory to retain as filesystem authority.
    /// - `policy`: Recursive resource and lifecycle policy.
    ///
    /// # Returns
    ///
    /// A rooted synchronous filesystem using the supplied identity.
    ///
    /// # Errors
    ///
    /// Returns an error when `root` cannot be opened or the rooted filesystem
    /// cannot be assembled with `id`.
    pub fn rooted_with_id(id: FileSystemId, root: &Path, policy: LocalResourcePolicy) -> FsResult<FileSystem> {
        FileSystem::from_spi(LocalFileSystemSpi::rooted(id, root, policy)?)
    }

    /// Opens `root` with caller-specified identity and shared cleanup limits.
    ///
    /// The root authority is opened once and retained by the resulting
    /// filesystem. Clones of `cleanup` share a configuration retained by new
    /// temporary-directory sessions. Each attempt uses one starting snapshot;
    /// `None` leaves cleanup unbounded. Changing the control cannot restore
    /// cleanup authority when the resource source is indeterminate.
    ///
    /// # Parameters
    ///
    /// - `id`: Stable identity exposed by the rooted filesystem.
    /// - `root`: Native directory to retain as filesystem authority.
    /// - `policy`: Resource ceilings for ordinary local operations.
    /// - `cleanup`: Shared limits for temporary-directory cleanup.
    ///
    /// # Returns
    ///
    /// A rooted filesystem using the supplied identity and cleanup control.
    ///
    /// # Errors
    ///
    /// Returns an error if the root cannot be opened or the filesystem cannot
    /// be assembled.
    pub fn rooted_with_id_and_temp_cleanup(
        id: FileSystemId,
        root: &Path,
        policy: LocalResourcePolicy,
        cleanup: LocalTempCleanupControl,
    ) -> FsResult<FileSystem> {
        FileSystem::from_spi(LocalFileSystemSpi::rooted(id, root, policy)?.with_temp_cleanup_control(cleanup))
    }

    /// Opens `root` with a registry-validated provider identity.
    ///
    /// This is intended for applications that register multiple rooted local
    /// providers in one provider registry.
    ///
    /// # Parameters
    ///
    /// - `id`: Stable identity exposed by the rooted filesystem.
    /// - `provider_id`: Registry provider identity validated for this root.
    /// - `root`: Native directory to retain as filesystem authority.
    /// - `policy`: Recursive resource and lifecycle policy.
    ///
    /// # Returns
    ///
    /// A rooted synchronous filesystem using the supplied identities.
    ///
    /// # Errors
    ///
    /// Returns an error when `root` cannot be opened or the rooted filesystem
    /// cannot be assembled with `id` and `provider_id`.
    #[cfg(feature = "registry")]
    pub(crate) fn rooted_with_provider_id_and_temp_cleanup(
        id: FileSystemId,
        provider_id: &ProviderId,
        root: &Path,
        policy: LocalResourcePolicy,
        cleanup: LocalTempCleanupControl,
    ) -> FsResult<FileSystem> {
        FileSystem::from_spi(
            LocalFileSystemSpi::rooted_with_provider_id(id, provider_id.as_str(), root, policy)?
                .with_temp_cleanup_control(cleanup),
        )
    }
}

/// Converts an absolute host-native path to a canonical logical path.
///
/// This conversion preserves platform-native path components, including
/// non-UTF-8 Unix names, without routing through lossy display text.
/// The input must be an absolute host-native path. Relative paths are not
/// implicitly resolved against the caller's current working directory, and a
/// rooted logical path must be parsed separately rather than by passing a
/// host root prefix here. On Windows, an ordinary absolute drive-letter path
/// such as `C:\data\file.txt` is supported. UNC paths and paths with a
/// verbatim prefix cannot be represented and return `InvalidPath`; note that
/// [`std::fs::canonicalize`] may return a verbatim path.
///
/// # Returns
///
/// The canonical absolute logical path corresponding to `path`.
///
/// # Parameters
///
/// - `path`: Absolute host-native path to convert.
///
/// # Errors
///
/// Returns a path-conversion error when `path` is not absolute or cannot be
/// represented by the logical path format.
///
/// # Examples
///
/// ```
/// use qubit_fs_local::host_path_to_logical;
///
/// let logical = host_path_to_logical(&std::env::temp_dir())?;
/// assert!(logical.is_absolute());
/// # Ok::<(), qubit_fs::error::FsError>(())
/// ```
pub fn host_path_to_logical(path: &Path) -> FsResult<LogicalPath> {
    crate::path::local_path_mapper::logical(
        native_files::path::LocalFileSystemScope::Host,
        path,
        FsOperation::ParsePath,
    )
}
