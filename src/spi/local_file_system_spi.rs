// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Host and Rooted synchronous SPI delegated to `qubit-local-files`.

#[cfg(test)]
use std::cell::Cell;
use std::num::NonZeroUsize;
use std::path::Path as NativePath;
use std::path::PathBuf;
use std::time::Duration;

use qubit_fs::copy::CopyFailureState;
use qubit_fs::copy::CopyStats;
use qubit_fs::directory::CreateDirectoryOutcome;
use qubit_fs::directory::DeleteOutcome;
use qubit_fs::directory::ListFilter;
use qubit_fs::error::FsEffectState;
use qubit_fs::error::FsError;
use qubit_fs::error::FsErrorKind;
use qubit_fs::error::FsOperation;
use qubit_fs::error::FsResult;
use qubit_fs::metadata::FileKind;
use qubit_fs::metadata::FileMetadata;
use qubit_fs::metadata::FileSystemCapabilities;
use qubit_fs::metadata::FileSystemCapability;
use qubit_fs::metadata::FileSystemId;
use qubit_fs::metadata::FileSystemInfo;
use qubit_fs::metadata::FileSystemLimits;
use qubit_fs::metadata::OpenedFileInfo;
use qubit_fs::metadata::SymlinkPolicy;
use qubit_fs::path::Path;
use qubit_fs::path::PathConstraints;
use qubit_fs::path::PathSemantics;
use qubit_fs::rename::RenameOutcome;
use qubit_fs::spi::CopyAttempt;
use qubit_fs::spi::CopyRequest;
use qubit_fs::spi::CreateDirectoryRequest;
use qubit_fs::spi::CreateTempDirectoryRequest;
use qubit_fs::spi::CreateTempFileRequest;
use qubit_fs::spi::DeleteDirectoryRequest;
use qubit_fs::spi::DeleteFileRequest;
use qubit_fs::spi::FileSystemSpi;
use qubit_fs::spi::ListRequest;
use qubit_fs::spi::OpenReaderRequest;
use qubit_fs::spi::OpenWriterRequest;
use qubit_fs::spi::OpenedDirectoryStream;
use qubit_fs::spi::OpenedRandomAccessReader;
use qubit_fs::spi::OpenedReader;
use qubit_fs::spi::OpenedTempDirectory;
use qubit_fs::spi::OpenedTempFile;
use qubit_fs::spi::OpenedWriter;
use qubit_fs::spi::ProviderOperation;
use qubit_fs::spi::ProviderOperations;
use qubit_fs::spi::ProviderProperties;
use qubit_fs::spi::RandomAccessReadSession;
use qubit_fs::spi::RenameRequest;
use qubit_fs::spi::ResolvedReadOptions;
use qubit_fs::spi::ResolvedWriteOptions;
use qubit_fs::spi::SpiCopyFailure;
use qubit_fs::spi::SpiRenameFailure;
use qubit_fs::spi::StatRequest;
use qubit_fs::spi::StatResponse;
use qubit_fs::spi::TempCreateFailure;
use qubit_fs::spi::TempResourceSpi;
use qubit_local_files as native_files;

use super::LocalTempRecoverySpi;
use super::error_mapper;
use super::local_directory_stream_spi::LocalDirectoryStreamSpi;
use super::local_file_writer_spi::LocalFileWriterSpi;
use super::local_options_mapper;
use super::local_outcome_mapper;
use super::local_temp_path_projection::LocalTempPathProjection;
use super::local_temp_resource_spi::LocalTempResourceSpi;
use crate::LocalResourcePolicy;
use crate::LocalTempCleanupControl;
use crate::LocalTempCleanupResourceLimits;
use crate::constants::FILE_SCHEME;
use crate::constants::LOCAL_PROVIDER_ID;
use crate::path::local_path_mapper;

#[cfg(test)]
thread_local! {
    static FAIL_NEXT_TEMP_PROJECTION: Cell<bool> = const { Cell::new(false) };
}

/// Host or Rooted implementation of the synchronous local filesystem SPI.
///
/// # Examples
///
/// ```
/// use qubit_fs::FileSystem;
/// use qubit_fs_local::spi::LocalFileSystemSpi;
/// use qubit_fs_local::LocalResourcePolicy;
///
/// let file_system = FileSystem::from_spi(LocalFileSystemSpi::new(LocalResourcePolicy::standard())?)?;
/// assert_eq!(file_system.properties().info().id().as_str(), "local-host");
/// assert_eq!(file_system.properties().info().provider_id(), "local-file");
/// # Ok::<(), qubit_fs::error::FsError>(())
/// ```
#[must_use]
pub struct LocalFileSystemSpi {
    /// Configured Host or Rooted native filesystem engine.
    native: native_files::LocalFileSystem,
    /// Immutable capability support, limits, path rules, and provider
    /// identity.
    properties: ProviderProperties,
    /// Provider identity attached to every translated failure.
    provider_id: String,
    /// Retry timeout not represented by resolved portable read requests.
    open_retry_timeout: Option<Duration>,
    /// Temporary-name attempt limit not represented by native defaults.
    temp_max_attempts: Option<NonZeroUsize>,
    /// Optional shared limits for temporary-directory cleanup.
    temp_cleanup_control: Option<LocalTempCleanupControl>,
}

mod native_option_call_recording {
    #[cfg(test)]
    use std::cell::RefCell;
    #[cfg(test)]
    use std::path::PathBuf;
    #[cfg(test)]
    use std::time::Duration;

    use qubit_local_files::options::LocalReadOptions;
    #[cfg(test)]
    use qubit_local_files::options::LocalTempCleanupLimits;
    use qubit_local_files::options::LocalTempDirectoryOptions;
    use qubit_local_files::options::LocalTempFileOptions;
    use qubit_local_files::options::LocalWriteOptions;

    #[cfg(test)]
    #[derive(Debug, Eq, PartialEq)]
    pub(super) enum NativeOptionCall {
        Read {
            open_retry_timeout: Option<Duration>,
        },
        Write {
            open_retry_timeout: Option<Duration>,
        },
        TempFile {
            max_attempts: Option<usize>,
            prefix: Option<String>,
            suffix: Option<String>,
            parent: Option<PathBuf>,
            creates_parent: bool,
        },
        TempDirectory {
            max_attempts: Option<usize>,
            prefix: Option<String>,
            suffix: Option<String>,
            parent: Option<PathBuf>,
            creates_parent: bool,
            cleanup_limits: LocalTempCleanupLimits,
        },
    }

    #[cfg(test)]
    thread_local! {
        static CALLS: RefCell<Vec<NativeOptionCall>> = const { RefCell::new(Vec::new()) };
    }

    #[cfg(test)]
    pub(super) fn take() -> Vec<NativeOptionCall> {
        CALLS.with_borrow_mut(std::mem::take)
    }

    /// Records the options passed to native reads in tests.
    ///
    /// # Parameters
    ///
    /// - `options`: Native read options forwarded to the filesystem.
    #[inline(always)]
    pub(super) fn read(options: &LocalReadOptions) -> &LocalReadOptions {
        #[cfg(test)]
        CALLS.with_borrow_mut(|calls| {
            calls.push(NativeOptionCall::Read {
                open_retry_timeout: options.open_retry_timeout(),
            });
        });
        options
    }

    /// Records the options passed to native writes in tests.
    ///
    /// # Parameters
    ///
    /// - `options`: Native write options forwarded to the filesystem.
    #[inline(always)]
    pub(super) fn write(options: &LocalWriteOptions) -> &LocalWriteOptions {
        #[cfg(test)]
        CALLS.with_borrow_mut(|calls| {
            calls.push(NativeOptionCall::Write {
                open_retry_timeout: options.open_retry_timeout(),
            });
        });
        options
    }

    /// Records the options passed to native temporary file creation in tests.
    ///
    /// # Parameters
    ///
    /// - `options`: Native creation options forwarded to the filesystem.
    #[inline(always)]
    pub(super) fn temp_file(options: &LocalTempFileOptions) -> &LocalTempFileOptions {
        #[cfg(test)]
        CALLS.with_borrow_mut(|calls| {
            calls.push(NativeOptionCall::TempFile {
                max_attempts: options.max_attempts(),
                prefix: options.prefix().map(str::to_owned),
                suffix: options.suffix().map(str::to_owned),
                parent: options.parent().map(|path| path.to_path_buf()),
                creates_parent: options.creates_parent(),
            });
        });
        options
    }

    /// Records the options passed to native temporary directory creation in
    /// tests.
    ///
    /// # Parameters
    ///
    /// - `options`: Native creation options forwarded to the filesystem.
    #[inline(always)]
    pub(super) fn temp_directory(options: &LocalTempDirectoryOptions) -> &LocalTempDirectoryOptions {
        #[cfg(test)]
        CALLS.with_borrow_mut(|calls| {
            calls.push(NativeOptionCall::TempDirectory {
                max_attempts: options.max_attempts(),
                prefix: options.prefix().map(str::to_owned),
                suffix: options.suffix().map(str::to_owned),
                parent: options.parent().map(|path| path.to_path_buf()),
                creates_parent: options.creates_parent(),
                cleanup_limits: options.cleanup_limits(),
            });
        });
        options
    }
}

impl LocalFileSystemSpi {
    /// Projects a generated path, with an internal one-shot failure seam.
    ///
    /// # Parameters
    /// - `projection`: Optional requested-parent projection retained for this
    ///   native temporary resource.
    /// - `path`: Native path returned by successful creation.
    ///
    /// # Returns
    /// The projected path, or the native path when no parent projection is
    /// needed.
    ///
    /// # Errors
    /// Returns the projection contract error without discarding its cause.
    fn project_temp_path(&self, projection: Option<&LocalTempPathProjection>, path: &NativePath) -> FsResult<PathBuf> {
        #[cfg(test)]
        if FAIL_NEXT_TEMP_PROJECTION.with(|failed| failed.replace(false)) {
            return Err(FsError::with_source(
                FsErrorKind::ProviderContractViolation,
                FsOperation::CreateTemp,
                "injected temporary path projection failure",
                std::io::Error::other("injected temporary path projection failure"),
            ));
        }
        projection
            .map(|projection| projection.project(path, FsOperation::CreateTemp))
            .transpose()
            .map(|projected| projected.unwrap_or_else(|| path.to_path_buf()))
    }

    /// Creates a temporary file and retains cleanup ownership after partial
    /// failure.
    ///
    /// # Parameters
    ///
    /// - `request`: Parent, prefix, suffix, and cleanup options.
    ///
    /// # Returns
    ///
    /// An opened temporary file or a failure that retains recovery authority.
    fn create_temp_file_recoverable_impl(
        &self,
        request: CreateTempFileRequest,
    ) -> Result<OpenedTempFile, TempCreateFailure> {
        let parent = request
            .options()
            .parent()
            .map(|path| self.native_temp_parent(path))
            .transpose()
            .map_err(|error| {
                TempCreateFailure::new(
                    self.request_error(error, FsOperation::CreateTemp, request.options().parent()),
                    None,
                )
            })?;
        let mut options = native_files::options::LocalTempFileOptions::new()
            .with_prefix(request.options().prefix())
            .with_suffix(request.options().suffix());
        if let Some(parent) = parent.as_deref() {
            options = options.with_parent(parent);
        }
        if request.options().creates_parent() {
            options = options.with_create_parent();
        }
        let options = self.temp_file_options(options);
        let value = match self
            .native
            .create_temp_file_with_options(native_option_call_recording::temp_file(&options))
        {
            Ok(value) => value,
            Err(error) => {
                let (cause, recovery) = error.into_temp_recovery_parts();
                let partial_creation = recovery.is_some();
                let mapped = match request.options().parent() {
                    Some(parent) => error_mapper::map(cause, FsOperation::CreateTemp, parent, None, &self.provider_id),
                    None => error_mapper::map_without_path(
                        cause,
                        FsOperation::CreateTemp,
                        "native temporary file creation failed",
                        &self.provider_id,
                    ),
                };
                let mapped = if partial_creation {
                    mapped.with_effect_state(FsEffectState::PartiallyApplied)
                } else {
                    mapped
                };
                let session = recovery.map(|owner| {
                    Box::new(LocalTempRecoverySpi::new(
                        owner,
                        self.is_rooted(),
                        self.provider_id.clone(),
                        self.temp_cleanup_control.clone(),
                    )) as Box<dyn TempResourceSpi>
                });
                return Err(TempCreateFailure::new(mapped, session));
            }
        };
        let projection = parent
            .as_deref()
            .map(|parent| LocalTempPathProjection::new(parent, value.creation_parent()));
        let public_path = self.project_temp_path(projection.as_ref(), value.path());
        let public_path = match public_path {
            Ok(path) => path,
            Err(error) => {
                let error = self.request_error(error, FsOperation::CreateTemp, request.options().parent());
                let recovery = Box::new(LocalTempRecoverySpi::file(
                    value,
                    self.is_rooted(),
                    self.provider_id.clone(),
                ));
                return Err(TempCreateFailure::new(
                    error.with_effect_state(FsEffectState::PartiallyApplied),
                    Some(recovery),
                ));
            }
        };
        let path = match self.logical_path(public_path.as_path(), FsOperation::CreateTemp) {
            Ok(path) => path,
            Err(error) => {
                let error = self.request_error(error, FsOperation::CreateTemp, request.options().parent());
                let recovery = Box::new(LocalTempRecoverySpi::file(
                    value,
                    self.is_rooted(),
                    self.provider_id.clone(),
                ));
                return Err(TempCreateFailure::new(
                    error.with_effect_state(FsEffectState::PartiallyApplied),
                    Some(recovery),
                ));
            }
        };
        Ok(OpenedTempFile::new(
            self.info(path).with_metadata(FileMetadata::new(FileKind::File)),
            Box::new(LocalTempResourceSpi::file(
                value,
                self.is_rooted(),
                self.provider_id.clone(),
                projection,
            )),
        ))
    }

    /// Creates a temporary directory and retains cleanup ownership after
    /// partial failure.
    ///
    /// # Parameters
    ///
    /// - `request`: Parent, prefix, suffix, and cleanup options.
    ///
    /// # Returns
    ///
    /// An opened temporary directory or a failure that retains recovery
    /// authority.
    fn create_temp_directory_recoverable_impl(
        &self,
        request: CreateTempDirectoryRequest,
    ) -> Result<OpenedTempDirectory, TempCreateFailure> {
        let parent = request
            .options()
            .parent()
            .map(|path| self.native_temp_parent(path))
            .transpose()
            .map_err(|error| {
                TempCreateFailure::new(
                    self.request_error(error, FsOperation::CreateTemp, request.options().parent()),
                    None,
                )
            })?;
        let mut options = native_files::options::LocalTempDirectoryOptions::new()
            .with_prefix(request.options().prefix())
            .with_suffix(request.options().suffix())
            .with_cleanup_limits(self.cleanup_limits());
        if let Some(parent) = parent.as_deref() {
            options = options.with_parent(parent);
        }
        if request.options().creates_parent() {
            options = options.with_create_parent();
        }
        let options = self.temp_directory_options(options);
        let value = match self
            .native
            .create_temp_directory_with_options(native_option_call_recording::temp_directory(&options))
        {
            Ok(value) => value,
            Err(error) => {
                let (cause, recovery) = error.into_temp_recovery_parts();
                let partial_creation = recovery.is_some();
                let mapped = match request.options().parent() {
                    Some(parent) => error_mapper::map(cause, FsOperation::CreateTemp, parent, None, &self.provider_id),
                    None => error_mapper::map_without_path(
                        cause,
                        FsOperation::CreateTemp,
                        "native temporary directory creation failed",
                        &self.provider_id,
                    ),
                };
                let mapped = if partial_creation {
                    mapped.with_effect_state(FsEffectState::PartiallyApplied)
                } else {
                    mapped
                };
                let session = recovery.map(|owner| {
                    Box::new(LocalTempRecoverySpi::new(
                        owner,
                        self.is_rooted(),
                        self.provider_id.clone(),
                        self.temp_cleanup_control.clone(),
                    )) as Box<dyn TempResourceSpi>
                });
                return Err(TempCreateFailure::new(mapped, session));
            }
        };
        let projection = parent
            .as_deref()
            .map(|parent| LocalTempPathProjection::new(parent, value.creation_parent()));
        let public_path = self.project_temp_path(projection.as_ref(), value.path());
        let public_path = match public_path {
            Ok(path) => path,
            Err(error) => {
                let error = self.request_error(error, FsOperation::CreateTemp, request.options().parent());
                let recovery = Box::new(LocalTempRecoverySpi::directory(
                    value,
                    self.is_rooted(),
                    self.provider_id.clone(),
                    self.temp_cleanup_control.clone(),
                ));
                return Err(TempCreateFailure::new(
                    error.with_effect_state(FsEffectState::PartiallyApplied),
                    Some(recovery),
                ));
            }
        };
        let path = match self.logical_path(public_path.as_path(), FsOperation::CreateTemp) {
            Ok(path) => path,
            Err(error) => {
                let error = self.request_error(error, FsOperation::CreateTemp, request.options().parent());
                let recovery = Box::new(LocalTempRecoverySpi::directory(
                    value,
                    self.is_rooted(),
                    self.provider_id.clone(),
                    self.temp_cleanup_control.clone(),
                ));
                return Err(TempCreateFailure::new(
                    error.with_effect_state(FsEffectState::PartiallyApplied),
                    Some(recovery),
                ));
            }
        };
        Ok(OpenedTempDirectory::new(
            self.info(path).with_metadata(FileMetadata::new(FileKind::Directory)),
            Box::new(LocalTempResourceSpi::directory(
                value,
                self.is_rooted(),
                self.provider_id.clone(),
                projection,
                self.temp_cleanup_control.clone(),
            )),
        ))
    }

    /// Maps resolved read behavior and applies the configured native open
    /// policy.
    ///
    /// # Parameters
    /// - `request`: Facade-resolved read options for this open request.
    fn read_options(&self, request: &ResolvedReadOptions) -> native_files::options::LocalReadOptions {
        let mut options = local_options_mapper::read(request);
        if let Some(timeout) = self.open_retry_timeout {
            options = options.with_open_retry_timeout(timeout);
        }
        options
    }

    /// Maps resolved write behavior and applies the configured native open
    /// policy.
    ///
    /// # Parameters
    /// - `request`: Facade-resolved write options for this open request.
    fn write_options(&self, request: &ResolvedWriteOptions) -> FsResult<native_files::options::LocalWriteOptions> {
        let mut options = local_options_mapper::write(request)?;
        if let Some(timeout) = self.open_retry_timeout {
            options = options.with_open_retry_timeout(timeout);
        }
        Ok(options)
    }

    /// Applies the configured attempt limit to complete temporary-file options.
    ///
    /// # Parameters
    /// - `options`: Native temporary-file options with naming and parent fields
    ///   set.
    fn temp_file_options(
        &self,
        options: native_files::options::LocalTempFileOptions,
    ) -> native_files::options::LocalTempFileOptions {
        if let Some(max_attempts) = self.temp_max_attempts {
            options.with_max_attempts(max_attempts.get())
        } else {
            options
        }
    }

    /// Applies the configured attempt limit to complete temporary-directory
    /// options.
    ///
    /// # Parameters
    /// - `options`: Native temporary-directory options with cleanup fields set.
    fn temp_directory_options(
        &self,
        options: native_files::options::LocalTempDirectoryOptions,
    ) -> native_files::options::LocalTempDirectoryOptions {
        if let Some(max_attempts) = self.temp_max_attempts {
            options.with_max_attempts(max_attempts.get())
        } else {
            options
        }
    }

    /// Creates the host filesystem implementation in the process host
    /// namespace.
    ///
    /// This does not snapshot the process working directory. Host paths passed
    /// to this adapter must be absolute logical paths.
    ///
    /// # Returns
    ///
    /// A host SPI with capability support derived from the native backend.
    ///
    /// # Examples
    ///
    /// ```
    /// use qubit_fs::FileSystem;
    /// use qubit_fs_local::spi::LocalFileSystemSpi;
    /// use qubit_fs_local::LocalResourcePolicy;
    ///
    /// let file_system = FileSystem::from_spi(LocalFileSystemSpi::new(LocalResourcePolicy::standard())?)?;
    /// assert_eq!(file_system.properties().info().id().as_str(), "local-host");
    /// assert_eq!(file_system.properties().info().provider_id(), "local-file");
    /// # Ok::<(), qubit_fs::error::FsError>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a provider error if native host construction or portable
    /// properties cannot be assembled. The current native host constructor is
    /// infallible; its result type is retained to report initialization
    /// failures on targets that need them.
    ///
    /// # Parameters
    ///
    /// - `resource_policy`: Policy used to resolve resource limits for this
    ///   filesystem.
    pub fn new(resource_policy: LocalResourcePolicy) -> FsResult<Self> {
        let native = native_files::LocalFileSystem::host().map_err(|error| {
            error_mapper::map_without_path(
                error,
                FsOperation::Provider,
                "cannot capture the host local filesystem",
                LOCAL_PROVIDER_ID,
            )
        })?;
        Self::from_native(
            FileSystemId::new("local-host").expect("static filesystem identity is valid"),
            LOCAL_PROVIDER_ID,
            native,
            resource_policy,
        )
    }

    /// Opens a Rooted filesystem with the default local provider identity.
    ///
    /// # Parameters
    ///
    /// - `id`: Stable filesystem identity exposed by the SPI.
    /// - `root`: Native directory retained as filesystem authority.
    /// - `resource_policy`: Recursive resource and lifecycle policy.
    ///
    /// # Returns
    ///
    /// A rooted local SPI retaining the opened native authority.
    ///
    /// # Errors
    ///
    /// Returns a provider error when the native authority or portable
    /// properties cannot be constructed.
    pub fn rooted(id: FileSystemId, root: &NativePath, resource_policy: LocalResourcePolicy) -> FsResult<Self> {
        Self::rooted_with_provider_id(id, LOCAL_PROVIDER_ID, root, resource_policy)
    }

    /// Opens a Rooted filesystem with an explicit provider identity.
    ///
    /// # Parameters
    ///
    /// - `id`: Stable filesystem identity exposed by the SPI.
    /// - `provider_id`: Provider identifier attached to failures.
    /// - `root`: Native directory retained as filesystem authority.
    /// - `resource_policy`: Recursive resource and lifecycle policy.
    ///
    /// # Returns
    ///
    /// A rooted local SPI retaining the opened native authority.
    ///
    /// # Errors
    ///
    /// Returns a provider error when the native authority or portable
    /// properties cannot be constructed.
    pub(crate) fn rooted_with_provider_id(
        id: FileSystemId,
        provider_id: &str,
        root: &NativePath,
        resource_policy: LocalResourcePolicy,
    ) -> FsResult<Self> {
        let native = Self::open_rooted(root, provider_id)?;
        Self::from_native(id, provider_id, native, resource_policy)
    }

    /// Maps one rooted constructor into provider context.
    ///
    /// # Parameters
    ///
    /// - `root`: Native directory to retain as filesystem authority.
    /// - `provider_id`: Provider identity attached to open failures.
    ///
    /// # Returns
    ///
    /// A native rooted filesystem handle.
    ///
    /// # Errors
    ///
    /// Returns a provider-unavailable error when the native root cannot open.
    fn open_rooted(root: &NativePath, provider_id: &str) -> FsResult<native_files::LocalFileSystem> {
        native_files::LocalFileSystem::rooted(root).map_err(|error| {
            FsError::with_source(
                FsErrorKind::ProviderUnavailable,
                FsOperation::Provider,
                "cannot open rooted local filesystem",
                error,
            )
            .with_provider(provider_id)
        })
    }

    /// Builds the SPI around one fully configured native instance.
    ///
    /// # Parameters
    ///
    /// - `id`: Stable filesystem identity exposed by the SPI.
    /// - `provider_id`: Provider identity attached to configuration failures.
    /// - `native`: Open native filesystem whose defaults will be updated.
    /// - `resource_policy`: Recursive resource and lifecycle policy.
    ///
    /// # Returns
    ///
    /// A configured SPI retaining immutable provider properties.
    ///
    /// # Errors
    ///
    /// Returns a provider error when native defaults or property assembly fail.
    fn from_native(
        id: FileSystemId,
        provider_id: &str,
        mut native: native_files::LocalFileSystem,
        resource_policy: LocalResourcePolicy,
    ) -> FsResult<Self> {
        native
            .set_default_delete_options(resource_policy.delete_options())
            .map_err(|error| {
                error_mapper::map_without_path(
                    error,
                    FsOperation::Provider,
                    "invalid native deletion resource policy",
                    provider_id,
                )
            })?;
        native
            .set_default_list_options(resource_policy.list_options())
            .map_err(|error| {
                error_mapper::map_without_path(
                    error,
                    FsOperation::Provider,
                    "invalid native listing resource policy",
                    provider_id,
                )
            })?;
        native
            .set_default_copy_options(resource_policy.copy_options())
            .map_err(|error| {
                error_mapper::map_without_path(
                    error,
                    FsOperation::Provider,
                    "invalid native copy resource policy",
                    provider_id,
                )
            })?;
        let properties = Self::properties_snapshot(id, provider_id, &native)?;
        Ok(Self {
            native,
            properties,
            provider_id: provider_id.to_owned(),
            open_retry_timeout: resource_policy.open_retry_timeout(),
            temp_max_attempts: resource_policy.temp_max_attempts(),
            temp_cleanup_control: None,
        })
    }

    /// Attaches shared limits for subsequent temporary-directory cleanup
    /// attempts.
    ///
    /// # Parameters
    ///
    /// - `cleanup`: Shared cleanup configuration retained by created directory
    ///   sessions.
    ///
    /// # Returns
    ///
    /// This SPI configured to apply snapshots of `cleanup` to temporary
    /// directories. An in-progress cleanup attempt keeps its starting
    /// snapshot; updating the control affects later explicit cleanup
    /// attempts and persistence/keep synchronization. `None` means
    /// unbounded cleanup.
    pub fn with_temp_cleanup_control(mut self, cleanup: LocalTempCleanupControl) -> Self {
        self.temp_cleanup_control = Some(cleanup);
        self
    }

    /// Builds the immutable provider property snapshot.
    ///
    /// # Parameters
    ///
    /// - `id`: Stable filesystem identity exposed by the SPI.
    /// - `provider_id`: Provider identity attached to translated failures.
    /// - `native`: Native filesystem whose capabilities inform the snapshot.
    ///
    /// # Returns
    ///
    /// Properties for the supplied identity and current native protocol
    /// support.
    ///
    /// # Errors
    ///
    /// Returns an invalid-options error if the assembled provider properties
    /// violate a shared `qubit-fs` invariant.
    fn properties_snapshot(
        id: FileSystemId,
        provider_id: &str,
        native: &native_files::LocalFileSystem,
    ) -> FsResult<ProviderProperties> {
        let native_capabilities = native.capabilities();
        let mut capabilities = FileSystemCapabilities::new()
            .with_guaranteed(FileSystemCapability::List)
            .with_guaranteed(FileSystemCapability::Read)
            .with_conditional(FileSystemCapability::RangeRead)
            .with_guaranteed(FileSystemCapability::Write)
            .with_guaranteed(FileSystemCapability::Append)
            .with_guaranteed(FileSystemCapability::CreateDirectory)
            .with_guaranteed(FileSystemCapability::EmptyDirectory)
            .with_guaranteed(FileSystemCapability::Delete)
            .with_guaranteed(FileSystemCapability::RecursiveDelete)
            .with_guaranteed(FileSystemCapability::Rename)
            .with_guaranteed(FileSystemCapability::Copy)
            .with_guaranteed(FileSystemCapability::TempFile)
            .with_guaranteed(FileSystemCapability::TempDirectory);
        if native_capabilities.supports_atomic_rename() {
            capabilities = capabilities.with_conditional(FileSystemCapability::AtomicRename);
        }
        if native_capabilities.supports_atomic_replace() {
            capabilities = capabilities
                .with_conditional(FileSystemCapability::AtomicReplace)
                .with_conditional(FileSystemCapability::AtomicFileCopy);
        }
        if native_capabilities.can_attempt_atomic_temp_persist() {
            capabilities = capabilities.with_conditional(FileSystemCapability::AtomicTempPersist);
        }
        if native_capabilities.supports_durable_rename() {
            capabilities = capabilities.with_conditional(FileSystemCapability::DurableRename);
        }
        if native_capabilities.supports_durable_file_copy() {
            capabilities = capabilities.with_conditional(FileSystemCapability::DurableFileCopy);
        }
        if native_capabilities.supports_durable_write() {
            capabilities = capabilities.with_conditional(FileSystemCapability::DurableWrite);
        }
        ProviderProperties::new(
            FileSystemInfo::new(id, provider_id, PathSemantics::Hierarchical).with_scheme(FILE_SCHEME)?,
            ProviderOperations::new()
                .with(ProviderOperation::Stat)
                .with(ProviderOperation::List)
                .with(ProviderOperation::OpenReader)
                .with(ProviderOperation::OpenRandomAccessReader)
                .with(ProviderOperation::OpenWriter)
                .with(ProviderOperation::CreateDirectory)
                .with(ProviderOperation::DeleteFile)
                .with(ProviderOperation::DeleteDirectory)
                .with(ProviderOperation::TryCopy)
                .with(ProviderOperation::Rename)
                .with(ProviderOperation::CreateTempFile)
                .with(ProviderOperation::CreateTempDirectory),
            capabilities,
            // Native path units and canonical escaped text have different
            // lengths. Native validity and size limits remain enforced by
            // the native backend.
            FileSystemLimits::unknown(),
            match native.scope() {
                native_files::path::LocalFileSystemScope::Host => PathConstraints::absolute(),
                native_files::path::LocalFileSystemScope::Rooted => PathConstraints::either(),
            },
            match native.symlink_policy() {
                native_files::policy::LocalSymlinkPolicy::Reject => SymlinkPolicy::Reject,
                native_files::policy::LocalSymlinkPolicy::FollowWithinScope
                | native_files::policy::LocalSymlinkPolicy::FollowAcrossScope => SymlinkPolicy::FollowWithinFileSystem,
            },
        )
    }

    /// Converts one logical path for the configured native scope.
    ///
    /// # Parameters
    ///
    /// - `path`: Logical path to convert; Rooted paths may be relative.
    ///
    /// # Returns
    ///
    /// The equivalent native path in this SPI authority.
    ///
    /// # Errors
    ///
    /// Returns path-conversion errors from the local path mapper.
    fn native_path(&self, path: &Path) -> FsResult<PathBuf> {
        local_path_mapper::native(self.native.scope(), path)
    }

    /// Resolves a temporary-resource parent in the namespace used for
    /// projection.
    ///
    /// # Parameters
    ///
    /// - `path`: Logical parent requested by the caller.
    ///
    /// # Returns
    ///
    /// The native parent, made absolute for relative Rooted paths while
    /// retaining their spelling beneath the authority.
    ///
    /// # Errors
    ///
    /// Returns path-conversion errors or a mapped current-directory error
    /// when a relative Rooted parent cannot be resolved.
    fn native_temp_parent(&self, path: &Path) -> FsResult<PathBuf> {
        let parent = self.native_path(path)?;
        if self.is_rooted() && !parent.has_root() {
            let current = self
                .native
                .current_directory()
                .map_err(|error| self.map(error, FsOperation::CreateTemp, path))?;
            return Ok(current.join(parent));
        }
        Ok(parent)
    }

    /// Converts a logical source-target pair for the configured scope.
    ///
    /// # Parameters
    ///
    /// - `source`: Logical source path; Rooted paths may be relative.
    /// - `target`: Logical target path; Rooted paths may be relative.
    /// - `operation`: Facade operation attached to any conversion error.
    ///
    /// # Returns
    ///
    /// Native source and target paths in this SPI authority.
    ///
    /// # Errors
    ///
    /// Returns path-conversion errors from the local path mapper, annotated
    /// with operation, provider, logical source/target, failing endpoint, and
    /// unchanged effect state. Native I/O has not started when conversion
    /// fails.
    fn native_pair(&self, operation: FsOperation, source: &Path, target: &Path) -> FsResult<(PathBuf, PathBuf)> {
        let source_native = self.native_path(source).map_err(|error| {
            error
                .with_operation(operation)
                .with_path(source.clone())
                .with_target(target.clone())
                .with_failure_path(source.clone())
                .with_provider(&self.provider_id)
                .with_effect_state(FsEffectState::Unchanged)
        })?;
        let target_native = self.native_path(target).map_err(|error| {
            error
                .with_operation(operation)
                .with_path(source.clone())
                .with_target(target.clone())
                .with_failure_target(target.clone())
                .with_provider(&self.provider_id)
                .with_effect_state(FsEffectState::Unchanged)
        })?;
        Ok((source_native, target_native))
    }

    /// Converts a returned native path to its logical representation.
    ///
    /// # Parameters
    ///
    /// - `path`: Native path returned by local I/O.
    /// - `operation`: Facade operation requesting the conversion.
    ///
    /// # Returns
    ///
    /// The canonical absolute logical path.
    ///
    /// # Errors
    ///
    /// Returns path-conversion errors from the local path mapper.
    fn logical_path(&self, path: &NativePath, operation: FsOperation) -> FsResult<Path> {
        local_path_mapper::logical(self.native.scope(), path, operation)
    }

    /// Projects a provider failure coordinate in the request's path form.
    ///
    /// # Parameters
    ///
    /// - `native_path`: Native failure coordinate returned by the provider.
    /// - `operation`: Facade operation associated with the coordinate.
    /// - `request_path`: Original request path whose spelling should be
    ///   preserved.
    ///
    /// # Returns
    ///
    /// The failure coordinate projected into the request's path form.
    ///
    /// # Errors
    ///
    /// Returns path-conversion errors when the native coordinate is invalid.
    fn project_failure_path(
        &self,
        native_path: &NativePath,
        operation: FsOperation,
        request_path: &Path,
    ) -> FsResult<Path> {
        let rooted_relative;
        let native_path = if self.is_rooted() && !native_path.is_absolute() {
            rooted_relative = PathBuf::from(std::path::MAIN_SEPARATOR_STR).join(native_path);
            rooted_relative.as_path()
        } else {
            native_path
        };
        let logical = self.logical_path(native_path, operation)?;
        if self.is_rooted() && !request_path.is_absolute() {
            return Path::parse(logical.as_str().trim_start_matches('/'));
        }
        Ok(logical)
    }

    /// Projects both native failure coordinates for a copy result.
    ///
    /// # Parameters
    ///
    /// - `error`: Native copy failure to retain on projection errors.
    /// - `state`: Native publication state of the failed copy.
    /// - `partial_stats`: Native copy statistics recorded before failure.
    /// - `failed_paths`: Optional native source and target coordinates where
    ///   copying failed.
    /// - `request_paths`: Source and target paths supplied by the caller.
    ///
    /// # Returns
    ///
    /// The native failure and its projected source and target coordinates.
    ///
    /// # Errors
    ///
    /// Returns a provider contract failure if either coordinate cannot be
    /// projected.
    fn project_copy_failure_paths(
        &self,
        error: native_files::outcome::LocalCopyFailure,
        state: CopyFailureState,
        partial_stats: CopyStats,
        failed_paths: (Option<&NativePath>, Option<&NativePath>),
        request_paths: (&Path, &Path),
    ) -> Result<(native_files::outcome::LocalCopyFailure, Option<Path>, Option<Path>), SpiCopyFailure> {
        let (failed_source, failed_target) = failed_paths;
        let (request_source, request_target) = request_paths;
        let failure_path = failed_source
            .map(|path| self.project_failure_path(path, FsOperation::Copy, request_source))
            .transpose();
        let failure_target = failed_target
            .map(|path| self.project_failure_path(path, FsOperation::Copy, request_target))
            .transpose();
        match (failure_path, failure_target) {
            (Ok(failure_path), Ok(failure_target)) => Ok((error, failure_path, failure_target)),
            _ => Err(copy_contract_violation(
                error,
                state,
                partial_stats,
                request_source,
                request_target,
                &self.provider_id,
            )),
        }
    }

    /// Reports whether native paths are Rooted descendants.
    ///
    /// # Returns
    ///
    /// `true` when this SPI retains a descriptor-backed rooted authority.
    #[inline]
    fn is_rooted(&self) -> bool {
        matches!(self.native.scope(), native_files::path::LocalFileSystemScope::Rooted)
    }

    /// Creates opened-file context for one logical path.
    ///
    /// # Parameters
    ///
    /// - `path`: Logical path associated with the opened resource.
    ///
    /// # Returns
    ///
    /// Opened-file information containing this filesystem's configured
    /// identity.
    #[inline]
    fn info(&self, path: Path) -> OpenedFileInfo {
        OpenedFileInfo::new(self.properties.info().id().clone(), path)
    }

    /// Maps a native failure with one logical request path.
    ///
    /// # Parameters
    ///
    /// - `error`: Native local-files failure.
    /// - `operation`: Facade operation that failed.
    /// - `path`: Logical request path.
    ///
    /// # Returns
    ///
    /// A facade error with translated kind and local provider context.
    #[inline]
    fn map(&self, error: native_files::LocalFileError, operation: FsOperation, path: &Path) -> FsError {
        let failure_path = error
            .path()
            .and_then(|native_path| self.project_failure_path(native_path, operation, path).ok());
        let mapped = error_mapper::map(error, operation, path, None, &self.provider_id);
        match failure_path {
            Some(failure_path) => mapped.with_failure_path(failure_path),
            None => mapped,
        }
    }

    /// Adds request context to a pre-I/O conversion or option failure.
    ///
    /// # Parameters
    /// - `error`: Original conversion or option failure.
    /// - `operation`: SPI operation requested by the caller.
    /// - `path`: Logical request path, when the SPI request has one.
    ///
    /// # Returns
    /// The same failure reason with request operation, path, provider, and a
    /// known unchanged effect when no effect was already recorded.
    fn request_error(&self, error: FsError, operation: FsOperation, path: Option<&Path>) -> FsError {
        let error = error.with_operation(operation).with_provider(&self.provider_id);
        let error = match path {
            Some(path) => error.with_path(path.clone()),
            None => error,
        };
        if error.effect_state().is_none() {
            error.with_effect_state(FsEffectState::Unchanged)
        } else {
            error
        }
    }
}

impl FileSystemSpi for LocalFileSystemSpi {
    /// Returns the immutable properties of this filesystem instance.
    ///
    /// # Returns
    ///
    /// A snapshot of this instance's identity, capabilities, limits, and path
    /// rules.
    #[inline]
    fn properties(&self) -> ProviderProperties {
        self.properties.clone()
    }

    /// Reads metadata for a logical path through the configured local
    /// authority.
    ///
    /// # Parameters
    ///
    /// - `request`: Resolved stat request.
    ///
    /// # Returns
    ///
    /// Portable metadata associated with the requested logical path.
    ///
    /// # Errors
    ///
    /// Returns path-conversion errors or mapped native metadata failures.
    fn stat(&self, request: StatRequest<'_>) -> FsResult<StatResponse> {
        let path = self
            .native_path(request.path())
            .map_err(|error| self.request_error(error, FsOperation::Stat, Some(request.path())))?;
        self.native
            .metadata(&path)
            .map(|value| StatResponse::new(request.path().clone(), local_outcome_mapper::metadata(value)))
            .map_err(|error| self.map(error, FsOperation::Stat, request.path()))
    }

    /// Opens a lazy directory listing through the configured local authority.
    ///
    /// # Parameters
    ///
    /// - `request`: Resolved list request and filtering options.
    ///
    /// # Returns
    ///
    /// A directory stream that preserves the requested absolute or relative
    /// logical root in returned entry paths. Host listing requests require an
    /// absolute path.
    ///
    /// # Errors
    ///
    /// Returns path or option conversion errors and mapped native list
    /// failures.
    fn list(&self, request: ListRequest<'_>) -> FsResult<OpenedDirectoryStream> {
        let logical_path = request.scope().path().ok_or_else(|| {
            FsError::new(
                FsErrorKind::InvalidOptions,
                FsOperation::List,
                "local listing requires a directory path",
            )
            .with_provider(&self.provider_id)
            .with_effect_state(FsEffectState::Unchanged)
        })?;
        let path = self
            .native_path(logical_path)
            .map_err(|error| self.request_error(error, FsOperation::List, Some(logical_path)))?;
        let options = local_options_mapper::list(
            request.options(),
            self.native.scope(),
            *self.native.default_list_options(),
        )
        .map_err(|error| self.request_error(error, FsOperation::List, Some(logical_path)))?;
        let descend_subtree = match request.options().options().filter() {
            Some(ListFilter::Subtree(prefix)) => {
                let logical_prefix = Path::parse(prefix).map_err(|error| {
                    FsError::with_source(
                        error.kind(),
                        FsOperation::List,
                        "local subtree prefix could not be parsed",
                        error,
                    )
                    .with_path(logical_path.clone())
                    .with_provider(&self.provider_id)
                    .with_effect_state(FsEffectState::Unchanged)
                })?;
                Some(
                    local_path_mapper::native(native_files::path::LocalFileSystemScope::Rooted, &logical_prefix)
                        .map_err(|error| {
                            FsError::with_source(
                                error.kind(),
                                FsOperation::List,
                                "local subtree prefix could not be converted",
                                error,
                            )
                            .with_path(logical_path.clone())
                            .with_provider(&self.provider_id)
                            .with_effect_state(FsEffectState::Unchanged)
                        })?,
                )
            }
            _ => None,
        };
        let rooted = self.is_rooted();
        let walker = self
            .native
            .list_with_options(&path, &options)
            .map_err(|error| self.map(error, FsOperation::List, logical_path))?;
        let walker = match descend_subtree.as_deref() {
            Some(subtree) => walker
                .with_descend_subtree(subtree)
                .map_err(|error| self.map(error, FsOperation::List, logical_path))?,
            None => walker,
        };
        let stream = if rooted {
            LocalDirectoryStreamSpi::rooted(walker, request.options(), &self.provider_id, logical_path)
        } else {
            LocalDirectoryStreamSpi::host(walker, request.options(), &self.provider_id)
        };
        Ok(OpenedDirectoryStream::new(Box::new(stream)))
    }

    /// Opens a file for reading through the configured local authority.
    ///
    /// # Parameters
    ///
    /// - `request`: Resolved reader request.
    ///
    /// # Returns
    ///
    /// An opened reader retaining logical file information.
    ///
    /// # Errors
    ///
    /// Returns path-conversion errors or mapped native open failures.
    fn open_reader(&self, request: OpenReaderRequest<'_>) -> FsResult<OpenedReader> {
        let path = self
            .native_path(request.path())
            .map_err(|error| self.request_error(error, FsOperation::OpenReader, Some(request.path())))?;
        let options = self.read_options(request.options());
        let reader = self
            .native
            .open_reader_with_options(&path, native_option_call_recording::read(&options))
            .map_err(|error| self.map(error, FsOperation::OpenReader, request.path()))?;
        let info = self
            .info(request.path().clone())
            .with_metadata(local_outcome_mapper::metadata(reader.metadata().clone()));
        let window = request.options().options();
        let reader =
            super::local_range_reader::LocalRangeReader::new(reader, window.offset().unwrap_or(0), window.length())
                .map_err(|error| {
                    FsError::with_source(
                        FsErrorKind::Io,
                        FsOperation::OpenReader,
                        "local range seek failed",
                        error,
                    )
                    .with_path(request.path().clone())
                    .with_provider(self.properties.info().provider_id())
                })?;
        Ok(OpenedReader::new(info, Box::new(reader)))
    }

    /// Opens a random-access session bound to one native file handle.
    ///
    /// # Parameters
    ///
    /// - `request`: Path and read options for the file to open.
    ///
    /// # Returns
    ///
    /// A random-access session and the metadata observed when its handle was
    /// opened.
    ///
    /// # Errors
    ///
    /// Returns an error if path conversion or opening the native reader fails.
    fn open_random_access_reader(&self, request: OpenReaderRequest<'_>) -> FsResult<OpenedRandomAccessReader> {
        let path = self
            .native_path(request.path())
            .map_err(|error| self.request_error(error, FsOperation::OpenReader, Some(request.path())))?;
        let options = self.read_options(request.options());
        let reader = self
            .native
            .open_reader_with_options(&path, native_option_call_recording::read(&options))
            .map_err(|error| self.map(error, FsOperation::OpenReader, request.path()))?;
        let metadata = local_outcome_mapper::metadata(reader.metadata().clone());
        let info = self.info(request.path().clone()).with_metadata(metadata);
        let session: Box<dyn RandomAccessReadSession> =
            Box::new(super::local_random_access_reader::LocalRandomAccessReader::new(
                reader,
                request.path().clone(),
                self.provider_id.clone(),
            ));
        Ok(OpenedRandomAccessReader::new(info, session))
    }

    /// Opens a file for stateful publication through the configured local
    /// authority.
    ///
    /// # Parameters
    ///
    /// - `request`: Resolved writer request and publication requirements.
    ///
    /// # Returns
    ///
    /// An opened writer with explicit commit and abort lifecycle.
    ///
    /// # Errors
    ///
    /// Returns path or option conversion errors and mapped native open
    /// failures.
    fn open_writer(&self, request: OpenWriterRequest<'_>) -> FsResult<OpenedWriter> {
        let path = self
            .native_path(request.path())
            .map_err(|error| self.request_error(error, FsOperation::OpenWriter, Some(request.path())))?;
        let options = self
            .write_options(request.options())
            .map_err(|error| self.request_error(error, FsOperation::OpenWriter, Some(request.path())))?;
        self.native
            .open_writer_with_options(&path, native_option_call_recording::write(&options))
            .map(|value| {
                OpenedWriter::new(
                    self.info(request.path().clone()),
                    Box::new(LocalFileWriterSpi::new(value, self.provider_id.clone())),
                )
            })
            .map_err(|error| self.map(error, FsOperation::OpenWriter, request.path()))
    }

    /// Creates a directory through the configured local authority using
    /// resolved facade policy.
    ///
    /// # Parameters
    ///
    /// - `request`: Resolved directory-creation request.
    ///
    /// # Returns
    ///
    /// An outcome reporting whether the directory already existed.
    ///
    /// # Errors
    ///
    /// Returns path or option conversion errors and mapped native creation
    /// failures.
    fn create_directory(&self, request: CreateDirectoryRequest<'_>) -> FsResult<CreateDirectoryOutcome> {
        let path = self
            .native_path(request.path())
            .map_err(|error| self.request_error(error, FsOperation::CreateDir, Some(request.path())))?;
        let options = local_options_mapper::create_directory(request.options())
            .map_err(|error| self.request_error(error, FsOperation::CreateDir, Some(request.path())))?;
        self.native
            .create_directory_with_options(&path, &options)
            .map(|value| CreateDirectoryOutcome::new(!value.created()))
            .map_err(|error| self.map(error, FsOperation::CreateDir, request.path()))
    }

    /// Deletes a file through the configured local authority.
    ///
    /// # Parameters
    ///
    /// - `request`: Resolved file-deletion request.
    ///
    /// # Returns
    ///
    /// An outcome reporting whether the entry was already absent.
    ///
    /// # Errors
    ///
    /// Returns path-conversion errors or mapped native deletion failures.
    fn delete_file(&self, request: DeleteFileRequest<'_>) -> FsResult<DeleteOutcome> {
        let path = self
            .native_path(request.path())
            .map_err(|error| self.request_error(error, FsOperation::Delete, Some(request.path())))?;
        let options = local_options_mapper::delete(request.options(), *self.native.default_delete_options());
        self.native
            .delete_file_with_options(&path, &options)
            .map(|value| DeleteOutcome::new(!value.deleted()))
            .map_err(|error| self.map(error, FsOperation::Delete, request.path()))
    }

    /// Deletes a directory through the configured local authority.
    ///
    /// # Parameters
    ///
    /// - `request`: Resolved directory-deletion request.
    ///
    /// # Returns
    ///
    /// An outcome reporting whether the entry was already absent.
    ///
    /// # Errors
    ///
    /// Returns path-conversion errors or mapped native deletion failures.
    fn delete_directory(&self, request: DeleteDirectoryRequest<'_>) -> FsResult<DeleteOutcome> {
        let path = self
            .native_path(request.path())
            .map_err(|error| self.request_error(error, FsOperation::Delete, Some(request.path())))?;
        let options = local_options_mapper::delete(request.options(), *self.native.default_delete_options());
        self.native
            .delete_directory_with_options(&path, &options)
            .map(|value| DeleteOutcome::new(!value.deleted()))
            .map_err(|error| self.map(error, FsOperation::Delete, request.path()))
    }

    /// Attempts a native copy through the configured local authority when all
    /// requirements are expressible.
    ///
    /// # Parameters
    ///
    /// - `request`: Resolved source, target, and copy policy.
    ///
    /// # Returns
    ///
    /// `Completed` when the configured native copy succeeds. This local
    /// provider does not decline into the facade stream fallback.
    /// Options are mapped before converting the source and then target path.
    /// An unrepresentable option returns `RequirementNotMet` before either
    /// path is converted. Otherwise a source or target conversion error returns
    /// `InvalidPath`. Both failure classes preserve the request context,
    /// report `Unchanged` with zero partial statistics, and occur before native
    /// copy starts.
    ///
    /// A complete skip may create destination parent directories without
    /// publishing a target item; such a result is not unchanged. Only a
    /// confirmed unchanged full skip is exempt from requested atomicity.
    /// Every confirmed full skip is exempt from requested durability and
    /// metadata guarantees because no target item was published.
    ///
    /// # Errors
    ///
    /// Returns a structured copy failure for path conversion or native copy
    /// errors, preserving publication state and partial statistics.
    fn try_copy(&self, request: CopyRequest<'_>) -> Result<CopyAttempt, SpiCopyFailure> {
        let options = match local_options_mapper::copy(
            request.options(),
            self.native.scope(),
            *self.native.default_copy_options(),
        ) {
            Ok(options) => options,
            Err(error) => {
                return Err(SpiCopyFailure::new(
                    error
                        .with_operation(FsOperation::Copy)
                        .with_path(request.source().clone())
                        .with_target(request.target().clone())
                        .with_provider(&self.provider_id)
                        .with_effect_state(FsEffectState::Unchanged),
                    CopyFailureState::Unchanged,
                    CopyStats::default(),
                ));
            }
        };
        let (source, target) = self
            .native_pair(FsOperation::Copy, request.source(), request.target())
            .map_err(error_mapper::copy_path_error)?;
        self.native
            .copy_with_options(&source, &target, &options)
            .map(|value| CopyAttempt::Completed(local_outcome_mapper::copy(value, request.options().options())))
            .map_err(|error| {
                let state = local_outcome_mapper::copy_failure_state(error.state());
                let partial_stats = local_outcome_mapper::copy_stats(*error.partial_stats());
                let failed_source = error.failed_source_path().map(NativePath::to_path_buf);
                let failed_target = error.failed_target_path().map(NativePath::to_path_buf);
                let (error, failure_path, failure_target) = match self.project_copy_failure_paths(
                    error,
                    state,
                    partial_stats,
                    (failed_source.as_deref(), failed_target.as_deref()),
                    (request.source(), request.target()),
                ) {
                    Ok(projected) => projected,
                    Err(failure) => return failure,
                };
                SpiCopyFailure::new(
                    error_mapper::copy_failure(
                        error,
                        request.source(),
                        request.target(),
                        failure_path.as_ref(),
                        failure_target.as_ref(),
                        &self.provider_id,
                    )
                    .with_effect_state(error_mapper::copy_effect_state(state)),
                    state,
                    partial_stats,
                )
            })
    }

    /// Renames one path to another through the configured native authority.
    ///
    /// # Parameters
    ///
    /// - `request`: Resolved source, target, and rename policy.
    ///
    /// # Returns
    ///
    /// A completed portable rename outcome.
    ///
    /// # Errors
    ///
    /// Returns a structured failure for path conversion or native rename
    /// errors, preserving the known namespace state.
    fn rename(&self, request: RenameRequest<'_>) -> Result<RenameOutcome, SpiRenameFailure> {
        let (source, target) = self
            .native_pair(FsOperation::Rename, request.source(), request.target())
            .map_err(error_mapper::rename_path_error)?;
        let options = local_options_mapper::rename(request.options());
        self.native
            .rename_with_options(&source, &target, &options)
            .map(|value| local_outcome_mapper::rename(value, request.source(), request.target()))
            .map_err(|error| {
                let (error, state) = error.into_parts();
                let state = local_outcome_mapper::rename_failure_state(state);
                SpiRenameFailure::new(
                    error_mapper::map(
                        error,
                        FsOperation::Rename,
                        request.source(),
                        Some(request.target()),
                        &self.provider_id,
                    )
                    .with_effect_state(error_mapper::rename_effect_state(state)),
                    state,
                )
            })
    }

    /// Creates a temporary file in the configured local authority.
    ///
    /// # Parameters
    ///
    /// - `request`: Parent, prefix, and suffix options.
    ///
    /// # Returns
    ///
    /// An opened temporary file retaining the creating Host or Rooted
    /// authority.
    ///
    /// # Errors
    ///
    /// Returns path-conversion errors or mapped native creation failures.
    fn create_temp_file(&self, request: CreateTempFileRequest) -> FsResult<OpenedTempFile> {
        self.create_temp_file_recoverable_impl(request)
            .map_err(|failure| failure.into_parts().0)
    }

    /// Creates a temporary file while retaining recovery after partial
    /// creation.
    ///
    /// # Parameters
    ///
    /// - `request`: Parent, prefix, suffix, and cleanup options.
    ///
    /// # Returns
    ///
    /// An opened temporary file or a failure with optional cleanup recovery.
    fn create_temp_file_recoverable(
        &self,
        request: CreateTempFileRequest,
    ) -> Result<OpenedTempFile, TempCreateFailure> {
        self.create_temp_file_recoverable_impl(request)
    }

    /// Creates a temporary directory in the configured local authority.
    ///
    /// # Parameters
    ///
    /// - `request`: Parent, prefix, and suffix options.
    ///
    /// # Returns
    ///
    /// An opened temporary directory retaining the creating Host or Rooted
    /// authority.
    ///
    /// # Errors
    ///
    /// Returns path-conversion errors or mapped native creation failures.
    fn create_temp_directory(&self, request: CreateTempDirectoryRequest) -> FsResult<OpenedTempDirectory> {
        self.create_temp_directory_recoverable_impl(request)
            .map_err(|failure| failure.into_parts().0)
    }

    /// Creates a temporary directory while retaining recovery after partial
    /// creation.
    ///
    /// # Parameters
    ///
    /// - `request`: Parent, prefix, suffix, and cleanup options.
    ///
    /// # Returns
    ///
    /// An opened temporary directory or a failure with optional cleanup
    /// recovery.
    fn create_temp_directory_recoverable(
        &self,
        request: CreateTempDirectoryRequest,
    ) -> Result<OpenedTempDirectory, TempCreateFailure> {
        self.create_temp_directory_recoverable_impl(request)
    }
}

/// Builds a provider-contract failure when a native copy coordinate is invalid.
///
/// # Parameters
///
/// - `error`: Native copy failure retained as the cause.
/// - `state`: Publication state established by the native copy.
/// - `partial_stats`: Statistics recorded before the native copy failed.
/// - `source`: Source path supplied by the caller.
/// - `target`: Target path supplied by the caller.
/// - `provider_id`: Identity of the provider reporting invalid coordinates.
///
/// # Returns
///
/// A typed copy failure preserving caller paths, effect state, and partial
/// statistics.
///
/// # Type Parameters
///
/// - `E`: Native error type retained as the failure cause.
fn copy_contract_violation<E>(
    error: E,
    state: CopyFailureState,
    partial_stats: CopyStats,
    source: &Path,
    target: &Path,
    provider_id: &str,
) -> SpiCopyFailure
where
    E: std::error::Error + Send + Sync + 'static,
{
    let mapped = FsError::with_source(
        FsErrorKind::ProviderContractViolation,
        FsOperation::Copy,
        "local copy failure contained an unrepresentable native failure path",
        error,
    )
    .with_path(source.clone())
    .with_target(target.clone())
    .with_provider(provider_id)
    .with_effect_state(error_mapper::copy_effect_state(state));
    SpiCopyFailure::new(mapped, state, partial_stats)
}

impl LocalFileSystemSpi {
    /// Resolves native cleanup limits from the configured cleanup control.
    fn cleanup_limits(&self) -> native_files::options::LocalTempCleanupLimits {
        self.temp_cleanup_control
            .as_ref()
            .and_then(LocalTempCleanupControl::limits)
            .map(LocalTempCleanupResourceLimits::native_limits)
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::num::NonZeroUsize;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::time::Duration;

    use qubit_atomic::atomic::primitive::AtomicBool;
    use qubit_fs::FileSystem;
    use qubit_fs::FsResult;
    use qubit_fs::copy::CopyFailureState;
    use qubit_fs::copy::CopyOptions;
    use qubit_fs::copy::CopyStats;
    use qubit_fs::directory::DeleteOptions;
    use qubit_fs::directory::ListOptions;
    use qubit_fs::directory::ListScope;
    use qubit_fs::error::FsEffectState;
    use qubit_fs::error::FsErrorKind;
    use qubit_fs::error::FsOperation;
    use qubit_fs::metadata::FileKind;
    use qubit_fs::metadata::FileMetadata;
    use qubit_fs::metadata::FileSystemId;
    use qubit_fs::metadata::FileSystemInfo;
    use qubit_fs::metadata::OpenedFileInfo;
    use qubit_fs::path::Path;
    use qubit_fs::path::Path as LogicalPath;
    use qubit_fs::path::PathConstraints;
    use qubit_fs::path::PathSemantics;
    use qubit_fs::read::ReadOptions;
    use qubit_fs::spi::CreateTempDirectoryRequest;
    use qubit_fs::spi::CreateTempFileRequest;
    use qubit_fs::spi::FileSystemSpi;
    use qubit_fs::spi::ListRequest;
    use qubit_fs::spi::OpenedTempDirectory;
    use qubit_fs::spi::OpenedTempFile;
    use qubit_fs::spi::PersistRequest;
    use qubit_fs::spi::ProviderOperation;
    use qubit_fs::spi::ProviderProperties;
    use qubit_fs::spi::SpiPersistFailure;
    use qubit_fs::spi::StatRequest;
    use qubit_fs::spi::StatResponse;
    use qubit_fs::spi::TempResourceSpi;
    use qubit_fs::temp::PersistFailureState;
    use qubit_fs::temp::PersistOptions;
    use qubit_fs::temp::PersistOutcome;
    use qubit_fs::temp::TempOptions;
    use qubit_fs::write::WriteOptions;
    use qubit_local_files::LocalFileSystem;
    use qubit_local_files::options::LocalCopyOptions;
    use qubit_local_files::options::LocalDeleteOptions;
    use qubit_local_files::options::LocalListOptions;
    use qubit_local_files::options::LocalTempCleanupLimits;
    use qubit_local_files::options::LocalTempFileOptions;
    use qubit_local_files::outcome::LocalCopyFailure;
    use qubit_local_files::test_support::install_test_fault;

    use super::FAIL_NEXT_TEMP_PROJECTION;
    use super::LocalFileSystemSpi;
    use super::LocalTempRecoverySpi;
    use super::native_option_call_recording::NativeOptionCall;
    use super::native_option_call_recording::take as take_native_option_calls;
    use crate::LocalTempCleanupControl;
    use crate::LocalTempCleanupResourceLimits;

    /// Direct path conversion failures retain the current request context.
    #[test]
    fn test_direct_stat_path_conversion_failure_retains_request_context_and_known_effect() {
        struct DirectStatErrorProbe {
            inner: LocalFileSystemSpi,
            expected_path: Path,
        }

        impl FileSystemSpi for DirectStatErrorProbe {
            fn properties(&self) -> ProviderProperties {
                self.inner.properties()
            }

            fn stat(&self, request: StatRequest<'_>) -> FsResult<StatResponse> {
                assert_eq!(self.expected_path, *request.path());
                let direct_result = self.inner.stat(request);
                match &direct_result {
                    Ok(_) => panic!("native path conversion must reject the separator"),
                    Err(error) => {
                        assert_eq!(FsErrorKind::InvalidPath, error.kind());
                        assert_eq!(FsOperation::Stat, error.operation());
                        assert_eq!(Some(&self.expected_path), error.path());
                        assert_eq!(Some("local-file"), error.provider());
                        assert_eq!(Some(FsEffectState::Unchanged), error.effect_state());
                        assert!(error.to_string().contains("local native path conversion failed"));
                        assert!(
                            error.source().is_some(),
                            "the original conversion cause remains attached"
                        );
                    }
                }
                direct_result
            }
        }

        let path = Path::parse("/%2F").expect("escaped separator path parses");
        let spi = LocalFileSystemSpi::new(crate::LocalResourcePolicy::unbounded()).expect("local SPI");
        let filesystem = FileSystem::from_spi(DirectStatErrorProbe {
            inner: spi,
            expected_path: path.clone(),
        })
        .expect("facade");
        let error = filesystem.stat(&path).expect_err("native conversion rejects separator");

        assert_eq!(FsErrorKind::InvalidPath, error.kind());
        assert_eq!(FsOperation::Stat, error.operation());
        assert_eq!(Some(&path), error.path());
        assert_eq!(Some("local-file"), error.provider());
        assert_eq!(Some(FsEffectState::Unchanged), error.effect_state());
        assert!(error.to_string().contains("local native path conversion failed"));
        assert!(error.source().is_some(), "the native conversion reason is retained");
    }

    /// A namespace request reaches the SPI and is rejected without a path.
    #[test]
    fn test_list_namespace_option_rejection_retains_request_context() {
        struct DirectListErrorProbe {
            inner: LocalFileSystemSpi,
            list_called: Arc<AtomicBool>,
        }

        impl FileSystemSpi for DirectListErrorProbe {
            fn properties(&self) -> ProviderProperties {
                let local = self.inner.properties();
                ProviderProperties::new(
                    FileSystemInfo::new(
                        local.info().id().clone(),
                        local.info().provider_id(),
                        PathSemantics::ObjectKey,
                    ),
                    local.operations(),
                    local.declared_capabilities(),
                    *local.limits(),
                    PathConstraints::either(),
                    local.symlink_policy(),
                )
                .expect("flat probe properties")
            }

            fn stat(&self, request: StatRequest<'_>) -> FsResult<StatResponse> {
                self.inner.stat(request)
            }

            fn list(&self, request: ListRequest<'_>) -> FsResult<qubit_fs::spi::OpenedDirectoryStream> {
                self.list_called.store_seq_cst(true);
                let direct_result = self.inner.list(request);
                if let Err(error) = &direct_result {
                    assert_eq!(FsErrorKind::InvalidOptions, error.kind());
                    assert_eq!(FsOperation::List, error.operation());
                    assert_eq!(None, error.path());
                    assert_eq!(Some("local-file"), error.provider());
                    assert_eq!(Some(FsEffectState::Unchanged), error.effect_state());
                    assert!(error.to_string().contains("requires a directory path"));
                    assert!(error.source().is_none());
                }
                direct_result
            }
        }

        let inner = LocalFileSystemSpi::new(crate::LocalResourcePolicy::unbounded()).expect("local SPI");
        let list_called = Arc::new(AtomicBool::new(false));
        let spi = DirectListErrorProbe {
            inner,
            list_called: Arc::clone(&list_called),
        };
        let scope = ListScope::Namespace;
        let filesystem = FileSystem::from_spi(spi).expect("facade");
        let error = filesystem
            .list(
                &scope,
                qubit_fs::directory::ListOptions::default()
                    .with_recursive(true)
                    .with_max_depth(None),
            )
            .expect_err("local listing requires a directory path");

        assert_eq!(FsErrorKind::InvalidOptions, error.kind());
        assert_eq!(FsOperation::List, error.operation());
        assert_eq!(None, error.path());
        assert_eq!(Some("local-file"), error.provider());
        assert!(
            list_called.load_seq_cst(),
            "the facade must dispatch this request to the SPI: {error}"
        );
        assert_eq!(Some(FsEffectState::Unchanged), error.effect_state());
        assert!(error.to_string().contains("requires a directory path"));
        assert!(error.source().is_none(), "option rejection has no wrapped cause");
    }

    struct RecoverySessionProbe {
        inner: LocalFileSystemSpi,
    }

    impl FileSystemSpi for RecoverySessionProbe {
        fn properties(&self) -> ProviderProperties {
            self.inner.properties()
        }

        fn stat(&self, request: StatRequest<'_>) -> FsResult<StatResponse> {
            self.inner.stat(request)
        }

        fn create_temp_file(&self, _request: CreateTempFileRequest) -> FsResult<OpenedTempFile> {
            let owner = LocalFileSystem::host()
                .expect("host filesystem")
                .create_temp_file()
                .expect("native temporary file");
            let info = OpenedFileInfo::new(
                self.inner.properties().info().id().clone(),
                Path::parse("/recovery-session").expect("valid logical path"),
            )
            .with_metadata(FileMetadata::new(FileKind::File));
            Ok(OpenedTempFile::new(
                info,
                Box::new(LocalTempRecoverySpi::file(owner, false, "local-file".to_owned())),
            ))
        }
    }

    fn recovery_session_filesystem() -> FileSystem {
        let inner = LocalFileSystemSpi::new(crate::LocalResourcePolicy::unbounded()).expect("local SPI");
        FileSystem::from_spi(RecoverySessionProbe { inner }).expect("facade")
    }

    struct RecoveryRequestProbe {
        inner: LocalTempRecoverySpi,
        calls: Arc<Mutex<Vec<FsOperation>>>,
        expected_operation: FsOperation,
        expected_state: PersistFailureState,
        expected_target: PathBuf,
        original_target: Option<Vec<u8>>,
        source_path: PathBuf,
        original_source: Option<Vec<u8>>,
        surviving_entries: Vec<(PathBuf, Vec<u8>)>,
        retry_cleanup: bool,
    }

    impl TempResourceSpi for RecoveryRequestProbe {
        fn persist(&mut self, request: PersistRequest<'_>) -> Result<PersistOutcome, SpiPersistFailure> {
            self.calls
                .lock()
                .expect("recovery probe calls")
                .push(FsOperation::PersistTemp);
            let result = self.inner.persist(request);
            assert_recovery_request_failure(&result, self.expected_operation, self.expected_state);
            assert_target_unchanged(&self.expected_target, self.original_target.as_deref());
            assert_target_unchanged(&self.source_path, self.original_source.as_deref());
            assert_surviving_entries(&self.surviving_entries);
            if self.retry_cleanup {
                self.inner
                    .cleanup()
                    .expect("retained cleanup owner retries successfully");
            }
            result
        }

        fn keep(&mut self) -> Result<PersistOutcome, SpiPersistFailure> {
            self.calls
                .lock()
                .expect("recovery probe calls")
                .push(FsOperation::KeepTemp);
            let result = self.inner.keep();
            assert_recovery_request_failure(&result, self.expected_operation, self.expected_state);
            assert_target_unchanged(&self.expected_target, self.original_target.as_deref());
            assert_target_unchanged(&self.source_path, self.original_source.as_deref());
            assert_surviving_entries(&self.surviving_entries);
            if self.retry_cleanup {
                self.inner
                    .cleanup()
                    .expect("retained cleanup owner retries successfully");
            }
            result
        }

        fn cleanup(&mut self) -> FsResult<()> {
            self.inner.cleanup()
        }
    }

    fn assert_target_unchanged(target: &std::path::Path, contents: Option<&[u8]>) {
        match contents {
            Some(contents) => assert_eq!(
                contents,
                std::fs::read(target)
                    .unwrap_or_else(|error| { panic!("target {} probe failed: {error}", target.display()) })
            ),
            None => match std::fs::read(target) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => panic!("target probe failed: {error}"),
                Ok(_) => panic!("released target remains absent"),
            },
        }
    }

    fn read_optional_target(target: &std::path::Path) -> Option<Vec<u8>> {
        match std::fs::read(target) {
            Ok(contents) => Some(contents),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => panic!("target {} probe failed: {error}", target.display()),
        }
    }

    fn assert_surviving_entries(entries: &[(PathBuf, Vec<u8>)]) {
        for (path, contents) in entries {
            assert_eq!(contents, &std::fs::read(path).expect("surviving entry remains present"));
        }
    }

    fn assert_recovery_request_failure(
        result: &Result<PersistOutcome, SpiPersistFailure>,
        operation: FsOperation,
        state: PersistFailureState,
    ) {
        let failure = match result {
            Ok(_) => panic!("cleanup-only recovery must reject publication requests"),
            Err(failure) => failure,
        };
        assert_eq!(state, failure.state());
        assert_eq!(FsErrorKind::InvalidState, failure.error().kind());
        assert_eq!(operation, failure.error().operation());
        assert_eq!(None, failure.error().path());
        assert_eq!(Some("local-file"), failure.error().provider());
        assert_eq!(Some(FsEffectState::Unchanged), failure.error().effect_state());
        assert!(failure.error().to_string().contains("permits cleanup only"));
    }

    /// Recovery requests report the raw SPI operation and current cleanup
    /// ownership before facade lifecycle state can normalize the failure.
    #[test]
    fn test_recovery_session_persist_and_keep_report_owner_state_at_spi_return() {
        for (keep, cleanup_state, fail_cleanup, replace_source) in [
            (
                false,
                PersistFailureState::NotPublishedSourceCleanupRequired,
                false,
                false,
            ),
            (
                true,
                PersistFailureState::NotPublishedSourceCleanupRequired,
                false,
                false,
            ),
            (
                false,
                PersistFailureState::NotPublishedSourceCleanupRequired,
                true,
                false,
            ),
            (
                true,
                PersistFailureState::NotPublishedSourceCleanupRequired,
                true,
                false,
            ),
            (false, PersistFailureState::NotPublishedSourceIndeterminate, false, true),
            (true, PersistFailureState::NotPublishedSourceIndeterminate, false, true),
            (false, PersistFailureState::NotPublishedSourceReleased, false, false),
            (true, PersistFailureState::NotPublishedSourceReleased, false, false),
        ] {
            let root = tempfile::tempdir().expect("fixture root");
            let target_native = root.path().join("published");
            std::fs::write(&target_native, b"unchanged").expect("target sentinel");
            let target = crate::host_path_to_logical(&target_native).expect("logical target");
            let owner = LocalFileSystem::host()
                .expect("host filesystem")
                .create_temp_file_with_options(&LocalTempFileOptions::new().with_parent(root.path()))
                .expect("native temporary file");
            let source = owner.path().to_path_buf();
            let original_source = std::fs::read(&source).expect("original source contents");
            let generated_keep_target = owner
                .creation_parent()
                .join(owner.path().file_name().expect("native temporary filename"));
            assert_ne!(source, generated_keep_target, "keep target is distinct from source");
            let keep_sentinel = b"keep source remains unchanged";
            std::fs::write(&generated_keep_target, keep_sentinel).expect("keep target sentinel");
            let mut surviving_entries = Vec::new();
            let mut recovery = LocalTempRecoverySpi::file(owner, false, "local-file".to_owned());
            if fail_cleanup {
                let cleanup_fault = install_test_fault("temp-file-sandbox-remove").expect("cleanup fault");
                let cleanup_error = recovery
                    .cleanup()
                    .expect_err("injected sandbox removal failure retains owner");
                assert_eq!(FsOperation::CleanupTemp, cleanup_error.operation());
                assert!(cleanup_error.source().is_some(), "native cleanup cause is preserved");
                drop(cleanup_fault);
            } else if cleanup_state == PersistFailureState::NotPublishedSourceReleased {
                recovery.cleanup().expect("cleanup releases this recovery owner");
            } else if replace_source {
                let moved = root.path().join("moved-source");
                std::fs::rename(&source, &moved).expect("move original source");
                std::fs::write(&source, b"replacement survives").expect("install replacement");
                let cleanup_error = recovery.cleanup().expect_err("identity loss rejects cleanup");
                assert_eq!(FsOperation::CleanupTemp, cleanup_error.operation());
                assert!(cleanup_error.source().is_some(), "native cleanup cause is preserved");
                assert_eq!(Some(FsEffectState::Unchanged), cleanup_error.effect_state());
                surviving_entries.push((source.clone(), b"replacement survives".to_vec()));
                surviving_entries.push((moved, original_source.clone()));
            }
            let keep_target_state = read_optional_target(&generated_keep_target);
            let source_state = read_optional_target(&source);
            let operation = if keep {
                FsOperation::KeepTemp
            } else {
                FsOperation::PersistTemp
            };
            let expected_state = cleanup_state;
            let calls = Arc::new(Mutex::new(Vec::new()));
            let properties = LocalFileSystemSpi::new(crate::LocalResourcePolicy::unbounded())
                .expect("local SPI")
                .properties();
            let probe = RecoveryRequestProbe {
                inner: recovery,
                calls: Arc::clone(&calls),
                expected_operation: operation,
                expected_state,
                expected_target: if keep { generated_keep_target } else { target_native },
                original_target: if keep {
                    keep_target_state
                } else {
                    Some(b"unchanged".to_vec())
                },
                source_path: source.clone(),
                original_source: source_state,
                surviving_entries,
                retry_cleanup: fail_cleanup,
            };
            let filesystem = FileSystem::from_spi(RecoveryRequestFilesystemProbe {
                properties,
                temp: Mutex::new(Some(Box::new(probe))),
            })
            .expect("facade");
            let mut temporary = filesystem
                .create_temp_file(TempOptions::default())
                .expect("recovery-backed temporary file");
            if keep {
                let _failure = temporary.keep().expect_err("keep must be rejected at the SPI");
            } else {
                let _failure = temporary
                    .persist(&target, PersistOptions::default())
                    .expect_err("persist must be rejected at the SPI");
            }
            assert_eq!(vec![operation], *calls.lock().expect("recovery probe calls"));
        }
    }

    struct RecoveryRequestFilesystemProbe {
        properties: ProviderProperties,
        temp: Mutex<Option<Box<dyn TempResourceSpi>>>,
    }

    impl FileSystemSpi for RecoveryRequestFilesystemProbe {
        fn properties(&self) -> ProviderProperties {
            self.properties.clone()
        }

        fn stat(&self, request: StatRequest<'_>) -> FsResult<StatResponse> {
            LocalFileSystemSpi::new(crate::LocalResourcePolicy::unbounded())?.stat(request)
        }

        fn create_temp_file(&self, _request: CreateTempFileRequest) -> FsResult<OpenedTempFile> {
            let temp = self
                .temp
                .lock()
                .expect("temp probe mutex")
                .take()
                .expect("one temp owner");
            let info = OpenedFileInfo::new(
                self.properties.info().id().clone(),
                Path::parse("/recovery-session").expect("valid logical path"),
            )
            .with_metadata(FileMetadata::new(FileKind::File));
            Ok(OpenedTempFile::new(info, temp))
        }
    }

    /// Cleanup-only sessions reject persist while preserving cleanup access.
    #[test]
    fn test_recovery_session_rejects_persist_and_retains_cleanup() {
        let filesystem = recovery_session_filesystem();
        let mut temporary = filesystem
            .create_temp_file(TempOptions::default())
            .expect("recovery-backed temporary file");
        let target = Path::parse("/published").expect("valid target");

        let failure = temporary
            .persist(&target, PersistOptions::default())
            .expect_err("cleanup-only session must reject persist");
        assert_eq!(PersistFailureState::NotPublishedSourceCleanupRequired, failure.state());
        assert_eq!(FsErrorKind::InvalidState, failure.error().kind());
        assert_eq!(FsOperation::PersistTemp, failure.error().operation());
        assert_eq!(Some("local-file"), failure.error().provider());
        assert_eq!(Some(FsEffectState::Unchanged), failure.error().effect_state());
        assert!(failure.error().to_string().contains("permits cleanup only"));
        temporary.cleanup().expect("retained cleanup authority");
    }

    /// Cleanup-only sessions reject keep while preserving cleanup access.
    #[test]
    fn test_recovery_session_rejects_keep_and_retains_cleanup() {
        let filesystem = recovery_session_filesystem();
        let mut temporary = filesystem
            .create_temp_file(TempOptions::default())
            .expect("recovery-backed temporary file");

        let failure = temporary.keep().expect_err("cleanup-only session must reject keep");
        assert_eq!(PersistFailureState::NotPublishedSourceCleanupRequired, failure.state());
        assert_eq!(FsErrorKind::InvalidState, failure.error().kind());
        assert_eq!(FsOperation::KeepTemp, failure.error().operation());
        assert_eq!(Some("local-file"), failure.error().provider());
        assert_eq!(Some(FsEffectState::Unchanged), failure.error().effect_state());
        assert!(failure.error().to_string().contains("permits cleanup only"));
        temporary.cleanup().expect("retained cleanup authority");
    }

    /// Public temporary creation retains native ownership when logical path
    /// projection fails after successful native creation.
    #[test]
    fn test_temp_projection_failure_retains_cleanup_only_recovery_for_file_and_directory() {
        for directory in [false, true] {
            let root = tempfile::tempdir().expect("fixture root");
            let cleanup_control = directory.then(|| {
                LocalTempCleanupControl::new(Some(LocalTempCleanupResourceLimits::new(
                    4,
                    16,
                    4_096,
                    Duration::from_secs(30),
                )))
            });
            let mut spi = LocalFileSystemSpi::new(crate::LocalResourcePolicy::unbounded()).expect("local SPI");
            if let Some(control) = &cleanup_control {
                spi = spi.with_temp_cleanup_control(control.clone());
            }
            let filesystem = FileSystem::from_spi(spi).expect("facade");
            let parent = crate::host_path_to_logical(root.path()).expect("host parent");
            FAIL_NEXT_TEMP_PROJECTION.with(|failed| failed.set(true));

            let mut failure = if directory {
                filesystem
                    .create_temp_directory(TempOptions::default().with_parent(Some(parent.clone())))
                    .expect_err("directory path projection should fail")
            } else {
                filesystem
                    .create_temp_file(TempOptions::default().with_parent(Some(parent.clone())))
                    .expect_err("file path projection should fail")
            };

            assert_eq!(qubit_fs::error::OpenFailureStage::ProviderOpen, failure.stage());
            assert_eq!(FsErrorKind::ProviderContractViolation, failure.error().kind());
            assert_eq!(FsOperation::CreateTemp, failure.error().operation());
            assert_eq!(Some(&parent), failure.error().path());
            assert_eq!(Some("local-file"), failure.error().provider());
            assert_eq!(Some(FsEffectState::PartiallyApplied), failure.error().effect_state());
            assert!(
                failure
                    .error()
                    .to_string()
                    .contains("injected temporary path projection failure")
            );
            assert!(
                failure
                    .error()
                    .source()
                    .is_some_and(|cause| cause.to_string().contains("injected temporary path projection failure")),
                "the original projection cause remains attached"
            );
            assert!(failure.recovery().is_some(), "native cleanup owner must be retained");

            let recovery_fault = install_test_fault(if directory {
                "temp-directory-sandbox-remove"
            } else {
                "temp-file-sandbox-remove"
            })
            .expect("one-shot cleanup fault");
            let recovery = failure.recovery_mut().expect("cleanup-only recovery session");
            assert!(recovery.cleanup().is_err(), "first cleanup attempt is injected to fail");
            drop(recovery_fault);
            if let Some(control) = cleanup_control {
                control.set_limits(Some(LocalTempCleanupResourceLimits::new(0, 0, 0, Duration::ZERO)));
                assert_eq!(
                    FsErrorKind::Timeout,
                    recovery
                        .cleanup()
                        .expect_err("shared cleanup limits apply to recovery")
                        .kind()
                );
                control.set_limits(None);
            }
            recovery.cleanup().expect("the same session retries cleanup");
            assert_eq!(0, std::fs::read_dir(root.path()).expect("parent listing").count());
        }
    }

    /// Directory recovery refreshes shared limits before its native owner is
    /// dropped, so Drop uses the latest cleanup snapshot exactly once.
    #[test]
    fn test_temp_directory_projection_recovery_drop_refreshes_cleanup_limits() {
        for (tighten, limits) in [
            (
                true,
                LocalTempCleanupResourceLimits::new(0, 16, 4_096, Duration::from_secs(30)),
            ),
            (
                false,
                LocalTempCleanupResourceLimits::new(4, 16, 4_096, Duration::from_secs(30)),
            ),
        ] {
            let root = tempfile::tempdir().expect("fixture root");
            let initial_max_entries = if tighten { 4 } else { 0 };
            let control = LocalTempCleanupControl::new(Some(LocalTempCleanupResourceLimits::new(
                initial_max_entries,
                16,
                4_096,
                Duration::from_secs(30),
            )));
            let spi = LocalFileSystemSpi::new(crate::LocalResourcePolicy::unbounded())
                .expect("local SPI")
                .with_temp_cleanup_control(control.clone());
            let filesystem = FileSystem::from_spi(spi).expect("facade");
            let parent = crate::host_path_to_logical(root.path()).expect("host parent");
            FAIL_NEXT_TEMP_PROJECTION.with(|failed| failed.set(true));
            let mut failure = filesystem
                .create_temp_directory(TempOptions::default().with_parent(Some(parent)))
                .expect_err("directory projection should fail");
            let recovery = failure.take_recovery().expect("cleanup recovery owner");
            let sandbox = std::fs::read_dir(root.path())
                .expect("fixture listing")
                .next()
                .expect("created sandbox")
                .expect("sandbox entry")
                .path();
            let native_directory = std::fs::read_dir(&sandbox)
                .expect("sandbox listing")
                .next()
                .expect("created native directory")
                .expect("native directory entry")
                .path();
            std::fs::write(native_directory.join("entry"), b"payload").expect("native child");
            control.set_limits(Some(limits));
            drop(recovery);

            if tighten {
                assert!(native_directory.exists(), "tightened budget preserves the directory");
                assert!(sandbox.exists(), "tightened budget preserves its sandbox");
            } else {
                assert!(!native_directory.exists(), "relaxed budget removes the directory");
                assert!(!sandbox.exists(), "relaxed budget removes its sandbox");
            }
        }
    }

    /// Legacy-only adapter that exercises FileSystemSpi's default recovery
    /// bridge while delegating creation to the local provider's old methods.
    struct LegacyTempFileSystemSpi(LocalFileSystemSpi);

    impl FileSystemSpi for LegacyTempFileSystemSpi {
        fn properties(&self) -> ProviderProperties {
            FileSystemSpi::properties(&self.0)
        }

        fn stat(&self, request: StatRequest<'_>) -> FsResult<StatResponse> {
            FileSystemSpi::stat(&self.0, request)
        }

        fn create_temp_file(&self, request: CreateTempFileRequest) -> FsResult<OpenedTempFile> {
            FileSystemSpi::create_temp_file(&self.0, request)
        }

        fn create_temp_directory(&self, request: CreateTempDirectoryRequest) -> FsResult<OpenedTempDirectory> {
            FileSystemSpi::create_temp_directory(&self.0, request)
        }
    }

    #[test]
    fn test_legacy_temp_methods_remain_compatible_with_default_recovery_bridge() {
        let filesystem = FileSystem::from_spi(LegacyTempFileSystemSpi(
            LocalFileSystemSpi::new(crate::LocalResourcePolicy::unbounded()).expect("local SPI"),
        ))
        .expect("facade");

        let file = filesystem
            .create_temp_file(TempOptions::default())
            .expect("legacy temp-file method must create a validated resource");
        let file_path = file.path().clone();
        assert_eq!(
            FileKind::File,
            filesystem.stat(&file_path).expect("file metadata").kind().clone()
        );
        drop(file);
        assert_eq!(
            FsErrorKind::NotFound,
            filesystem
                .stat(&file_path)
                .expect_err("dropped file must be cleaned")
                .kind()
        );

        let directory = filesystem
            .create_temp_directory(TempOptions::default())
            .expect("legacy temp-directory method must create a validated resource");
        let directory_path = directory.path().clone();
        assert_eq!(
            FileKind::Directory,
            filesystem
                .stat(&directory_path)
                .expect("directory metadata")
                .kind()
                .clone()
        );
        drop(directory);
        assert_eq!(
            FsErrorKind::NotFound,
            filesystem
                .stat(&directory_path)
                .expect_err("dropped directory must be cleaned")
                .kind()
        );

        let invalid_parent = Path::parse("/%2F").expect("escaped separator path parses logically");
        let file_error = filesystem
            .create_temp_file(TempOptions::default().with_parent(Some(invalid_parent.clone())))
            .expect_err("legacy temp-file method must map invalid Host parent errors");
        assert_eq!(FsErrorKind::InvalidPath, file_error.error().kind());
        assert_eq!(FsOperation::CreateTemp, file_error.error().operation());
        assert_eq!(Some(&invalid_parent), file_error.error().path());
        assert_eq!(Some("local-file"), file_error.error().provider());

        let directory_error = filesystem
            .create_temp_directory(TempOptions::default().with_parent(Some(invalid_parent.clone())))
            .expect_err("legacy temp-directory method must map invalid Host parent errors");
        assert_eq!(FsErrorKind::InvalidPath, directory_error.error().kind());
        assert_eq!(FsOperation::CreateTemp, directory_error.error().operation());
        assert_eq!(Some(&invalid_parent), directory_error.error().path());
        assert_eq!(Some("local-file"), directory_error.error().provider());
    }

    #[test]
    fn test_host_temp_parent_mapping_failure_is_contextualized_for_file_and_directory() {
        let filesystem =
            FileSystem::from_spi(LocalFileSystemSpi::new(crate::LocalResourcePolicy::unbounded()).expect("local SPI"))
                .expect("facade");
        // A logical escaped slash is a valid Path spelling, but cannot be
        // represented as one native path component by the Host mapper.
        let parent = Path::parse("/%2F").expect("escaped separator path parses logically");

        let file_error = filesystem
            .create_temp_file(TempOptions::default().with_parent(Some(parent.clone())))
            .expect_err("Host temp file parent must reject an encoded native separator");
        assert_eq!(FsErrorKind::InvalidPath, file_error.error().kind());
        assert_eq!(FsOperation::CreateTemp, file_error.error().operation());
        assert_eq!(Some(&parent), file_error.error().path());
        assert_eq!(Some("local-file"), file_error.error().provider());
        assert_eq!(Some(FsEffectState::Unchanged), file_error.error().effect_state());
        assert!(
            file_error
                .error()
                .to_string()
                .contains("local native path conversion failed")
        );

        let directory_error = filesystem
            .create_temp_directory(TempOptions::default().with_parent(Some(parent.clone())))
            .expect_err("Host temp directory parent must reject an encoded native separator");
        assert_eq!(FsErrorKind::InvalidPath, directory_error.error().kind());
        assert_eq!(FsOperation::CreateTemp, directory_error.error().operation());
        assert_eq!(Some(&parent), directory_error.error().path());
        assert_eq!(Some("local-file"), directory_error.error().provider());
        assert_eq!(Some(FsEffectState::Unchanged), directory_error.error().effect_state());
        assert!(
            directory_error
                .error()
                .to_string()
                .contains("local native path conversion failed")
        );
    }

    #[test]
    fn test_impossible_rooted_copy_coordinate_becomes_contract_violation() {
        let root = tempfile::tempdir().expect("root should exist");
        let spi = LocalFileSystemSpi::rooted(
            FileSystemId::new("impossible-copy-coordinate").expect("id should be valid"),
            root.path(),
            crate::LocalResourcePolicy::unbounded(),
        )
        .expect("rooted SPI should open");
        let source = LogicalPath::parse("/request-source").expect("source should parse");
        let target = LogicalPath::parse("/request-target").expect("target should parse");
        let native_failure = spi
            .native
            .copy_with_options(
                std::path::Path::new("missing-source"),
                std::path::Path::new("native-target"),
                &LocalCopyOptions::new(),
            )
            .expect_err("missing source should produce a native typed copy failure");
        let state = super::local_outcome_mapper::copy_failure_state(native_failure.state());
        let partial_stats = super::local_outcome_mapper::copy_stats(*native_failure.partial_stats());
        let failure = spi
            .project_copy_failure_paths(
                native_failure,
                state,
                partial_stats,
                (Some(std::path::Path::new("../escape")), None),
                (&source, &target),
            )
            .expect_err("impossible native coordinate must become a provider contract violation");

        assert_eq!(FsErrorKind::ProviderContractViolation, failure.error().kind());
        assert_eq!(Some(&source), failure.error().path());
        assert_eq!(Some(&target), failure.error().target());
        assert_eq!(Some("local-file"), failure.error().provider());
        assert_eq!(Some(FsEffectState::Unchanged), failure.error().effect_state());
        assert!(
            failure
                .error()
                .source()
                .and_then(|source| source.downcast_ref::<LocalCopyFailure>())
                .is_some()
        );
        let (error, state, partial_stats) = failure.into_parts();
        assert_eq!(CopyFailureState::Unchanged, state);
        assert_eq!(CopyStats::default(), partial_stats);
        assert_eq!(FsErrorKind::ProviderContractViolation, error.kind());
    }

    #[test]
    fn test_execution_options_are_applied_for_host_and_rooted_facades() {
        use qubit_io::Input;
        use qubit_io::Output;
        for rooted in [false, true] {
            for (timeout, attempts) in [
                (None, None),
                (Some(Duration::ZERO), Some(1usize)),
                (Some(Duration::from_millis(250)), Some(32usize)),
            ] {
                let root = tempfile::tempdir().expect("root");
                let payload: &[u8] = b"execution-policy-payload";
                std::fs::write(root.path().join("source"), payload).expect("source");
                let policy = crate::LocalResourcePolicy::unbounded()
                    .with_open_retry_timeout(timeout)
                    .with_temp_max_attempts(attempts.map(|n| NonZeroUsize::new(n).expect("positive")));
                let inner = if rooted {
                    LocalFileSystemSpi::rooted(FileSystemId::new("option-probe").unwrap(), root.path(), policy).unwrap()
                } else {
                    LocalFileSystemSpi::new(policy).unwrap()
                };
                let parent = if rooted {
                    LogicalPath::parse("/temp-parent/child").unwrap()
                } else {
                    crate::host_path_to_logical(&root.path().join("temp-parent/child")).unwrap()
                };
                let expected_native_parent = inner.native_temp_parent(&parent).unwrap();
                let cleanup_limits = LocalTempCleanupResourceLimits::new(2, 8, 4_096, Duration::from_secs(5));
                let inner = inner.with_temp_cleanup_control(LocalTempCleanupControl::new(Some(cleanup_limits)));
                let fs = FileSystem::from_spi(inner).expect("facade");
                let expected_id = fs.properties().info().id().clone();
                assert_eq!(if rooted { "option-probe" } else { "local-host" }, expected_id.as_str());
                let src = if rooted {
                    LogicalPath::parse("/source").unwrap()
                } else {
                    crate::host_path_to_logical(&root.path().join("source")).unwrap()
                };
                let mut reader = fs.open_reader(&src, ReadOptions::default()).unwrap();
                assert_eq!(
                    vec![NativeOptionCall::Read {
                        open_retry_timeout: timeout,
                    }],
                    take_native_option_calls(),
                    "sequential reader must pass the configured timeout to the native call",
                );
                assert_eq!(&expected_id, reader.info().filesystem_id());
                let mut bytes = vec![0; payload.len()];
                reader.read_fully(&mut bytes).unwrap();
                assert_eq!(payload, bytes);
                let mut random = fs.open_random_access_reader(&src, ReadOptions::default()).unwrap();
                assert_eq!(
                    vec![NativeOptionCall::Read {
                        open_retry_timeout: timeout,
                    }],
                    take_native_option_calls(),
                    "random reader must pass the configured timeout to the native call",
                );
                assert_eq!(&expected_id, random.info().filesystem_id());
                let mut bytes = vec![0; payload.len()];
                assert_eq!(payload.len(), random.read_at(0, &mut bytes).unwrap());
                assert_eq!(payload, bytes);
                let target = if rooted {
                    LogicalPath::parse("/written").unwrap()
                } else {
                    crate::host_path_to_logical(&root.path().join("written")).unwrap()
                };
                let mut writer = fs.open_writer(&target, WriteOptions::default()).unwrap();
                assert_eq!(
                    vec![NativeOptionCall::Write {
                        open_retry_timeout: timeout,
                    }],
                    take_native_option_calls(),
                    "writer must pass the configured timeout to the native call",
                );
                assert_eq!(&expected_id, writer.info().filesystem_id());
                writer.write_fully(payload).unwrap();
                writer.commit().unwrap();
                assert_eq!(payload, std::fs::read(root.path().join("written")).unwrap());
                let temp_options = TempOptions::new()
                    .with_parent(Some(parent))
                    .with_prefix("probe-")
                    .with_suffix(".tmp")
                    .with_create_parent(true);
                let mut temp_file = fs.create_temp_file(temp_options.clone()).unwrap();
                assert_eq!(
                    vec![NativeOptionCall::TempFile {
                        max_attempts: attempts,
                        prefix: Some("probe-".to_owned()),
                        suffix: Some(".tmp".to_owned()),
                        parent: Some(expected_native_parent.clone()),
                        creates_parent: true,
                    }],
                    take_native_option_calls(),
                    "temporary-file creation must pass generated options to the native call",
                );
                let temp_file_path = temp_file.path().clone();
                assert!(
                    fs.stat(&temp_file_path).is_ok(),
                    "created temp file is visible through the facade"
                );
                temp_file.cleanup().unwrap();
                assert_eq!(
                    FsErrorKind::NotFound,
                    fs.stat(&temp_file_path)
                        .expect_err("cleaned temp file must be absent")
                        .kind(),
                );
                let mut temp_dir = fs.create_temp_directory(temp_options).unwrap();
                assert_eq!(
                    vec![NativeOptionCall::TempDirectory {
                        max_attempts: attempts,
                        prefix: Some("probe-".to_owned()),
                        suffix: Some(".tmp".to_owned()),
                        parent: Some(expected_native_parent),
                        creates_parent: true,
                        cleanup_limits: LocalTempCleanupLimits::new()
                            .with_max_depth(2)
                            .with_max_entries(8)
                            .with_max_pending_path_bytes(4_096)
                            .with_deadline(Duration::from_secs(5)),
                    }],
                    take_native_option_calls(),
                    "temporary-directory creation must pass generated options to the native call",
                );
                let temp_directory_path = temp_dir.path().clone();
                assert!(
                    fs.stat(&temp_directory_path).is_ok(),
                    "created temp directory is visible through the facade"
                );
                temp_dir.cleanup().unwrap();
                assert_eq!(
                    FsErrorKind::NotFound,
                    fs.stat(&temp_directory_path)
                        .expect_err("cleaned temp directory must be absent")
                        .kind(),
                );
            }
        }
    }

    /// The local SPI construction path retains a validated provider snapshot.
    #[test]
    fn test_properties_snapshot_returns_provider_properties() {
        let native = LocalFileSystem::host().expect("host native filesystem should construct");
        let id = FileSystemId::new("local-test").expect("test filesystem identity should be valid");
        let snapshot: ProviderProperties = LocalFileSystemSpi::properties_snapshot(id, "local-file", &native)
            .expect("provider properties should validate");

        assert!(snapshot.operations().supports(ProviderOperation::OpenReader));
    }
    /// Complete nonrecursive requests cannot inherit recursive native defaults.
    #[test]
    fn test_request_list_behavior_is_not_inherited_from_native_defaults() {
        let root = tempfile::tempdir().expect("isolated fixture");
        std::fs::create_dir(root.path().join("nested")).expect("nested directory");
        std::fs::write(root.path().join("nested/file"), b"payload").expect("nested file");
        let mut spi = LocalFileSystemSpi::rooted(
            FileSystemId::new("list-request").expect("identity"),
            root.path(),
            crate::LocalResourcePolicy::unbounded(),
        )
        .expect("SPI");
        spi.native
            .set_default_list_options(LocalListOptions::new().with_recursive())
            .expect("native defaults");
        let filesystem = FileSystem::from_spi(spi).expect("facade");
        let mut entries = filesystem
            .list(
                &ListScope::Path((Path::parse("/").expect("root path")).clone()),
                ListOptions::default(),
            )
            .expect("listing");
        assert!(entries.next_entry().expect("first entry").is_some());
        assert!(
            entries.next_entry().expect("end of nonrecursive listing").is_none(),
            "nonrecursive request must exclude nested file"
        );
    }

    /// A complete delete request cannot inherit missing-ok or recursive
    /// defaults.
    #[test]
    fn test_request_delete_behavior_is_not_inherited_from_native_defaults() {
        let root = tempfile::tempdir().expect("isolated fixture");
        std::fs::create_dir(root.path().join("nested")).expect("nested directory");
        std::fs::write(root.path().join("nested/file"), b"payload").expect("nested file");
        let mut spi = LocalFileSystemSpi::rooted(
            FileSystemId::new("delete-request").expect("identity"),
            root.path(),
            crate::LocalResourcePolicy::unbounded(),
        )
        .expect("SPI");
        spi.native
            .set_default_delete_options(LocalDeleteOptions::new().with_recursive().with_missing_ok())
            .expect("native defaults");
        let filesystem = FileSystem::from_spi(spi).expect("facade");
        assert!(
            filesystem
                .delete_directory(&Path::parse("/absent").expect("missing path"), DeleteOptions::default())
                .is_err()
        );
        assert!(
            filesystem
                .delete_directory(&Path::parse("/nested").expect("nested path"), DeleteOptions::default())
                .is_err()
        );
        assert!(root.path().join("nested/file").exists());
    }

    /// Copy requests own parent creation even if the native default enables it.
    #[test]
    fn test_request_copy_behavior_is_not_inherited_from_native_defaults() {
        let root = tempfile::tempdir().expect("isolated fixture");
        std::fs::write(root.path().join("source"), b"payload").expect("source file");
        let mut spi = LocalFileSystemSpi::rooted(
            FileSystemId::new("copy-request").expect("identity"),
            root.path(),
            crate::LocalResourcePolicy::unbounded(),
        )
        .expect("SPI");
        spi.native
            .set_default_copy_options(LocalCopyOptions::new().with_tree_source().with_create_parent())
            .expect("native defaults");
        let filesystem = FileSystem::from_spi(spi).expect("facade");
        let result = filesystem.copy(
            &Path::parse("/source").expect("source path"),
            &Path::parse("/absent/target").expect("target path"),
            CopyOptions::file().with_create_parent(false),
        );
        assert!(result.is_err(), "request must not create missing parents");
        assert!(!root.path().join("absent").exists());
    }
}
