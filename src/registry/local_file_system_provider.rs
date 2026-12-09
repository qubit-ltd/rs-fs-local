// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Registry provider for host and rooted local filesystems.

use std::path::Path;
use std::sync::OnceLock;

use qubit_fs::Path as FsPath;
use qubit_fs::error::FsError;
use qubit_fs::error::FsErrorKind;
use qubit_fs::error::FsOperation;
use qubit_fs::metadata::FileSystemId;
use qubit_fs::path::Uri;
use qubit_fs_registry::FileSystemConfig;
use qubit_fs_registry::FileSystemResolution;
use qubit_fs_registry::FileSystemSpec;
use qubit_local_files::path::LocalFileSystemScope;
use qubit_spi::ProviderDescriptor;
use qubit_spi::ProviderId;
use qubit_spi::ProviderMetadata;
use qubit_spi::ServiceProvider;
use qubit_spi::error::ProviderFailure;

use super::internal::LocalProviderMode;
use super::local_file_uri_path;
use crate::LocalFileSystems;
use crate::LocalResourcePolicy;
use crate::LocalTempCleanupControl;
use crate::constants::FILE_SCHEME;
use crate::constants::LOCAL_PROVIDER_ID;
use crate::path::local_path_mapper;

/// Creates local filesystem resolutions for accepted `file:` configurations.
///
/// # Examples
///
/// ```
/// # #[cfg(feature = "registry")]
/// use qubit_fs::path::ConnectionUri;
/// # #[cfg(feature = "registry")]
/// use qubit_fs_registry::{FileSystemConfig, FileSystemRegistry};
/// # #[cfg(feature = "registry")]
/// use qubit_fs_local::{LocalFileSystemProvider, LocalResourcePolicy};
/// # #[cfg(feature = "registry")]
/// let registry = FileSystemRegistry::default();
/// # #[cfg(feature = "registry")]
/// registry.register(LocalFileSystemProvider::host(LocalResourcePolicy::standard()))?;
/// #[cfg(windows)]
/// let uri = "file:///C:/reports/summary.csv";
/// #[cfg(not(windows))]
/// let uri = "file:///reports/summary.csv";
/// # #[cfg(feature = "registry")]
/// let config = FileSystemConfig::new(ConnectionUri::parse(uri)?);
/// # #[cfg(feature = "registry")]
/// let resolution = registry.resolve_config(&config)?;
/// #[cfg(all(feature = "registry", windows))]
/// assert_eq!(resolution.path().as_str(), "/C:/reports/summary.csv");
/// #[cfg(all(feature = "registry", not(windows)))]
/// assert_eq!(resolution.path().as_str(), "/reports/summary.csv");
/// # #[cfg(feature = "registry")]
/// assert_eq!(resolution.file_system().properties().info().provider_id(), "local-file");
/// # #[cfg(feature = "registry")]
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[must_use]
pub struct LocalFileSystemProvider {
    /// Authority mode used for every configuration resolved by this provider.
    mode: LocalProviderMode,
    /// Descriptor used to register and validate this provider instance.
    descriptor: Option<ProviderDescriptor>,
    /// Immutable resource policy selected by the embedding application.
    policy: LocalResourcePolicy,
    /// Shared cleanup limits used by resolutions and retained rooted sessions.
    temp_cleanup_control: OnceLock<LocalTempCleanupControl>,
}

impl Clone for LocalFileSystemProvider {
    /// Clones the provider while preserving its mode, descriptor, policy, and
    /// current shared cleanup configuration.
    fn clone(&self) -> Self {
        Self {
            mode: self.mode.clone(),
            descriptor: self.descriptor.clone(),
            policy: self.policy,
            temp_cleanup_control: OnceLock::from(self.temp_cleanup_control()),
        }
    }
}

impl LocalFileSystemProvider {
    /// Creates a host-wide local provider.
    ///
    /// # Parameters
    ///
    /// - `policy`: Resource ceilings applied to local filesystem operations.
    ///
    /// # Returns
    ///
    /// A provider that resolves absolute `file:` paths against the process
    /// host filesystem. On Windows, Host URIs must include a drive letter, such
    /// as `file:///C:/reports/summary.csv`.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(feature = "registry")]
    /// use qubit_fs::path::ConnectionUri;
    /// # #[cfg(feature = "registry")]
    /// use qubit_fs_registry::{FileSystemConfig, FileSystemRegistry};
    /// # #[cfg(feature = "registry")]
    /// use qubit_fs_local::{LocalFileSystemProvider, LocalResourcePolicy};
    /// # #[cfg(feature = "registry")]
    /// let registry = FileSystemRegistry::default();
    /// # #[cfg(feature = "registry")]
    /// registry.register(LocalFileSystemProvider::host(LocalResourcePolicy::standard()))?;
    /// #[cfg(windows)]
    /// let uri = "file:///C:/reports/summary.csv";
    /// #[cfg(not(windows))]
    /// let uri = "file:///reports/summary.csv";
    /// # #[cfg(feature = "registry")]
    /// let config = FileSystemConfig::new(ConnectionUri::parse(uri)?);
    /// # #[cfg(feature = "registry")]
    /// let resolution = registry.resolve_config(&config)?;
    /// #[cfg(all(feature = "registry", windows))]
    /// assert_eq!(resolution.path().as_str(), "/C:/reports/summary.csv");
    /// #[cfg(all(feature = "registry", not(windows)))]
    /// assert_eq!(resolution.path().as_str(), "/reports/summary.csv");
    /// # #[cfg(feature = "registry")]
    /// assert_eq!(resolution.file_system().properties().info().provider_id(), "local-file");
    /// # #[cfg(feature = "registry")]
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    pub const fn host(policy: LocalResourcePolicy) -> Self {
        Self {
            mode: LocalProviderMode::Host,
            descriptor: None,
            policy,
            temp_cleanup_control: OnceLock::new(),
        }
    }

    /// Creates a provider restricted to `root` with the supplied stable
    /// identity.
    ///
    /// # Parameters
    ///
    /// - `id`: Stable identity exposed by each resolved rooted filesystem.
    /// - `root`: Native directory retained as the provider authority.
    /// - `policy`: Resource limits and lifecycle policy applied to resolutions.
    ///
    /// # Returns
    ///
    /// A provider that resolves accepted paths below the opened `root`.
    /// The default descriptor is `local-file` with the `file` URI alias.
    /// URI path components must be representable by the native platform; on
    /// Windows, non-native byte sequences are rejected during resolution.
    ///
    /// # Errors
    ///
    /// Returns an error when `root` cannot be opened as the provider's native
    /// authority. No provider is returned in that case, so it cannot be
    /// registered or considered by a later fallback resolution.
    #[inline]
    pub fn rooted(id: FileSystemId, root: &Path, policy: LocalResourcePolicy) -> Result<Self, FsError> {
        Self::rooted_with_descriptor(default_descriptor(), id, root, policy)
    }

    /// Creates a rooted provider with caller-specified registration metadata.
    ///
    /// The descriptor ID is also exposed by the configured filesystem, so
    /// multiple rooted local providers can coexist in one registry when they
    /// use distinct IDs and aliases. The supplied descriptor is retained as
    /// provided, including its aliases; this constructor does not add the
    /// default `file` alias.
    ///
    /// # Parameters
    ///
    /// - `descriptor`: Registration identity and URI aliases to retain.
    /// - `id`: Stable filesystem identity exposed by resolved instances.
    /// - `root`: Native directory retained as provider authority.
    /// - `policy`: Recursive resource and lifecycle policy.
    ///
    /// # Returns
    ///
    /// A provider retaining the opened rooted authority and descriptor.
    ///
    /// # Errors
    ///
    /// Returns an error when the root cannot be opened or the provider
    /// identity cannot be assembled.
    pub fn rooted_with_descriptor(
        descriptor: ProviderDescriptor,
        id: FileSystemId,
        root: &Path,
        policy: LocalResourcePolicy,
    ) -> Result<Self, FsError> {
        let temp_cleanup_control = LocalTempCleanupControl::new(None);
        LocalFileSystems::rooted_with_provider_id_and_temp_cleanup(
            id,
            descriptor.id(),
            root,
            policy,
            temp_cleanup_control.clone(),
        )
        .map(|file_system| Self {
            mode: LocalProviderMode::Rooted { file_system },
            descriptor: Some(descriptor),
            policy,
            temp_cleanup_control: OnceLock::from(temp_cleanup_control),
        })
    }

    /// Returns a clone of the shared temporary cleanup configuration.
    ///
    /// Host resolutions, rooted resources, and provider clones use this shared
    /// control. Retain the returned handle to adjust the budget for subsequent
    /// cleanup attempts. An attempt already in progress uses its starting
    /// snapshot; setting `None` explicitly selects unbounded cleanup. This
    /// accessor does not restore cleanup authority for an indeterminate source.
    #[must_use]
    pub fn temp_cleanup_control(&self) -> LocalTempCleanupControl {
        self.temp_cleanup_control
            .get_or_init(|| LocalTempCleanupControl::new(None))
            .clone()
    }

    /// Validates and decodes a registry configuration into a logical path and
    /// URI.
    ///
    /// # Parameters
    ///
    /// - `config`: Registry configuration supplied to this provider.
    ///
    /// # Returns
    ///
    /// The decoded absolute logical path and its parsed `file:` URI.
    ///
    /// # Errors
    ///
    /// Returns an unsupported failure for non-`file` schemes before checking
    /// provider-specific configuration, or an invalid-configuration failure
    /// for malformed `file:` configurations.
    fn decode_config(config: &FileSystemConfig) -> Result<(FsPath, Uri), ProviderFailure<FsError>> {
        if config.uri().scheme() != FILE_SCHEME {
            return Err(unsupported_scheme(
                "local filesystem provider requires the file URI scheme",
            ));
        }
        let uri = config
            .uri()
            .try_to_uri()
            .map_err(ProviderFailure::invalid_configuration)?;
        if !config.options().is_empty() || !config.metadata().is_empty() || config.credential().is_some() {
            return Err(invalid_options(
                "local filesystem provider does not support provider options, metadata, or credentials",
            ));
        }
        if uri.authority().is_some_and(|authority| !authority.is_empty()) {
            return Err(invalid_options(
                "local filesystem provider does not support remote URI authorities",
            ));
        }
        if uri.query().is_some() {
            return Err(invalid_options(
                "local filesystem provider does not support URI queries",
            ));
        }
        let path = local_file_uri_path::decode(uri.path())?;
        if !path.is_absolute() {
            return Err(invalid_path("local file URI path must be absolute"));
        }
        let canonical = local_file_uri_path::canonical_uri(&path)?;
        Ok((path, canonical))
    }
}

impl ProviderMetadata for LocalFileSystemProvider {
    /// Returns the stable local-provider descriptor and the `file` alias.
    ///
    /// # Returns
    ///
    /// The retained registration descriptor. Host providers and rooted
    /// providers created by [`Self::rooted`] use the default `local-file`
    /// descriptor with the `file` alias; [`Self::rooted_with_descriptor`]
    /// preserves the caller-supplied descriptor unchanged.
    #[inline]
    fn descriptor(&self) -> ProviderDescriptor {
        self.descriptor.clone().unwrap_or_else(default_descriptor)
    }
}

/// Builds the default local provider descriptor from shared identities.
///
/// # Returns
///
/// The static `local-file` descriptor with the `file` URI alias.
#[inline]
fn default_descriptor() -> ProviderDescriptor {
    ProviderDescriptor::new(ProviderId::new(LOCAL_PROVIDER_ID).expect("static provider identity is valid"))
        .with_aliases([FILE_SCHEME])
        .expect("static provider alias is valid")
}

impl ServiceProvider<FileSystemSpec> for LocalFileSystemProvider {
    /// Resolves one accepted `file:` configuration to a concrete facade.
    ///
    /// # Parameters
    ///
    /// - `config`: Provider configuration to validate and resolve.
    ///
    /// # Returns
    ///
    /// A concrete filesystem, decoded logical path, and canonical URI.
    ///
    /// # Errors
    ///
    /// Returns `Unsupported` for a non-`file` URI scheme. An
    /// `OnAbsence` provider chain may continue after that failure. Once the
    /// scheme is recognized as `file`, malformed URI structure, unsupported
    /// options or metadata, credentials, and invalid or non-native paths are
    /// invalid-configuration failures and do not trigger that fallback.
    /// Failure to open or assemble the selected filesystem, or to assemble
    /// its resolution, is an initialization failure. A rooted provider's
    /// native authority is opened by [`Self::rooted`] or
    /// [`Self::rooted_with_descriptor`] before registration; those constructors
    /// return `FsError` directly, so a failed construction produces no provider
    /// for a registry chain to consider.
    fn create_configured(&self, config: &FileSystemConfig) -> Result<FileSystemResolution, ProviderFailure<FsError>> {
        let (path, uri) = Self::decode_config(config)?;
        let scope = match &self.mode {
            LocalProviderMode::Host => LocalFileSystemScope::Host,
            LocalProviderMode::Rooted { .. } => LocalFileSystemScope::Rooted,
        };
        local_path_mapper::native(scope, &path).map_err(ProviderFailure::invalid_configuration)?;
        let file_system = match &self.mode {
            LocalProviderMode::Host => {
                LocalFileSystems::host_with_temp_cleanup(self.policy, self.temp_cleanup_control())
            }
            LocalProviderMode::Rooted { file_system } => Ok(file_system.clone()),
        }
        .map_err(ProviderFailure::initialization_failed)?;
        FileSystemResolution::try_new(file_system, path, uri).map_err(ProviderFailure::initialization_failed)
    }
}

/// Builds an invalid-options provider failure.
///
/// # Parameters
///
/// - `message`: Static detail explaining the rejected configuration shape.
///
/// # Returns
///
/// An invalid-configuration failure carrying an `InvalidOptions` filesystem
/// error.
#[inline]
fn invalid_options(message: &'static str) -> ProviderFailure<FsError> {
    ProviderFailure::invalid_configuration(FsError::new(
        FsErrorKind::InvalidOptions,
        FsOperation::Provider,
        message,
    ))
}

/// Builds an unsupported-scheme provider failure.
///
/// # Parameters
///
/// - `message`: Static detail explaining why the URI scheme is unsupported.
///
/// # Returns
///
/// An unsupported failure carrying an `UnsupportedOperation` filesystem
/// error, allowing an `OnAbsence` provider chain to continue.
#[inline]
fn unsupported_scheme(message: &'static str) -> ProviderFailure<FsError> {
    ProviderFailure::unsupported(FsError::new(
        FsErrorKind::UnsupportedOperation,
        FsOperation::Provider,
        message,
    ))
}

/// Builds an invalid-path provider failure.
///
/// # Parameters
///
/// - `message`: Static detail explaining why the path is invalid.
///
/// # Returns
///
/// An invalid-configuration failure carrying an `InvalidPath` filesystem
/// error.
#[inline]
pub(super) fn invalid_path(message: &'static str) -> ProviderFailure<FsError> {
    ProviderFailure::invalid_configuration(FsError::new(FsErrorKind::InvalidPath, FsOperation::Provider, message))
}
