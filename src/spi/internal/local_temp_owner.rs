// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Native owner retained while a temporary resource awaits cleanup.

use std::path::Path;

use qubit_local_files::LocalFileError;
use qubit_local_files::LocalTempDirectory;
use qubit_local_files::LocalTempFile;
use qubit_local_files::LocalTempRecovery;
use qubit_local_files::outcome::LocalTempSourceState;

/// Native temporary owner retained directly when path projection fails.
pub enum LocalTempOwner {
    /// Owns a native temporary file while the SPI retains cleanup authority.
    File(
        /// Native file owner whose cleanup can be retried after projection
        /// failure.
        LocalTempFile,
    ),
    /// Owns a native temporary directory together with its shared cleanup
    /// control.
    Directory(
        /// Native directory owner and its shared cleanup control.
        LocalTempDirectory,
    ),
    /// Retains recovery state returned after native partial creation for later
    /// cleanup.
    Recovery(
        /// Recovery object that preserves cleanup responsibilities from the
        /// failed create.
        LocalTempRecovery,
    ),
}

impl LocalTempOwner {
    /// Returns the native source authority retained by this cleanup owner.
    pub(in crate::spi) fn source_state(&self) -> Option<LocalTempSourceState> {
        match self {
            Self::File(owner) => Some(owner.source_state()),
            Self::Directory(owner) => Some(owner.source_state()),
            // Recovery owners do not expose source state. Do not infer it from
            // the owner's presence or diagnostic identity.
            Self::Recovery(_) => None,
        }
    }

    /// Returns the retained native diagnostic path.
    pub(in crate::spi) fn path(&self) -> &Path {
        match self {
            Self::File(owner) => owner.path(),
            Self::Directory(owner) => owner.path(),
            Self::Recovery(owner) => owner.path(),
        }
    }

    /// Retries cleanup while preserving this owner after failure.
    pub(in crate::spi) fn cleanup(&mut self) -> Result<(), Box<LocalFileError>> {
        match self {
            Self::File(owner) => owner.cleanup().map_err(Box::new),
            Self::Directory(owner) => owner.cleanup().map_err(Box::new),
            Self::Recovery(owner) => owner.cleanup().map_err(Box::new),
        }
    }
}
