// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Behavioral coverage for host and rooted local filesystem adapters.

#[cfg(unix)]
use std::error::Error;
use std::fs;
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::fs::symlink;
#[cfg(unix)]
use std::os::unix::net::UnixListener;
#[cfg(unix)]
use std::path::Path as NativePath;
use std::thread::spawn;
use std::time::Duration;
use std::time::Instant;

use qubit_fs::FileSystem;
use qubit_fs::copy::CopyConflictPolicy;
use qubit_fs::copy::CopyFailureState;
use qubit_fs::copy::CopyOptions;
use qubit_fs::copy::CopyStats;
use qubit_fs::copy::MetadataPreservePolicy;
use qubit_fs::copy::ServerSidePreference;
use qubit_fs::directory::CreateDirectoryOptions;
use qubit_fs::directory::DeleteOptions;
use qubit_fs::directory::ListOptions;
use qubit_fs::directory::ListScope;
use qubit_fs::error::FsEffectState;
use qubit_fs::error::FsErrorKind;
use qubit_fs::metadata::AchievedAtomicity;
use qubit_fs::metadata::AtomicityRequirement;
use qubit_fs::metadata::Checksum;
use qubit_fs::metadata::ChecksumAlgorithm;
use qubit_fs::metadata::DurabilityRequirement;
#[cfg(unix)]
use qubit_fs::metadata::FileKind;
use qubit_fs::metadata::FileSystemCapability;
use qubit_fs::metadata::FileSystemCapabilitySupport;
use qubit_fs::metadata::PublicationMethod;
#[cfg(unix)]
use qubit_fs::metadata::SymlinkPolicy;
use qubit_fs::metadata::UserMetadata;
use qubit_fs::path::Path;
use qubit_fs::rename::RenameFailureState;
use qubit_fs::rename::RenameOptions;
use qubit_fs::temp::TempOptions as TempFileOptions;
use qubit_fs::temp::TempOptions as TempDirectoryOptions;
use qubit_fs::write::WriteAbortOutcome;
use qubit_fs::write::WriteDisposition;
use qubit_fs::write::WriteFailureState;
use qubit_fs::write::WriteOptions;
use qubit_fs::write::WritePrecondition;
use qubit_fs::write::WriterState;
use qubit_fs_local::LocalFileSystems;
use qubit_fs_local::LocalResourcePolicy;
use qubit_fs_local::host_path_to_logical;
use qubit_io::Output;
#[cfg(unix)]
use qubit_local_files::LocalFileError;
#[cfg(unix)]
use qubit_local_files::error::LocalFileErrorKind;
#[cfg(unix)]
use qubit_local_files::outcome::LocalCopyFailure;
#[cfg(unix)]
use qubit_local_files::test_support::install_test_fault;
use qubit_local_files::test_support::install_test_gate_for_path;
use tempfile::TempDir;
use tempfile::tempdir;

/// Creates a rooted adapter whose native root is removed with the fixture.
fn rooted_file_system() -> (TempDir, FileSystem) {
    let root = tempdir().expect("test root must be created");
    let file_system = LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded())
        .expect("rooted local filesystem must be opened");
    (root, file_system)
}

/// Direct append cannot be rolled back, so abort must retain Published state.
#[test]
fn test_rooted_append_abort_reports_published_destination() {
    let (_root, file_system) = rooted_file_system();
    let target = path("/append-target");
    file_system
        .write_all(&target, b"base", WriteOptions::default())
        .expect("append fixture must be written");
    let mut writer = file_system
        .open_writer(
            &target,
            WriteOptions::default().with_disposition(WriteDisposition::Append),
        )
        .expect("append writer must open");
    Output::write_fully(&mut writer, b"-published").expect("append writer must accept bytes");

    let outcome = writer.abort().expect("append abort must flush");

    assert_eq!(WriteAbortOutcome::Published, outcome);
    assert_eq!(WriterState::Published, writer.state());
}

/// A successful commit is terminal, and rejected lifecycle retries do not
/// change the published destination.
#[test]
fn test_rooted_writer_commit_rejects_repeated_terminal_operations() {
    let (root, file_system) = rooted_file_system();
    let target = path("/committed-terminal");
    let mut writer = file_system
        .open_writer(&target, WriteOptions::default())
        .expect("writer must open");
    Output::write_fully(&mut writer, b"committed").expect("writer must accept payload");

    writer.commit().expect("initial commit must succeed");

    let commit_failure = writer
        .commit()
        .expect_err("committed writer must reject another commit");
    assert_eq!(FsErrorKind::InvalidState, commit_failure.error().kind());
    assert_eq!(WriteFailureState::Published, commit_failure.state());
    assert_eq!(None, commit_failure.error().effect_state());
    let abort_error = writer.abort().expect_err("committed writer must reject abort");
    assert_eq!(FsErrorKind::InvalidState, abort_error.kind());
    assert_eq!(None, abort_error.effect_state());
    assert_eq!(
        b"committed",
        fs::read(root.path().join("committed-terminal"))
            .expect("committed destination must remain unchanged")
            .as_slice(),
    );
}

/// A successful abort is terminal, and rejected lifecycle retries do not
/// create the destination.
#[test]
fn test_rooted_writer_abort_rejects_repeated_terminal_operations() {
    let (_root, file_system) = rooted_file_system();
    let target = path("/aborted-terminal");
    let mut writer = file_system
        .open_writer(&target, WriteOptions::default())
        .expect("writer must open");
    Output::write_fully(&mut writer, b"discarded").expect("writer must accept payload");

    assert_eq!(
        WriteAbortOutcome::NotPublished,
        writer.abort().expect("initial abort must succeed"),
    );

    let commit_failure = writer.commit().expect_err("aborted writer must reject commit");
    assert_eq!(FsErrorKind::InvalidState, commit_failure.error().kind());
    assert_eq!(WriteFailureState::NotPublished, commit_failure.state());
    assert_eq!(None, commit_failure.error().effect_state());
    let abort_error = writer.abort().expect_err("aborted writer must reject another abort");
    assert_eq!(FsErrorKind::InvalidState, abort_error.kind());
    assert_eq!(None, abort_error.effect_state());
    assert_eq!(
        FsErrorKind::NotFound,
        file_system
            .stat(&target)
            .expect_err("aborted destination must remain absent")
            .kind(),
    );
}

/// A terminal pre-publication conflict retains its confirmed destination state
/// for explicit facade cleanup without inventing a retryable native writer.
#[test]
fn test_host_commit_conflict_preserves_not_published_state() {
    let root = tempdir().expect("host fixture root must be created");
    let target = root.path().join("target");
    let logical = host_path_to_logical(&target).expect("host target path must be logical");
    let file_system = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem must open");
    let mut writer = file_system
        .open_writer(
            &logical,
            WriteOptions::default().with_disposition(WriteDisposition::CreateNew),
        )
        .expect("create-new writer must open before the conflict");
    Output::write_fully(&mut writer, b"staged").expect("writer must accept staged bytes");
    fs::write(&target, b"concurrent").expect("concurrent destination must be installed");

    let failure = writer
        .commit()
        .expect_err("concurrent destination must fail create-new commit");

    assert_eq!(FsErrorKind::AlreadyExists, failure.error().kind());
    assert_eq!(Some(FsEffectState::Unchanged), failure.error().effect_state(),);
    assert_eq!(WriteFailureState::NotPublished, failure.state(),);
    assert_eq!(WriterState::NotPublished, writer.state());
    assert_eq!(
        WriteAbortOutcome::NotPublished,
        writer.abort().expect("retained staging must abort"),
    );
}

/// Replacing a staging file keeps abort retryable and preserves the new entry.
#[test]
fn test_host_abort_rejects_replaced_staging_file_for_retry() {
    let root = tempdir().expect("host fixture root must be created");
    let target = root.path().join("target");
    let logical = host_path_to_logical(&target).expect("host target path must be logical");
    let file_system = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem must open");
    let mut writer = file_system
        .open_writer(
            &logical,
            WriteOptions::default().with_disposition(WriteDisposition::CreateNew),
        )
        .expect("create-new writer must open");
    let staging = fs::read_dir(root.path())
        .expect("staging directory must be readable")
        .map(|entry| entry.expect("staging entry must be readable").path())
        .find(|path| path != &target)
        .expect("writer must create one staging entry");
    fs::remove_file(&staging).expect("external actor must remove the staging entry");
    fs::write(&staging, b"replacement").expect("external actor must install replacement entry");

    for _ in 0..2 {
        let error = writer
            .abort()
            .expect_err("replacement staging entry must remain retryable");
        assert_eq!(FsErrorKind::InvalidPath, error.kind());
        assert_eq!(WriterState::Open, writer.state());
    }
    assert_eq!(
        b"replacement",
        fs::read(staging)
            .expect("replacement entry must be preserved")
            .as_slice()
    );
}

/// Host listing maps the facade symlink option into recursive traversal.
#[cfg(unix)]
#[test]
fn test_host_list_symlink_policy_controls_directory_traversal() {
    let root = tempdir().expect("listing root must be created");
    let root_path = fs::canonicalize(root.path()).expect("listing fixture must avoid ambient parent aliases");
    let outside = tempdir().expect("listing target must be created");
    fs::write(outside.path().join("child"), b"payload").expect("listing child must be written");
    symlink(outside.path(), root.path().join("link")).expect("listing symlink must be created");
    let file_system = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem must open");
    let logical_root = host_path_to_logical(&root_path).expect("listing root must be logical");

    let mut without_following_stream = file_system
        .list(
            &ListScope::Path((logical_root).clone()),
            ListOptions::default()
                .with_recursive(true)
                .with_symlink_policy(SymlinkPolicy::Reject),
        )
        .expect("non-following listing must open");
    let mut without_following = Vec::new();
    while let Some(entry) = without_following_stream
        .next_entry()
        .expect("non-following listing must succeed")
    {
        without_following.push(entry);
    }
    assert!(
        without_following
            .iter()
            .all(|entry| { !entry.path.as_str().ends_with("/link/child") })
    );

    let mut with_following_stream = file_system
        .list(
            &ListScope::Path((logical_root).clone()),
            ListOptions::default()
                .with_recursive(true)
                .with_symlink_policy(SymlinkPolicy::FollowWithinFileSystem),
        )
        .expect("following listing must open");
    let mut with_following = Vec::new();
    while let Some(entry) = with_following_stream
        .next_entry()
        .expect("following listing must succeed")
    {
        with_following.push(entry);
    }
    assert!(
        with_following
            .iter()
            .any(|entry| entry.path.as_str().ends_with("/link/child"))
    );
}

/// Host tree copy maps the facade symlink option into the native copy policy.
#[cfg(unix)]
#[test]
fn test_host_copy_symlink_policy_controls_directory_traversal() {
    let root = tempdir().expect("copy root must be created");
    let root_path = fs::canonicalize(root.path()).expect("copy fixture must avoid ambient parent aliases");
    let outside = tempdir().expect("copy target must be created");
    fs::write(outside.path().join("child"), b"payload").expect("copy child must be written");
    let source = root_path.join("source");
    fs::create_dir(&source).expect("copy source must be created");
    symlink(outside.path(), source.join("link")).expect("copy symlink must be created");
    let file_system = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem must open");
    let source = host_path_to_logical(&source).expect("copy source must be logical");

    let no_follow_target = root_path.join("no-follow");
    file_system
        .copy(
            &source,
            &host_path_to_logical(&no_follow_target).expect("copy target must be logical"),
            CopyOptions::tree().with_symlink_policy(SymlinkPolicy::Reject),
        )
        .expect("non-following tree copy must succeed");
    assert!(
        fs::symlink_metadata(no_follow_target.join("link"))
            .expect("copied link must be present")
            .file_type()
            .is_symlink()
    );

    let follow_target = root_path.join("follow");
    file_system
        .copy(
            &source,
            &host_path_to_logical(&follow_target).expect("copy target must be logical"),
            CopyOptions::tree().with_symlink_policy(SymlinkPolicy::FollowWithinFileSystem),
        )
        .expect("following tree copy must succeed");
    assert_eq!(
        fs::read(follow_target.join("link/child")).expect("followed copy child must be present"),
        b"payload",
    );
}

/// Host and Rooted copy statistics count a copied link separately from files.
#[cfg(unix)]
#[test]
fn test_host_and_rooted_copy_statistics_separate_symlinks() {
    for rooted in [false, true] {
        let root = tempdir().expect("copy root must be created");
        let source = root.path().join("source");
        fs::create_dir(&source).expect("copy source must be created");
        fs::write(source.join("referent"), b"payload").expect("referent must be written");
        symlink("referent", source.join("link")).expect("copy link must be created");
        let file_system = if rooted {
            LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded())
        } else {
            LocalFileSystems::host(LocalResourcePolicy::unbounded())
        }
        .expect("local filesystem must open");
        let source = if rooted {
            path("/source")
        } else {
            host_path_to_logical(&source).expect("copy source must be logical")
        };
        let target = if rooted {
            path("/target")
        } else {
            host_path_to_logical(&root.path().join("target")).expect("copy target must be logical")
        };

        let outcome = file_system
            .copy(&source, &target, CopyOptions::tree())
            .expect("mixed tree should copy");

        assert_eq!(1, outcome.stats().files, "rooted={rooted}");
        assert_eq!(1, outcome.stats().symlinks, "rooted={rooted}");
    }
}

/// Partial Host and Rooted failures retain completed file and link counters.
#[cfg(unix)]
#[test]
fn test_host_and_rooted_partial_copy_statistics_separate_symlinks() {
    for rooted in [false, true] {
        let root = tempdir().expect("copy root must be created");
        let source = root.path().join("source");
        fs::create_dir(&source).expect("copy source must be created");
        fs::write(source.join("a-file"), b"payload").expect("first file must be written");
        symlink("a-file", source.join("b-link")).expect("copy link must be created");
        let file_system = if rooted {
            LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded())
        } else {
            LocalFileSystems::host(LocalResourcePolicy::unbounded())
        }
        .expect("local filesystem must open");
        let source = if rooted {
            path("/source")
        } else {
            host_path_to_logical(&source).expect("copy source must be logical")
        };
        let target = if rooted {
            path("/target")
        } else {
            host_path_to_logical(&root.path().join("target")).expect("copy target must be logical")
        };

        fs::create_dir(root.path().join("target")).expect("existing target directory must be created");
        let _fault = install_test_fault("copy-tree-after-mixed-entry").expect("mixed-entry fault installs");
        let failure = file_system
            .copy(&source, &target, CopyOptions::tree())
            .expect_err("injected failure after both entry kinds must fail");
        assert_eq!(FsErrorKind::Io, failure.error().kind(), "rooted={rooted}");
        assert!(root.path().join("target/a-file").is_file(), "rooted={rooted}");
        assert!(
            fs::symlink_metadata(root.path().join("target/b-link"))
                .is_ok_and(|metadata| metadata.file_type().is_symlink()),
            "rooted={rooted}"
        );
        assert_eq!(1, failure.partial_stats().files, "rooted={rooted}");
        assert_eq!(1, failure.partial_stats().symlinks, "rooted={rooted}");
    }
}

/// Host Skip preserves a competing target and reports parent side effects.
#[test]
fn test_host_copy_skip_reports_parent_side_effect_after_competing_publication() {
    let root = tempdir().expect("host fixture root");
    let fixture_root = fs::canonicalize(root.path()).expect("existing fixture root resolves");
    let fixture_root = host_compatible_root(&fixture_root);
    let filesystem = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem");

    let normal_root = fixture_root.join("normal-root");
    fs::create_dir(&normal_root).expect("normal host root is created");
    assert_host_copy_skip_case(&filesystem, &normal_root);

    #[cfg(unix)]
    {
        let alias_target = fixture_root.join("alias-target");
        fs::create_dir(&alias_target).expect("alias target root is created");
        let alias_root = fixture_root.join("process-alias-root");
        symlink(&alias_target, &alias_root).expect("process-specific directory alias is created");
        assert_host_copy_skip_case(&filesystem, &alias_root);
    }
}

/// Required atomicity rejection retains uncertain target state and known
/// parent side effects.
#[test]
fn test_host_changed_skip_required_atomicity_failure_reports_parent_effect() {
    let root = tempdir().expect("host fixture root");
    let fixture_root = fs::canonicalize(root.path()).expect("existing fixture root resolves");
    let fixture_root = host_compatible_root(&fixture_root);
    let filesystem = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem");
    let source_native = fixture_root.join("source");
    let target_native = fixture_root.join("new-parent").join("target");
    fs::write(&source_native, b"copier").expect("source fixture");
    let source = host_path_to_logical(&source_native).expect("logical source from Host base");
    let target = host_path_to_logical(&target_native).expect("logical target from Host base");
    let gate =
        install_test_gate_for_path("copy-host-after-parent-preparation", &target_native).expect("copy gate installs");
    let copier_filesystem = filesystem.clone();
    let copier_source = source.clone();
    let copier_target = target.clone();
    let copier = spawn(move || {
        copier_filesystem.copy(
            &copier_source,
            &copier_target,
            CopyOptions::file()
                .with_conflict(CopyConflictPolicy::Skip)
                .with_create_parent(true)
                .with_atomicity(AtomicityRequirement::Required),
        )
    });
    let gate_entered = gate.wait_until_entered_timeout(Duration::from_secs(5));
    if !gate_entered {
        let worker_finished_before_release = copier.is_finished();
        gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !copier.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            copier.is_finished(),
            "Host copy gate was missed and worker did not return after release; source={source_native:?}, target={target_native:?}, finished_before_release={worker_finished_before_release}"
        );
        let worker_result = copier.join().expect("copy worker thread joins after gate miss");
        panic!(
            "Host copy worker returned without entering parent-preparation gate; source={source_native:?}, target={target_native:?}, finished_before_release={worker_finished_before_release}, result={worker_result:?}"
        );
    }
    fs::write(&target_native, b"winner").expect("competing operation publishes target");
    gate.release();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !copier.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        copier.is_finished(),
        "Host copy worker did not return after gate release; source={source_native:?}, target={target_native:?}"
    );
    let failure = copier
        .join()
        .expect("copy thread joins")
        .expect_err("Required atomicity rejects non-atomic changed Skip");

    assert!(target_native.parent().expect("target parent").is_dir());
    assert_eq!(b"winner", fs::read(&target_native).expect("winner remains").as_slice());
    assert_eq!(CopyFailureState::Indeterminate, failure.state());
    assert_eq!(
        CopyStats {
            skipped: 1,
            ..CopyStats::default()
        },
        *failure.partial_stats(),
    );
    assert_eq!(FsErrorKind::ProviderContractViolation, failure.error().kind());
    assert_eq!(Some(&source), failure.error().path());
    assert_eq!(Some(&target), failure.error().target());
    assert_eq!(Some("local-file"), failure.error().provider());
}

fn assert_host_copy_skip_case(filesystem: &FileSystem, base_path: &std::path::Path) {
    let resolved_root = fs::canonicalize(base_path).expect("existing Host fixture root resolves");
    // Host resolution canonicalizes existing intermediate aliases, so every
    // logical path and the exact gate key must use this resolved base.
    let base_path = host_compatible_root(&resolved_root);
    let source_native = base_path.join("source");
    let target_native = base_path.join("new-parent").join("target");
    fs::write(&source_native, b"copier").expect("source fixture");
    let source = host_path_to_logical(&source_native).expect("logical source from Host base");
    let target = host_path_to_logical(&target_native).expect("logical target from Host base");
    let gate =
        install_test_gate_for_path("copy-host-after-parent-preparation", &target_native).expect("copy gate installs");
    let durability = match filesystem
        .properties()
        .capabilities()
        .support(FileSystemCapability::DurableFileCopy)
    {
        FileSystemCapabilitySupport::Unsupported => DurabilityRequirement::NotRequired,
        FileSystemCapabilitySupport::Guaranteed | FileSystemCapabilitySupport::Conditional => {
            DurabilityRequirement::Required
        }
    };
    let copier_filesystem = filesystem.clone();
    let copier = spawn(move || {
        copier_filesystem.copy(
            &source,
            &target,
            CopyOptions::file()
                .with_conflict(CopyConflictPolicy::Skip)
                .with_create_parent(true)
                .with_durability(durability),
        )
    });
    let gate_entered = gate.wait_until_entered_timeout(Duration::from_secs(5));
    if !gate_entered {
        let worker_finished_before_release = copier.is_finished();
        gate.release();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !copier.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            copier.is_finished(),
            "Host copy gate was missed and worker did not return after release; source={source_native:?}, target={target_native:?}, base={base_path:?}, finished_before_release={worker_finished_before_release}"
        );
        let worker_result = copier.join().expect("copy worker thread joins after gate miss");
        panic!(
            "Host copy worker returned without entering parent-preparation gate; source={source_native:?}, target={target_native:?}, base={base_path:?}, finished_before_release={worker_finished_before_release}, result={worker_result:?}"
        );
    }

    fs::write(&target_native, b"winner").expect("competing operation publishes target");
    gate.release();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !copier.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        copier.is_finished(),
        "Host copy worker did not return after gate release; source={source_native:?}, target={target_native:?}, base={base_path:?}"
    );
    let outcome = copier.join().expect("copy thread joins").expect("Skip is successful");
    assert!(target_native.parent().expect("target parent").is_dir());
    assert_eq!(b"winner", fs::read(&target_native).expect("winner remains").as_slice());
    assert_eq!(
        CopyStats {
            skipped: 1,
            ..CopyStats::default()
        },
        *outcome.stats(),
        "the competing target is counted as skipped"
    );
    assert!(
        !outcome.unchanged(),
        "created parent directory is a reported side effect"
    );
    assert!(
        !outcome.durable(),
        "Required durability cannot claim the skipped publication"
    );
}

#[cfg(windows)]
fn host_compatible_root(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    use std::path::PathBuf;
    use std::path::Prefix;

    let mut components = path.components();
    let Some(Component::Prefix(prefix)) = components.next() else {
        return path.to_path_buf();
    };
    let Prefix::VerbatimDisk(drive) = prefix.kind() else {
        return path.to_path_buf();
    };

    // The Host codec accepts ordinary disk prefixes; canonicalize may return
    // the equivalent verbatim form. Keep its resolved components but restore
    // the ordinary drive prefix expected by Host path conversion.
    let mut host_path = PathBuf::from(format!("{}:\\", char::from(drive)));
    for component in components {
        if let Component::Normal(name) = component {
            host_path.push(name);
        }
    }
    host_path
}

#[cfg(not(windows))]
fn host_compatible_root(path: &std::path::Path) -> std::path::PathBuf {
    path.to_path_buf()
}

/// Portable metadata requirements for symlink file copies fail before creating
/// target parents when the native backend cannot preserve them.
#[cfg(unix)]
#[test]
fn test_symlink_portable_metadata_requirement_fails_before_target_mutation() {
    for rooted in [false, true] {
        let root = tempdir().expect("copy fixture root");
        let source = root.path().join("source-link");
        symlink("referent", &source).expect("source symlink");
        let target_native = root.path().join("missing-parent").join("target-link");
        let (filesystem, logical_source, logical_target) = if rooted {
            (
                LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded()).expect("Rooted filesystem"),
                Path::parse("source-link").expect("relative source"),
                Path::parse("missing-parent/target-link").expect("relative target"),
            )
        } else {
            (
                LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("Host filesystem"),
                host_path_to_logical(&source).expect("Host source"),
                host_path_to_logical(&target_native).expect("Host target"),
            )
        };

        let failure = filesystem
            .copy(
                &logical_source,
                &logical_target,
                CopyOptions::file()
                    .with_create_parent(true)
                    .with_preserve_metadata(MetadataPreservePolicy::Portable),
            )
            .expect_err("Portable metadata cannot be guaranteed for symlink file copies");

        assert_eq!(
            FsErrorKind::RequirementNotMet,
            failure.error().kind(),
            "rooted={rooted}"
        );
        assert_eq!(CopyFailureState::Unchanged, failure.state(), "rooted={rooted}");
        assert_eq!(
            Some(FsEffectState::Unchanged),
            failure.error().effect_state(),
            "rooted={rooted}"
        );
        assert_eq!(CopyStats::default(), *failure.partial_stats(), "rooted={rooted}");
        let native_failure = failure
            .error()
            .source()
            .and_then(|source| source.downcast_ref::<LocalCopyFailure>())
            .expect("native copy failure should remain the cause");
        let native_cause = native_failure
            .source()
            .and_then(|source| source.downcast_ref::<LocalFileError>())
            .expect("native requirement error should remain nested cause");
        assert_eq!(
            LocalFileErrorKind::RequirementNotMet,
            native_cause.kind(),
            "rooted={rooted}"
        );
        assert!(!root.path().join("missing-parent").exists(), "rooted={rooted}");
        assert!(
            fs::symlink_metadata(&source)
                .expect("source remains")
                .file_type()
                .is_symlink()
        );
        assert!(fs::symlink_metadata(&target_native).is_err(), "rooted={rooted}");
    }
}

/// Host and Rooted Skip decisions do not require Portable metadata publication.
#[cfg(unix)]
#[test]
fn test_symlink_skip_with_portable_metadata_preserves_existing_destination() {
    for rooted in [false, true] {
        let root = tempdir().expect("copy fixture root");
        let root_path = fs::canonicalize(root.path()).expect("copy fixture must avoid ambient parent aliases");
        let source = root_path.join("source-link");
        let target = root_path.join("target");
        symlink("referent", &source).expect("source symlink");
        fs::write(&target, b"existing destination").expect("different-identity destination");
        let (filesystem, logical_source, logical_target) = if rooted {
            (
                LocalFileSystems::rooted(&root_path, LocalResourcePolicy::unbounded()).expect("Rooted filesystem"),
                Path::parse("/source-link").expect("relative source"),
                Path::parse("/target").expect("relative target"),
            )
        } else {
            (
                LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("Host filesystem"),
                host_path_to_logical(&source).expect("Host source"),
                host_path_to_logical(&target).expect("Host target"),
            )
        };

        let outcome = filesystem
            .copy(
                &logical_source,
                &logical_target,
                CopyOptions::file()
                    .with_conflict(CopyConflictPolicy::Skip)
                    .with_symlink_policy(SymlinkPolicy::Reject)
                    .with_preserve_metadata(MetadataPreservePolicy::Portable),
            )
            .expect("skipping an existing destination performs no Portable publication");

        assert!(outcome.unchanged(), "rooted={rooted}");
        assert_eq!(1, outcome.stats().skipped, "rooted={rooted}");
        assert_eq!(0, outcome.stats().files, "rooted={rooted}");
        assert_eq!(0, outcome.stats().symlinks, "rooted={rooted}");
        assert_eq!(0, outcome.stats().directories, "rooted={rooted}");
        assert_eq!(0, outcome.stats().bytes, "rooted={rooted}");
        assert_eq!(0, outcome.stats().overwritten, "rooted={rooted}");
        assert_eq!(
            b"existing destination",
            fs::read(&target).expect("destination remains").as_slice()
        );
    }
}

/// Successful local writer commits expose their concrete publication method.
#[test]
fn test_rooted_writer_commit_reports_atomic_rename_publication() {
    let (_root, file_system) = rooted_file_system();
    let mut writer = file_system
        .open_writer(&path("/published"), WriteOptions::default())
        .expect("writer must open");
    Output::write_fully(&mut writer, b"payload").expect("writer must accept payload");

    let outcome = writer.commit().expect("writer commit must succeed");

    assert_eq!(PublicationMethod::AtomicRename, outcome.method());
    assert_eq!(Some(7_u64), outcome.bytes_written());
}

/// Required host rename succeeds when the provider advertises durable rename.
#[cfg(unix)]
#[test]
fn test_host_rename_supports_durable_operation() {
    let root = tempdir().expect("rename root must be created");
    let source = root.path().join("source");
    let target = root.path().join("target");
    fs::write(&source, b"payload").expect("rename source must be written");
    let file_system = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem must open");

    let outcome = file_system
        .rename(
            &host_path_to_logical(&source).expect("source path must be logical"),
            &host_path_to_logical(&target).expect("target path must be logical"),
            RenameOptions::default().with_durability(DurabilityRequirement::Required),
        )
        .expect("advertised durable rename must succeed");

    assert!(outcome.durable());
    assert!(!source.exists());
    assert!(target.exists());
}

/// Host metadata retains the native special-entry category in provider kind.
#[cfg(unix)]
#[test]
fn test_host_stat_preserves_character_device_kind() {
    let file_system = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem must open");
    let path = host_path_to_logical(NativePath::new("/dev/null")).expect("null-device path must be logical");

    let metadata = file_system.stat(&path).expect("null-device metadata must be readable");

    assert_eq!(&FileKind::Other("local-char-device".to_owned()), metadata.kind(),);
}

/// Native I/O categories survive translation when a path component is not a
/// directory.
#[test]
fn test_stat_maps_not_a_directory_io_kind() {
    let root = tempdir().expect("host fixture root must be created");
    let file_system =
        LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host local filesystem must be opened");
    let component = root.path().join("component");
    fs::write(&component, b"payload").expect("file fixture must be written");
    file_system
        .stat(&host_path_to_logical(&component).expect("component path must be logical"))
        .expect("file fixture metadata must be readable");

    let error = file_system
        .stat(&host_path_to_logical(&component.join("child")).expect("child path must be logical"))
        .expect_err("a child below a regular file must fail");
    let native = fs::symlink_metadata(component.join("child")).expect_err("native child lookup must fail");
    let expected = match native.kind() {
        ErrorKind::NotADirectory => FsErrorKind::NotDirectory,
        ErrorKind::NotFound => FsErrorKind::NotFound,
        unexpected => panic!("unexpected native lookup category: {unexpected:?}"),
    };
    assert_eq!(error.kind(), expected);
}

/// Unsupported provider-level metadata policies fail before filesystem side
/// effects are attempted.
#[test]
fn test_rooted_operations_reject_unrepresentable_option_metadata() {
    let (_root, file_system) = rooted_file_system();
    let metadata = UserMetadata::new()
        .with("key", "value")
        .expect("test metadata should be valid");

    let write = file_system
        .write_all(
            &path("/write"),
            b"payload",
            WriteOptions::default().with_user_metadata(metadata.clone()),
        )
        .expect_err("writer metadata must be rejected");
    assert_eq!(FsErrorKind::RequirementNotMet, write.error().kind());

    let directory = file_system
        .create_directory(
            &path("/directory"),
            CreateDirectoryOptions::default().with_user_metadata(metadata),
        )
        .expect_err("directory metadata must be rejected");
    assert_eq!(FsErrorKind::RequirementNotMet, directory.kind());

    let copy = file_system
        .copy(
            &path("/missing-source"),
            &path("/target"),
            CopyOptions::file().with_preserve_metadata(MetadataPreservePolicy::UserMetadata),
        )
        .expect_err("user metadata preservation must be rejected");
    assert_eq!(FsErrorKind::RequirementNotMet, copy.error().kind());

    let content_type = file_system
        .write_all(
            &path("/typed-write"),
            b"payload",
            WriteOptions::default().with_content_type(Some("text/plain".to_owned())),
        )
        .expect_err("content type must be rejected");
    assert_eq!(FsErrorKind::RequirementNotMet, content_type.error().kind());

    for options in [
        WriteOptions::default().with_precondition(WritePrecondition::IfAbsent),
        WriteOptions::default().with_checksum(Some(Checksum::new(ChecksumAlgorithm::Sha256, "00"))),
    ] {
        let error = file_system
            .write_all(&path("/conditional-write"), b"payload", options)
            .expect_err("conditional local writes must be rejected");
        assert_eq!(FsErrorKind::RequirementNotMet, error.error().kind());
    }

    for options in [
        CopyOptions::file().with_continue_on_error(true),
        CopyOptions::file().with_server_side(ServerSidePreference::Require),
    ] {
        let error = file_system
            .copy(&path("/missing-source"), &path("/target"), options)
            .expect_err("unsupported copy option must be rejected");
        assert_eq!(FsErrorKind::RequirementNotMet, error.error().kind());
    }
}

/// Copy mode and conflict policy retain their public source-kind semantics.
#[test]
fn test_rooted_copy_maps_source_mode_and_type_conflict_skip() {
    let (_root, file_system) = rooted_file_system();
    let file = path("/file");
    let directory = path("/directory");
    file_system
        .write_all(&file, b"payload", WriteOptions::default())
        .expect("file fixture must be written");
    assert!(
        !(file_system
            .create_directory(&directory, CreateDirectoryOptions::default())
            .expect("directory fixture must be created"))
        .already_existed(),
        "directory fixture must be created"
    );

    let tree_error = file_system
        .copy(&file, &path("/tree-target"), CopyOptions::tree())
        .expect_err("tree mode must reject a regular file source");
    assert_eq!(FsErrorKind::RequirementNotMet, tree_error.error().kind());
    let file_error = file_system
        .copy(&directory, &path("/file-target"), CopyOptions::file())
        .expect_err("file mode must reject a directory source");
    assert_eq!(FsErrorKind::RequirementNotMet, file_error.error().kind());
    file_system
        .copy(&directory, &path("/auto-target"), CopyOptions::default())
        .expect("auto mode must detect a directory source");

    let skipped = file_system
        .copy(
            &file,
            &directory,
            CopyOptions::file().with_conflict(CopyConflictPolicy::Skip),
        )
        .expect("skip policy must keep an incompatible destination");
    assert_eq!(1, skipped.stats().skipped);
    assert!(
        file_system
            .stat(&directory)
            .expect("destination must remain")
            .is_directory_like()
    );
}

#[test]
fn test_copy_atomicity_guarantee_and_skip_outcomes_report_native_facts() {
    for rooted in [false, true] {
        let root = tempdir().expect("copy fixture root");
        let source = root.path().join("source");
        let target = root.path().join("target");
        fs::write(&source, b"payload").expect("copy source");
        let (filesystem, logical_source, logical_target) = if rooted {
            (
                LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded()).expect("Rooted filesystem"),
                Path::parse("/source").expect("source path"),
                Path::parse("/target").expect("target path"),
            )
        } else {
            (
                LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("Host filesystem"),
                host_path_to_logical(&source).expect("Host source"),
                host_path_to_logical(&target).expect("Host target"),
            )
        };

        let copied = filesystem
            .copy(
                &logical_source,
                &logical_target,
                CopyOptions::file().with_atomicity(AtomicityRequirement::Required),
            )
            .expect("Linux Host and Rooted support the requested native file-copy atomicity");
        assert_eq!(AchievedAtomicity::Atomic, copied.atomicity());
        assert_eq!(b"payload", fs::read(&target).expect("target was copied").as_slice());
        assert_eq!(1, copied.stats().files);
        assert_eq!(7, copied.stats().bytes);

        fs::write(&target, b"keep-existing").expect("existing destination");
        let skipped = filesystem
            .copy(
                &logical_source,
                &logical_target,
                CopyOptions::file()
                    .with_conflict(CopyConflictPolicy::Skip)
                    .with_atomicity(AtomicityRequirement::Required),
            )
            .expect("Skip does not need to perform an atomic publication");
        assert_eq!(1, skipped.stats().skipped);
        assert!(skipped.unchanged());
        assert_eq!(0, skipped.stats().files);
        assert_eq!(0, skipped.stats().bytes);
        assert_eq!(AchievedAtomicity::NonAtomic, skipped.atomicity());
        assert!(!skipped.durable());
        assert_eq!(
            b"keep-existing",
            fs::read(&target).expect("existing target remains").as_slice()
        );

        let source_tree = root.path().join("tree-source");
        let target_tree = root.path().join("tree-target");
        fs::create_dir(&source_tree).expect("tree source");
        fs::write(source_tree.join("sentinel"), b"new").expect("tree source child");
        fs::create_dir(&target_tree).expect("existing tree target");
        fs::write(target_tree.join("sentinel"), b"keep-tree").expect("tree sentinel");
        let (logical_source_tree, logical_target_tree) = if rooted {
            (
                Path::parse("/tree-source").expect("rooted source tree"),
                Path::parse("/tree-target").expect("rooted target tree"),
            )
        } else {
            (
                host_path_to_logical(&source_tree).expect("Host source tree"),
                host_path_to_logical(&target_tree).expect("Host target tree"),
            )
        };
        let skipped_tree = filesystem
            .copy(
                &logical_source_tree,
                &logical_target_tree,
                CopyOptions::tree().with_conflict(CopyConflictPolicy::Skip),
            )
            .expect("complete tree Skip is unchanged and needs no publication guarantee");
        assert!(skipped_tree.unchanged(), "tree Skip outcome facts: {skipped_tree:?}");
        assert_eq!(1, skipped_tree.stats().skipped);
        assert_eq!(0, skipped_tree.stats().files);
        assert_eq!(0, skipped_tree.stats().directories);
        assert_eq!(0, skipped_tree.stats().bytes);
        assert_eq!(AchievedAtomicity::NonAtomic, skipped_tree.atomicity());
        assert!(!skipped_tree.durable());
        assert_eq!(
            b"keep-tree".as_slice(),
            fs::read(target_tree.join("sentinel")).expect("tree target remains")
        );
        assert_eq!(1, fs::read_dir(&target_tree).expect("tree target entries").count());
    }
}

/// Replacing an existing file retains its native permissions for both
/// authorities.
#[cfg(unix)]
#[test]
fn test_replacement_preserves_existing_permissions() {
    for rooted in [false, true] {
        let root = tempdir().expect("permissions fixture");
        let target = root.path().join("target.txt");
        fs::write(&target, b"old").expect("existing target");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).expect("target permissions");
        let (filesystem, logical) = if rooted {
            (
                LocalFileSystems::rooted(root.path(), LocalResourcePolicy::standard()).expect("rooted"),
                Path::parse("/target.txt").expect("logical target"),
            )
        } else {
            (
                LocalFileSystems::host(LocalResourcePolicy::standard()).expect("host"),
                host_path_to_logical(&target).expect("host target"),
            )
        };
        filesystem
            .write_all(&logical, b"new", WriteOptions::default())
            .expect("replace");
        assert_eq!(fs::read(&target).expect("new content"), b"new");
        assert_eq!(
            fs::metadata(&target).expect("target metadata").permissions().mode() & 0o777,
            0o640,
        );
    }
}

/// Portable copy preserves the source's native permissions for both
/// authorities.
#[cfg(unix)]
#[test]
fn test_portable_copy_preserves_native_permissions() {
    for rooted in [false, true] {
        let root = tempdir().expect("permissions fixture");
        let source = root.path().join("source.txt");
        let target = root.path().join("target.txt");
        fs::write(&source, b"payload").expect("copy source");
        fs::set_permissions(&source, fs::Permissions::from_mode(0o640)).expect("source permissions");
        let (filesystem, logical_source, logical_target) = if rooted {
            (
                LocalFileSystems::rooted(root.path(), LocalResourcePolicy::standard()).expect("rooted"),
                Path::parse("/source.txt").expect("source path"),
                Path::parse("/target.txt").expect("target path"),
            )
        } else {
            (
                LocalFileSystems::host(LocalResourcePolicy::standard()).expect("host"),
                host_path_to_logical(&source).expect("host source"),
                host_path_to_logical(&target).expect("host target"),
            )
        };
        let outcome = filesystem
            .copy(
                &logical_source,
                &logical_target,
                CopyOptions::file().with_preserve_metadata(MetadataPreservePolicy::Portable),
            )
            .expect("portable copy");
        assert_eq!(outcome.metadata(), MetadataPreservePolicy::Portable);
        assert_eq!(fs::read(&target).expect("copied content"), b"payload");
        let source_mode = fs::metadata(&source).expect("source metadata").permissions().mode() & 0o777;
        let target_mode = fs::metadata(&target).expect("target metadata").permissions().mode() & 0o777;
        assert_eq!(source_mode, 0o640);
        assert_eq!(target_mode, source_mode);
    }
}

/// Copying with portable metadata preservation reports the policy actually
/// applied by the local adapter.
#[test]
fn test_rooted_copy_reports_portable_metadata_preservation() {
    let (_root, file_system) = rooted_file_system();
    let source = path("/source.txt");
    let target = path("/target.txt");
    file_system
        .write_all(&source, b"payload", WriteOptions::default())
        .expect("copy source must be written");

    let outcome = file_system
        .copy(
            &source,
            &target,
            CopyOptions::file().with_preserve_metadata(MetadataPreservePolicy::Portable),
        )
        .expect("portable metadata copy must satisfy the facade contract");

    assert_eq!(outcome.metadata(), MetadataPreservePolicy::Portable);
}

/// Rooted operation failures must preserve their public classifications.
#[test]
fn test_rooted_operations_map_missing_entries() {
    let (_root, file_system) = rooted_file_system();
    let missing = path("/missing");
    assert_eq!(
        FsErrorKind::NotFound,
        file_system.stat(&missing).expect_err("missing stat must fail").kind()
    );
    assert_eq!(
        FsErrorKind::NotFound,
        file_system
            .open_reader(&missing, Default::default())
            .expect_err("missing reader must fail")
            .kind()
    );
    assert_eq!(
        FsErrorKind::NotFound,
        file_system
            .list(&ListScope::Path((missing).clone()), ListOptions::default())
            .expect_err("missing listing must fail")
            .kind()
    );
    assert_eq!(
        FsErrorKind::NotFound,
        file_system
            .delete_file(&missing, DeleteOptions::default())
            .expect_err("missing file deletion must fail")
            .kind()
    );
    assert_eq!(
        FsErrorKind::NotFound,
        file_system
            .delete_directory(&missing, DeleteOptions::default())
            .expect_err("missing directory deletion must fail")
            .kind()
    );
    let target = path("/target");
    let rename = file_system
        .rename(&missing, &target, RenameOptions::default())
        .expect_err("missing rename must fail");
    assert_eq!(FsErrorKind::NotFound, rename.error().kind());
    assert_eq!(RenameFailureState::Unchanged, rename.state());
    let copy = file_system
        .copy(&missing, &target, CopyOptions::file())
        .expect_err("missing copy must fail");
    assert_eq!(FsErrorKind::NotFound, copy.error().kind());
    assert_eq!(CopyFailureState::Unchanged, copy.state());
    let writer = file_system
        .open_writer(&path("/absent-parent/output"), WriteOptions::default())
        .expect_err("writer without a parent must fail");
    assert_eq!(FsErrorKind::NotFound, writer.error().kind());
    let regular_file = path("/regular-file");
    file_system
        .write_all(&regular_file, b"file", WriteOptions::default())
        .expect("fixture file must be written");
    let create_directory = file_system
        .create_directory(&regular_file, CreateDirectoryOptions::default())
        .expect_err("a file cannot become a directory");
    assert_eq!(FsErrorKind::Conflict, create_directory.kind());
    let temporary_file = file_system
        .create_temp_file(TempFileOptions::default().with_parent(Some(regular_file.clone())))
        .expect_err("temporary file with a file parent must fail");
    assert_eq!(FsErrorKind::NotDirectory, temporary_file.error().kind());
    assert_eq!(Some(&regular_file), temporary_file.error().path());
    let temporary_directory = file_system
        .create_temp_directory(TempDirectoryOptions::default().with_parent(Some(regular_file.clone())))
        .expect_err("temporary directory with a file parent must fail");
    assert_eq!(FsErrorKind::NotDirectory, temporary_directory.error().kind());
    assert_eq!(Some(&regular_file), temporary_directory.error().path());
}

/// Recursive directory deletion rejects a regular file without removing it.
#[test]
fn test_rooted_delete_directory_rejects_regular_file() {
    let root = tempdir().expect("rooted fixture root must exist");
    let file = root.path().join("regular-file");
    fs::write(&file, b"must survive").expect("regular fixture file must be written");
    let file_system = LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded())
        .expect("rooted local filesystem must be opened");

    let error = file_system
        .delete_directory(&path("/regular-file"), DeleteOptions::default().with_recursive(true))
        .expect_err("a regular file is not a directory");

    assert_eq!(FsErrorKind::NotDirectory, error.kind());
    assert_eq!(b"must survive", fs::read(&file).expect("file must remain").as_slice(),);
}

/// Relative logical paths are rejected before native filesystem operations.
#[test]
fn test_relative_paths_are_rejected_by_facade_operations() {
    let file_system =
        LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host local filesystem must be opened");
    let relative = Path::parse("relative").expect("relative logical path must be syntactically valid");
    assert_eq!(
        FsErrorKind::InvalidPath,
        file_system
            .stat(&relative)
            .expect_err("relative stat path must be rejected")
            .kind(),
    );
    let target = path("/target");
    let copy = file_system
        .copy(&relative, &target, CopyOptions::file())
        .expect_err("relative copy path must be rejected");
    assert_eq!(FsErrorKind::InvalidPath, copy.error().kind());
    let rename = file_system
        .rename(&relative, &target, RenameOptions::default())
        .expect_err("relative rename path must be rejected");
    assert_eq!(FsErrorKind::InvalidPath, rename.error().kind());
}

/// Parses one absolute logical path used by the rooted adapter.
fn path(value: &str) -> Path {
    Path::parse(value).expect("test logical path must be valid")
}

/// Converts an isolated native fixture path into the host adapter namespace.
#[cfg(unix)]
fn host_path(root: &TempDir, relative: &str) -> Path {
    let native = root.path().join(relative);
    host_path_to_logical(&native).expect("test host logical path must be valid")
}

/// Host failures retain their operation-specific public error classifications.
#[cfg(unix)]
#[test]
fn test_host_operations_map_missing_native_entries() {
    let root = tempdir().expect("host fixture root must be created");
    let file_system =
        LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host local filesystem must be opened");
    let missing = host_path(&root, "missing");

    let stat = file_system.stat(&missing).expect_err("missing stat must fail");
    assert_eq!(FsErrorKind::NotFound, stat.kind());
    let reader = file_system
        .open_reader(&missing, Default::default())
        .expect_err("missing reader must fail");
    assert_eq!(FsErrorKind::NotFound, reader.kind());
    let listing = file_system
        .list(&ListScope::Path((missing).clone()), ListOptions::default())
        .expect_err("missing directory listing must fail");
    assert_eq!(FsErrorKind::NotFound, listing.kind());
    let deletion = file_system
        .delete_file(&missing, DeleteOptions::default())
        .expect_err("missing file deletion must fail");
    assert_eq!(FsErrorKind::NotFound, deletion.kind());
    let directory_deletion = file_system
        .delete_directory(&missing, DeleteOptions::default())
        .expect_err("missing directory deletion must fail");
    assert_eq!(FsErrorKind::NotFound, directory_deletion.kind());
    let renamed = host_path(&root, "renamed");
    let rename = file_system
        .rename(&missing, &renamed, RenameOptions::default())
        .expect_err("missing rename source must fail");
    assert_eq!(FsErrorKind::NotFound, rename.error().kind());
    assert_eq!(RenameFailureState::Unchanged, rename.state());
    let copy = file_system
        .copy(&missing, &renamed, CopyOptions::file())
        .expect_err("missing copy source must fail");
    assert_eq!(FsErrorKind::NotFound, copy.error().kind());
    assert_eq!(CopyFailureState::Unchanged, copy.state());

    let missing_child = host_path(&root, "absent-parent/output");
    let writer = file_system
        .open_writer(&missing_child, WriteOptions::default())
        .expect_err("writer without a parent must fail");
    assert_eq!(FsErrorKind::NotFound, writer.error().kind());

    let regular_file = root.path().join("regular-file");
    fs::write(&regular_file, b"file").expect("regular fixture file must be written");
    let create_directory = file_system
        .create_directory(&host_path(&root, "regular-file"), CreateDirectoryOptions::default())
        .expect_err("a file cannot be created as a directory");
    assert_eq!(FsErrorKind::Conflict, create_directory.kind());

    let file_parent = host_path(&root, "regular-file");
    let temporary_file = file_system
        .create_temp_file(TempFileOptions::default().with_parent(Some(file_parent.clone())))
        .expect_err("temporary file with a file parent must fail");
    assert_eq!(FsErrorKind::NotDirectory, temporary_file.error().kind());
    assert_eq!(Some(&file_parent), temporary_file.error().path());
    let temporary_directory = file_system
        .create_temp_directory(TempDirectoryOptions::default().with_parent(Some(file_parent.clone())))
        .expect_err("temporary directory with a file parent must fail");
    assert_eq!(FsErrorKind::NotDirectory, temporary_directory.error().kind());
    assert_eq!(Some(&file_parent), temporary_directory.error().path());
}

/// Recursive directory deletion rejects a host regular file without removing
/// it.
#[cfg(unix)]
#[test]
fn test_host_delete_directory_rejects_regular_file() {
    let root = tempdir().expect("host fixture root must exist");
    let file = root.path().join("regular-file");
    fs::write(&file, b"must survive").expect("regular fixture file must be written");
    let file_system =
        LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host local filesystem must be opened");

    let error = file_system
        .delete_directory(
            &host_path(&root, "regular-file"),
            DeleteOptions::default().with_recursive(true),
        )
        .expect_err("a regular file is not a directory");

    assert_eq!(FsErrorKind::NotDirectory, error.kind());
    assert_eq!(b"must survive", fs::read(&file).expect("file must remain").as_slice(),);
}

/// Host metadata preserves a symbolic link's own entry kind.
#[cfg(unix)]
#[test]
fn test_host_metadata_maps_symbolic_link_kind() {
    let root = tempdir().expect("host fixture root must exist");
    let file_system =
        LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host local filesystem must be opened");
    let referent = root.path().join("referent");
    let link = root.path().join("link");
    fs::write(&referent, b"payload").expect("referent should be written");
    symlink(&referent, &link).expect("symbolic link should be created");

    let metadata = file_system
        .stat(&host_path(&root, "link"))
        .expect("symbolic link metadata should be readable");
    assert_eq!(metadata.kind(), &FileKind::Symlink);
}

/// Host metadata maps Unix-domain sockets to the adapter's local socket kind.
#[cfg(unix)]
#[test]
fn test_host_metadata_maps_unix_socket_kind() {
    let root = tempfile::Builder::new()
        .prefix("fs-local-")
        .tempdir_in("/tmp")
        .expect("short host fixture root must exist");
    let file_system =
        LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host local filesystem must be opened");
    let socket = root.path().join("socket");
    let _listener = match UnixListener::bind(&socket) {
        Ok(listener) => listener,
        // Sandboxed Unix environments may deny AF_UNIX creation even though
        // they report a Unix target. The adapter contract cannot be exercised
        // without a socket fixture in that environment.
        Err(error) if error.kind() == ErrorKind::PermissionDenied => {
            return;
        }
        Err(error) => panic!("Unix-domain socket should be created: {error}"),
    };

    let metadata = file_system
        .stat(&host_path(&root, "socket"))
        .expect("socket metadata should be readable");
    assert_eq!(metadata.kind(), &FileKind::Other("local-socket".to_owned()));
}
