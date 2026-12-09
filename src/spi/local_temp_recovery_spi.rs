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
use qubit_local_files::path::LocalFileSystemScope;

use crate::LocalTempCleanupControl;
use crate::LocalTempCleanupResourceLimits;
use crate::path::local_path_mapper;
use crate::spi::error_mapper;
use crate::spi::internal::LocalTempOwner;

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
    /// Always returns `InvalidState` while retaining cleanup ownership.
    fn persist(&mut self, _: PersistRequest<'_>) -> Result<PersistOutcome, SpiPersistFailure> {
        Err(SpiPersistFailure::new(
            FsError::new(
                FsErrorKind::InvalidState,
                FsOperation::PersistTemp,
                "failed temporary creation permits cleanup only",
            )
            .with_provider(&self.provider_id)
            .with_effect_state(FsEffectState::PartiallyApplied),
            PersistFailureState::NotPublishedSourceCleanupRequired,
        ))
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
    /// Always returns `InvalidState` while retaining cleanup ownership.
    fn keep(&mut self) -> Result<PersistOutcome, SpiPersistFailure> {
        Err(SpiPersistFailure::new(
            FsError::new(
                FsErrorKind::InvalidState,
                FsOperation::PersistTemp,
                "failed temporary creation permits cleanup only",
            )
            .with_provider(&self.provider_id)
            .with_effect_state(FsEffectState::PartiallyApplied),
            PersistFailureState::NotPublishedSourceCleanupRequired,
        ))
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
        let Some(owner) = self.owner.as_mut() else {
            return Ok(());
        };
        if let LocalTempOwner::Directory(directory) = owner
            && let Some(control) = &self.cleanup_control
        {
            directory.set_cleanup_limits(
                control
                    .limits()
                    .map(LocalTempCleanupResourceLimits::native_limits)
                    .unwrap_or_default(),
            );
        }
        owner.cleanup().map_err(|error| {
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
            let mapped = error_mapper::map_without_path(
                *error,
                operation,
                "temporary creation recovery cleanup failed",
                &self.provider_id,
            );
            match logical {
                Ok(path) => mapped.with_path(path),
                Err(_) => mapped,
            }
        })
    }
}
