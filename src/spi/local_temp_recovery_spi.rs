// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Cleanup-only SPI for recovery after a temporary-resource creation failure.

use qubit_fs::error::FsEffectState;
use qubit_fs::error::FsError;
use qubit_fs::error::FsErrorKind;
use qubit_fs::error::FsOperation;
use qubit_fs::error::FsResult;
use qubit_fs::spi::PersistRequest;
use qubit_fs::spi::SpiPersistFailure;
use qubit_fs::spi::TempResourceSpi;
use qubit_fs::temp::PersistFailureState;
use qubit_fs::temp::PersistOutcome;
use qubit_local_files::LocalTempDirectory;
use qubit_local_files::LocalTempFile;
use qubit_local_files::LocalTempRecovery;
use qubit_local_files::outcome::LocalTempSourceState;
use qubit_local_files::path::LocalFileSystemScope;

use crate::LocalTempCleanupControl;
use crate::LocalTempCleanupResourceLimits;
use crate::path::local_path_mapper;
use crate::spi::error_mapper;
use crate::spi::internal::LocalTempOwner;
use crate::spi::local_temp_resource_spi::cleanup_error;

/// Cleanup-only provider session for a partially created temporary object.
pub(crate) struct LocalTempRecoverySpi {
    /// Native cleanup authority retained until cleanup succeeds.
    owner: Option<LocalTempOwner>,
    /// Whether cleanup paths must be projected relative to a Rooted authority.
    rooted: bool,
    /// Provider identity attached to cleanup failures.
    provider_id: String,
    /// Shared limits refreshed before each retained directory cleanup.
    cleanup_control: Option<LocalTempCleanupControl>,
}

impl LocalTempRecoverySpi {
    /// Wraps a native recovery owner in a cleanup-only provider session.
    ///
    /// # Parameters
    ///
    /// - `owner`: Native authority for retrying cleanup.
    /// - `rooted`: Whether the owner belongs to a Rooted filesystem.
    /// - `provider_id`: Provider identity attached to cleanup failures.
    /// - `cleanup_control`: Shared directory limits refreshed before a
    ///   directory cleanup attempt.
    pub(crate) fn new(
        owner: LocalTempRecovery,
        rooted: bool,
        provider_id: String,
        cleanup_control: Option<LocalTempCleanupControl>,
    ) -> Self {
        Self {
            owner: Some(LocalTempOwner::Recovery(owner)),
            rooted,
            provider_id,
            cleanup_control,
        }
    }

    /// Retains a successfully created file whose logical path could not be
    /// projected.
    ///
    /// # Parameters
    /// - `owner`: Native file retaining its cleanup authority.
    /// - `rooted`: Whether its native path belongs to a Rooted authority.
    /// - `provider_id`: Provider identity attached to cleanup failures.
    ///
    /// # Returns
    /// A cleanup-only SPI session owning the file.
    pub(crate) fn file(owner: LocalTempFile, rooted: bool, provider_id: String) -> Self {
        Self {
            owner: Some(LocalTempOwner::File(owner)),
            rooted,
            provider_id,
            cleanup_control: None,
        }
    }

    /// Retains a successfully created directory whose logical path could not
    /// be projected.
    ///
    /// # Parameters
    /// - `owner`: Native directory retaining its cleanup authority.
    /// - `rooted`: Whether its native path belongs to a Rooted authority.
    /// - `provider_id`: Provider identity attached to cleanup failures.
    /// - `cleanup_control`: Shared limits refreshed before each cleanup
    ///   attempt.
    ///
    /// # Returns
    /// A cleanup-only SPI session owning the directory.
    pub(crate) fn directory(
        owner: LocalTempDirectory,
        rooted: bool,
        provider_id: String,
        cleanup_control: Option<LocalTempCleanupControl>,
    ) -> Self {
        Self {
            owner: Some(LocalTempOwner::Directory(owner)),
            rooted,
            provider_id,
            cleanup_control,
        }
    }

    /// Applies the latest shared cleanup snapshot to a retained directory
    /// before an explicit cleanup attempt or owner drop.
    fn refresh_directory_cleanup_limits(&mut self) {
        let Some(LocalTempOwner::Directory(directory)) = self.owner.as_mut() else {
            return;
        };
        if let Some(control) = &self.cleanup_control {
            directory.set_cleanup_limits(
                control
                    .limits()
                    .map(LocalTempCleanupResourceLimits::native_limits)
                    .unwrap_or_default(),
            );
        }
    }

    /// Builds a rejected publication error from the current cleanup owner.
    ///
    /// # Parameters
    /// - `operation`: Publication operation to report in the failure.
    fn publication_rejection(&self, operation: FsOperation) -> SpiPersistFailure {
        let source = match self.owner.as_ref().and_then(LocalTempOwner::source_state) {
            Some(source) => source,
            None if self.owner.is_some() => LocalTempSourceState::Indeterminate,
            None => LocalTempSourceState::Released,
        };
        let state = match source {
            LocalTempSourceState::Indeterminate => {
                PersistFailureState::NotPublishedSourceIndeterminate
            }
            LocalTempSourceState::Released => PersistFailureState::NotPublishedSourceReleased,
            LocalTempSourceState::Owned | LocalTempSourceState::CleanupRequired => {
                PersistFailureState::NotPublishedSourceCleanupRequired
            }
            _ => PersistFailureState::NotPublishedSourceIndeterminate,
        };
        SpiPersistFailure::new(
            FsError::new(
                FsErrorKind::InvalidState,
                operation,
                "failed temporary creation permits cleanup only",
            )
            .with_provider(&self.provider_id)
            .with_effect_state(FsEffectState::Unchanged),
            state,
        )
    }
}

impl TempResourceSpi for LocalTempRecoverySpi {
    /// Rejects publication because failed creation permits cleanup only.
    ///
    /// # Parameters
    ///
    /// The request is intentionally unnamed because this recovery session
    /// rejects publication.
    ///
    /// # Errors
    ///
    /// Always returns `InvalidState` and reports whether cleanup ownership
    /// remains.
    fn persist(&mut self, _: PersistRequest<'_>) -> Result<PersistOutcome, SpiPersistFailure> {
        Err(self.publication_rejection(FsOperation::PersistTemp))
    }

    /// Rejects keeping the partial object because failed creation permits
    /// cleanup only.
    ///
    /// # Returns
    ///
    /// A persist outcome, which this recovery session never produces.
    ///
    /// # Errors
    ///
    /// Always returns `InvalidState` and reports whether cleanup ownership
    /// remains.
    fn keep(&mut self) -> Result<PersistOutcome, SpiPersistFailure> {
        Err(self.publication_rejection(FsOperation::KeepTemp))
    }

    /// Retries cleanup while retaining native authority after a failure.
    ///
    /// # Returns
    ///
    /// `Ok(())` when cleanup already completed or succeeds.
    ///
    /// # Errors
    ///
    /// Returns the mapped native cleanup failure while retaining the owner.
    fn cleanup(&mut self) -> FsResult<()> {
        self.refresh_directory_cleanup_limits();
        let Some(owner) = self.owner.as_mut() else {
            return Ok(());
        };
        let result = owner.cleanup().map_err(|error| {
            let operation = FsOperation::CleanupTemp;
            let logical = local_path_mapper::logical(
                if self.rooted {
                    LocalFileSystemScope::Rooted
                } else {
                    LocalFileSystemScope::Host
                },
                owner.path(),
                operation,
            );
            let mapped = match owner.source_state() {
                Some(source) => cleanup_error(
                    *error,
                    source,
                    "temporary creation recovery cleanup failed",
                    &self.provider_id,
                ),
                None => error_mapper::map_without_path(
                    *error,
                    operation,
                    "temporary creation recovery cleanup failed",
                    &self.provider_id,
                ),
            };
            match logical {
                Ok(path) => mapped.with_path(path),
                Err(_) => mapped,
            }
        });
        if result.is_ok() {
            self.owner.take();
        }
        result
    }
}

impl Drop for LocalTempRecoverySpi {
    /// Refreshes the directory owner snapshot before its native owner makes
    /// its one best-effort cleanup attempt.
    fn drop(&mut self) {
        self.refresh_directory_cleanup_limits();
    }
}

#[cfg(test)]
mod tests {
    use qubit_fs::spi::TempResourceSpi;
    use qubit_local_files::LocalFileSystem;
    use qubit_local_files::test_support::install_test_fault;

    use super::LocalTempRecoverySpi;

    /// Failed cleanup preserves the native owner for retry; success removes
    /// that same owner from the SPI session.
    #[test]
    fn test_cleanup_failure_retains_owner_and_success_releases_it() {
        let owner = LocalFileSystem::host()
            .expect("host filesystem")
            .create_temp_file()
            .expect("native temporary file");
        let mut recovery = LocalTempRecoverySpi::file(owner, false, "local-file".to_owned());
        let cleanup_fault = install_test_fault("temp-file-sandbox-remove").expect("cleanup fault");
        let _cleanup_error = recovery
            .cleanup()
            .expect_err("injected sandbox failure keeps recovery responsibility");
        assert!(recovery.owner.is_some(), "failed cleanup retains the native owner");

        drop(cleanup_fault);
        recovery.cleanup().expect("the retained owner retries cleanup");
        assert!(recovery.owner.is_none(), "successful cleanup releases the native owner");
    }
}
