// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Resolved listing behavior retained by a directory stream.

use qubit_fs::path::Path;
use qubit_fs::spi::ResolvedListOptions;

/// Facade listing semantics applied to entries yielded by native I/O.
#[must_use]
pub(in crate::spi) struct ListingOptions {
    /// Whether each already-observed entry metadata snapshot is exposed.
    include_metadata: bool,
    /// Subtree prefix retained for post-walk component matching.
    subtree: Option<String>,
}
impl ListingOptions {
    /// Captures resolved facade options for one stream lifetime.
    ///
    /// # Parameters
    ///
    /// - `options`: Resolved listing options supplied by the facade.
    ///
    /// # Returns
    ///
    /// An owned snapshot suitable for retaining with a directory stream.
    #[inline]
    pub(in crate::spi) fn new(options: &ResolvedListOptions) -> Self {
        Self {
            include_metadata: options.options().include_metadata(),
            subtree: options.options().filter().and_then(|filter| match filter {
                qubit_fs::directory::ListFilter::Subtree(prefix) => Some(prefix.clone()),
                qubit_fs::directory::ListFilter::LiteralPrefix(_) => None,
            }),
        }
    }

    /// Reports whether entry metadata should be included in stream output.
    ///
    /// # Returns
    ///
    /// `true` when each entry should retain its observed metadata snapshot.
    #[inline]
    #[must_use]
    pub(in crate::spi) const fn include_metadata(&self) -> bool {
        self.include_metadata
    }

    /// Reports whether entry matching requires a canonical relative path.
    #[inline]
    #[must_use]
    pub(in crate::spi) const fn has_filter(&self) -> bool {
        self.subtree.is_some()
    }

    /// Tests a canonical relative logical path against the configured prefix.
    ///
    /// # Parameters
    ///
    /// - `relative`: Canonical path relative to the requested listing root.
    ///
    /// # Returns
    ///
    /// `true` when the path satisfies the configured filter.
    #[inline]
    #[must_use]
    pub(in crate::spi) fn matches(&self, relative: &Path) -> bool {
        match self.subtree.as_deref() {
            None => true,
            Some(prefix) => {
                let relative = relative.as_str().strip_prefix('/').unwrap_or_default();
                relative == prefix
                    || relative
                        .strip_prefix(prefix)
                        .is_some_and(|remaining| remaining.starts_with('/'))
            }
        }
    }
}
