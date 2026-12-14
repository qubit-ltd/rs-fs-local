// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Native outcome conversion helpers.

use qubit_fs::copy::CopyConflictPolicy;
use qubit_fs::copy::CopyFailureState;
use qubit_fs::copy::CopyMethod;
use qubit_fs::copy::CopyOptions;
use qubit_fs::copy::CopyOutcome;
use qubit_fs::copy::CopyStats;
use qubit_fs::copy::MetadataPreservePolicy;
use qubit_fs::metadata::AchievedAtomicity;
use qubit_fs::metadata::FileKind;
use qubit_fs::metadata::FileMetadata;
use qubit_fs::metadata::PublicationMethod;
use qubit_fs::path::Path;
use qubit_fs::rename::RenameFailureState;
use qubit_fs::rename::RenameOutcome;
use qubit_local_files as native_files;

/// Converts a native file kind to its facade representation.
///
/// # Parameters
///
/// - `kind`: Native file kind observed by the local filesystem adapter.
///
/// # Returns
///
/// The equivalent facade kind; platform-specific kinds use a `local-*`
/// `Other` name.
pub(crate) fn file_kind(kind: native_files::outcome::LocalFileKind) -> FileKind {
    match kind {
        native_files::outcome::LocalFileKind::File => FileKind::File,
        native_files::outcome::LocalFileKind::Directory => FileKind::Directory,
        native_files::outcome::LocalFileKind::Symlink => FileKind::Symlink,
        native_files::outcome::LocalFileKind::Fifo => FileKind::Other("local-fifo".to_owned()),
        native_files::outcome::LocalFileKind::Socket => FileKind::Other("local-socket".to_owned()),
        native_files::outcome::LocalFileKind::BlockDevice => FileKind::Other("local-block-device".to_owned()),
        native_files::outcome::LocalFileKind::CharDevice => FileKind::Other("local-char-device".to_owned()),
        native_files::outcome::LocalFileKind::Other => FileKind::Other("local".to_owned()),
        _ => FileKind::Other("local".to_owned()),
    }
}

/// Converts a native metadata snapshot to portable facade metadata.
///
/// # Parameters
///
/// - `value`: Native metadata snapshot returned by local I/O.
///
/// # Returns
///
/// Portable kind, length, and timestamp fields supported by the native
/// snapshot.
pub(crate) fn metadata(value: native_files::outcome::LocalFileMetadata) -> FileMetadata {
    FileMetadata::new(file_kind(value.kind()))
        .with_len(Some(value.len()))
        .with_accessed_at(value.accessed_at())
        .with_modified_at(value.modified_at())
        .with_created_at(value.created_at())
}

/// Converts a native copy outcome to its portable facade representation.
///
/// # Parameters
///
/// - `value`: Completed native copy outcome.
///
/// # Returns
///
/// Portable copy statistics, method, atomicity, durability, and metadata
/// preservation guarantees.
pub(crate) fn copy(value: native_files::outcome::LocalCopyOutcome, options: &CopyOptions) -> CopyOutcome {
    let stats = value.stats();
    let stats = copy_stats(stats);
    let unchanged = options.conflict() == CopyConflictPolicy::Skip
        && !value.destination_changed()
        && stats.skipped > 0
        && stats.files == 0
        && stats.directories == 0
        && stats.symlinks == 0
        && stats.objects == 0
        && stats.prefixes == 0
        && stats.bytes == 0
        && stats.overwritten == 0
        && stats.failed == 0;
    let mut result = CopyOutcome::new(
        stats,
        match value.method() {
            native_files::outcome::LocalCopyMethod::StagedFile => CopyMethod::Native,
            native_files::outcome::LocalCopyMethod::Recursive => CopyMethod::Native,
            _ => CopyMethod::Native,
        },
        if value.atomic() {
            AchievedAtomicity::Atomic
        } else {
            AchievedAtomicity::NonAtomic
        },
    );
    result = result.with_unchanged(unchanged);
    result = result.with_durable(value.durable());
    result = result.with_metadata(match value.metadata_preservation() {
        native_files::options::LocalMetadataPreservePolicy::None => MetadataPreservePolicy::None,
        native_files::options::LocalMetadataPreservePolicy::Permissions => MetadataPreservePolicy::Portable,
    });
    result
}

/// Converts native copy counters while separating symbolic links from files.
///
/// # Parameters
///
/// - `stats`: Native counters recorded while copying the tree.
pub(crate) fn copy_stats(stats: native_files::outcome::LocalCopyStats) -> CopyStats {
    copy_stats_from_counts(
        stats.files(),
        stats.symlinks(),
        stats.directories(),
        stats.bytes(),
        stats.skipped(),
        stats.overwritten(),
    )
}

/// Converts native counters while treating symlinks separately from files.
///
/// # Parameters
///
/// - `files`: Native entry count classified as files, including symlinks.
/// - `symlinks`: Native entry count classified as symbolic links.
/// - `directories`: Native entry count classified as directories.
/// - `bytes`: Total bytes copied from regular files.
/// - `skipped`: Native entry count skipped by copy policy.
/// - `overwritten`: Native entry count that replaced existing targets.
///
/// # Returns
///
/// Copy statistics with symlinks excluded from the regular file count.
fn copy_stats_from_counts(
    files: u64,
    symlinks: u64,
    directories: u64,
    bytes: u64,
    skipped: u64,
    overwritten: u64,
) -> CopyStats {
    CopyStats {
        files: files - symlinks,
        symlinks,
        directories,
        bytes,
        skipped,
        overwritten,
        ..Default::default()
    }
}

/// Converts a completed native rename to a portable atomic rename outcome.
///
/// # Parameters
///
/// - `value`: Native completion marker containing atomicity and durability
///   facts from the completed operation.
/// - `source`: Logical source path supplied by the caller.
/// - `target`: Logical target path supplied by the caller.
///
/// # Returns
///
/// An atomic-rename outcome retaining both logical paths.
#[inline]
pub(crate) fn rename(value: native_files::outcome::LocalRenameOutcome, source: &Path, target: &Path) -> RenameOutcome {
    RenameOutcome::new(
        source.clone(),
        target.clone(),
        AchievedAtomicity::Atomic,
        PublicationMethod::AtomicRename,
    )
    .with_durable(value.durable())
}

/// Converts native copy failure state to its portable equivalent.
///
/// # Parameters
///
/// - `state`: Native copy publication state.
///
/// # Returns
///
/// The equivalent portable copy failure state.
#[inline]
pub(crate) fn copy_failure_state(state: native_files::outcome::LocalCopyFailureState) -> CopyFailureState {
    match state {
        native_files::outcome::LocalCopyFailureState::Unchanged => CopyFailureState::Unchanged,
        native_files::outcome::LocalCopyFailureState::PartiallyPublished => CopyFailureState::PartiallyPublished,
        native_files::outcome::LocalCopyFailureState::Published => CopyFailureState::Published,
        native_files::outcome::LocalCopyFailureState::Indeterminate => CopyFailureState::Indeterminate,
    }
}

/// Converts native rename failure state to its portable equivalent.
///
/// # Parameters
///
/// - `state`: Native rename namespace state.
///
/// # Returns
///
/// The equivalent portable rename failure state.
#[inline]
pub(crate) fn rename_failure_state(state: native_files::outcome::LocalRenameFailureState) -> RenameFailureState {
    match state {
        native_files::outcome::LocalRenameFailureState::Unchanged => RenameFailureState::Unchanged,
        native_files::outcome::LocalRenameFailureState::Renamed => RenameFailureState::Renamed,
        native_files::outcome::LocalRenameFailureState::Indeterminate => RenameFailureState::Indeterminate,
    }
}

#[cfg(test)]
mod tests {
    use qubit_fs::metadata::FileKind;
    use qubit_local_files::outcome::LocalFileKind;

    use super::copy_stats_from_counts;
    use super::file_kind;

    #[test]
    fn test_file_kind_maps_every_native_kind() {
        for (native, expected) in [
            (LocalFileKind::File, FileKind::File),
            (LocalFileKind::Directory, FileKind::Directory),
            (LocalFileKind::Symlink, FileKind::Symlink),
            (LocalFileKind::Fifo, FileKind::Other("local-fifo".to_owned())),
            (LocalFileKind::Socket, FileKind::Other("local-socket".to_owned())),
            (
                LocalFileKind::BlockDevice,
                FileKind::Other("local-block-device".to_owned()),
            ),
            (
                LocalFileKind::CharDevice,
                FileKind::Other("local-char-device".to_owned()),
            ),
            (LocalFileKind::Other, FileKind::Other("local".to_owned())),
        ] {
            assert_eq!(expected, file_kind(native));
        }
    }

    #[test]
    fn test_copy_stats_separates_regular_files_links_and_regular_file_bytes() {
        let stats = copy_stats_from_counts(3, 1, 2, 11, 0, 0);

        assert_eq!(2, stats.files);
        assert_eq!(1, stats.symlinks);
        assert_eq!(2, stats.directories);
        assert_eq!(11, stats.bytes);
    }
}
