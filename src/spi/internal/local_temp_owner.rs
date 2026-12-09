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

/// Native temporary owner retained directly when path projection fails.
pub enum LocalTempOwner {
    /// File cleanup authority.
    File(LocalTempFile),
    /// Directory cleanup authority and its shared cleanup control.
    Directory(LocalTempDirectory),
    /// Recovery authority returned by a native partial-creation failure.
    Recovery(LocalTempRecovery),
}

impl LocalTempOwner {
    /// Returns the retained native diagnostic path.
    pub(in crate::spi) fn path(&self) -> &Path {
        match self {
            Self::File(owner) => owner.path(),
            Self::Directory(owner) => owner.path(),
            Self::Recovery(owner) => owner.path(),
        }
    }

    /// Retries cleanup while preserving this owner after failure.
    pub(in crate::spi) fn cleanup(&mut self) -> Result<(), LocalFileError> {
        match self {
            Self::File(owner) => owner.cleanup(),
            Self::Directory(owner) => owner.cleanup(),
            Self::Recovery(owner) => owner.cleanup(),
        }
    }
}
