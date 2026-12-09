// =============================================================================
//    Copyright (c) 2025 - 2026 Haixing Hu.
//
//    SPDX-License-Identifier: Apache-2.0
//
//    Licensed under the Apache License, Version 2.0.
// =============================================================================
//! Regression coverage for temporary-resource SPI recovery.

use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::OsStr;
use std::path::Path as NativePath;
use std::path::PathBuf;
use std::time::Duration;

use qubit_fs::FileSystem;
use qubit_fs::copy::CopyFailureState;
use qubit_fs::copy::CopyOptions;
use qubit_fs::copy::CopyStats;
use qubit_fs::copy::MetadataPreservePolicy;
use qubit_fs::directory::CreateDirectoryOptions;
use qubit_fs::directory::DeleteOptions;
use qubit_fs::error::FsEffectState;
use qubit_fs::error::FsError;
use qubit_fs::error::FsErrorKind;
use qubit_fs::error::FsOperation;
use qubit_fs::error::OpenFailureStage;
use qubit_fs::metadata::FileSystemId;
use qubit_fs::path::Path;
use qubit_fs::path::PathComponent;
use qubit_fs::temp::PersistCleanupState;
use qubit_fs::temp::PersistFailureState;
use qubit_fs::temp::PersistOptions;
use qubit_fs::temp::TempOptions as TempFileOptions;
use qubit_fs::temp::TempOptions as TempDirectoryOptions;
use qubit_fs::temp::TempResourceState;
use qubit_fs::write::WriteOptions;
use qubit_fs_local::LocalFileSystems;
use qubit_fs_local::LocalResourcePolicy;
use qubit_fs_local::host_path_to_logical;
use qubit_local_files::error::LocalFileEffectState;
use qubit_local_files::error::LocalFileError;
use qubit_local_files::error::LocalFileErrorKind;
use qubit_local_files::outcome::LocalCopyFailure;
use qubit_local_files::test_support::install_test_fault;

#[cfg(unix)]
struct RestoreDirectoryPermissions {
    path: PathBuf,
    permissions: std::fs::Permissions,
}

#[cfg(unix)]
impl Drop for RestoreDirectoryPermissions {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.path, self.permissions.clone());
    }
}

#[cfg(unix)]
#[test]
fn test_recovery_cleanup_failure_maps_context_and_allows_retry() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().expect("fixture root should exist");
    std::fs::write(root.path().join("external-sentinel"), b"preserve").expect("external sentinel should exist");
    let filesystem = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem should open");
    let parent = host_path_to_logical(root.path()).expect("host parent should convert");
    let create_fault = install_test_fault("temp-identity-file-cleanup").expect("partial creation fault should install");
    let mut failure = filesystem
        .create_temp_file(TempFileOptions::default().with_parent(Some(parent.clone())))
        .expect_err("identity failure should retain partial cleanup ownership");
    let cause = failure
        .error()
        .source()
        .and_then(|source| source.downcast_ref::<LocalFileError>())
        .expect("native creation error should remain the cause");
    assert!(
        cause.cleanup_error().is_some(),
        "creation retained the sandbox cleanup failure"
    );
    let sandbox_candidates: Vec<_> = std::fs::read_dir(root.path())
        .expect("read fixture root")
        .map(|entry| entry.expect("fixture entry").path())
        .filter(|path| path.file_name() != Some(OsStr::new("external-sentinel")))
        .collect();
    assert_eq!(
        1,
        sandbox_candidates.len(),
        "partial creation leaves one sandbox in the fixture"
    );
    let sandbox = sandbox_candidates.into_iter().next().expect("sandbox candidate");
    assert!(
        sandbox.starts_with(root.path()),
        "sandbox must stay inside the test fixture"
    );
    let original_permissions = std::fs::metadata(&sandbox).expect("sandbox metadata").permissions();
    let _restore_permissions = RestoreDirectoryPermissions {
        path: sandbox.clone(),
        permissions: original_permissions.clone(),
    };
    std::fs::set_permissions(
        &sandbox,
        std::fs::Permissions::from_mode(original_permissions.mode() & !0o222),
    )
    .expect("make only the fixture sandbox read-only");

    let mut recovery = failure
        .take_recovery()
        .expect("partial native resource ownership is retained");
    drop(create_fault);
    let cleanup_error = recovery
        .cleanup()
        .expect_err("read-only sandbox should reject native cleanup");
    assert_eq!(FsErrorKind::PermissionDenied, cleanup_error.kind());
    assert_eq!(FsOperation::CleanupTemp, cleanup_error.operation());
    assert_eq!(Some(&parent), cleanup_error.path());
    assert_eq!(Some("local-file"), cleanup_error.provider());
    assert_eq!(
        qubit_fs::error::RecoveryCleanupState::Indeterminate,
        recovery.cleanup_state()
    );

    std::fs::set_permissions(&sandbox, original_permissions).expect("restore sandbox permissions");
    recovery
        .cleanup()
        .expect("cleanup retry succeeds after permission restoration");
    assert_eq!(
        b"preserve".as_slice(),
        std::fs::read(root.path().join("external-sentinel")).expect("external resource remains")
    );
}

#[test]
fn test_host_rejects_relative_temp_parent_for_file_and_directory() {
    let filesystem = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem");
    let parent = Path::parse("relative-parent").expect("relative parent path parses");

    let file_error = filesystem
        .create_temp_file(TempFileOptions::default().with_parent(Some(parent.clone())))
        .expect_err("Host temp files require absolute parents");
    assert_eq!(OpenFailureStage::Preflight, file_error.stage());
    assert_eq!(FsErrorKind::InvalidPath, file_error.error().kind());
    assert_eq!(FsOperation::CreateTemp, file_error.error().operation());
    assert_eq!(Some(&parent), file_error.error().path());

    let directory_error = filesystem
        .create_temp_directory(TempDirectoryOptions::default().with_parent(Some(parent.clone())))
        .expect_err("Host temp directories require absolute parents");
    assert_eq!(OpenFailureStage::Preflight, directory_error.stage());
    assert_eq!(FsErrorKind::InvalidPath, directory_error.error().kind());
    assert_eq!(FsOperation::CreateTemp, directory_error.error().operation());
    assert_eq!(Some(&parent), directory_error.error().path());
}

#[test]
fn test_partial_temp_creation_recovery_survives_cleanup_retry() {
    for (rooted, directory, create_fault) in [
        (false, false, "temp-identity-file-cleanup"),
        (false, true, "temp-identity-file-cleanup"),
        (true, false, "rooted-temp-file-open-cleanup"),
        (true, true, "rooted-temp-directory-create-cleanup"),
    ] {
        let root = tempfile::tempdir().expect("fixture root should exist");
        std::fs::write(root.path().join("external-sentinel"), b"preserve").expect("external sentinel should exist");
        let filesystem = if rooted {
            LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded())
                .expect("rooted filesystem should open")
        } else {
            LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem should open")
        };
        let parent = if rooted {
            Path::parse("/").expect("root path should parse")
        } else {
            host_path_to_logical(root.path()).expect("host parent should convert")
        };
        let _create_fault = install_test_fault(create_fault).expect("partial creation fault should install");
        let mut failure = if directory {
            filesystem
                .create_temp_directory(TempDirectoryOptions::default().with_parent(Some(parent.clone())))
                .expect_err("partial directory creation should fail")
        } else {
            filesystem
                .create_temp_file(TempFileOptions::default().with_parent(Some(parent.clone())))
                .expect_err("partial file creation should fail")
        };

        assert_eq!(OpenFailureStage::ProviderOpen, failure.stage());
        assert_eq!(FsOperation::CreateTemp, failure.error().operation());
        assert_eq!(Some(&parent), failure.error().path());
        assert_eq!(Some(FsEffectState::PartiallyApplied), failure.error().effect_state());
        let cause = failure
            .error()
            .source()
            .and_then(|source| source.downcast_ref::<LocalFileError>())
            .expect("native creation error should remain the cause");
        assert!(
            cause.cleanup_error().is_some(),
            "the native creation path records its injected cleanup failure"
        );
        let recovery = failure
            .take_recovery()
            .expect("partial native resource ownership is retained");
        let mut recovery = recovery;
        drop(_create_fault);
        let retained_entries: BTreeSet<_> = std::fs::read_dir(root.path())
            .expect("fixture root should be readable before cleanup retry")
            .map(|entry| {
                entry
                    .expect("fixture entry should be readable before cleanup retry")
                    .file_name()
            })
            .collect();
        let sentinel = OsStr::new("external-sentinel");
        assert!(
            retained_entries.contains(sentinel),
            "external sentinel should remain before cleanup retry"
        );
        assert!(
            retained_entries.iter().any(|entry| entry != sentinel),
            "at least one partial resource entry should remain before cleanup retry"
        );
        recovery
            .cleanup()
            .expect("explicit cleanup retry should succeed after the injected creation cleanup failure");
        let remaining_entries: BTreeSet<_> = std::fs::read_dir(root.path())
            .expect("fixture root should be readable after cleanup retry")
            .map(|entry| {
                entry
                    .expect("fixture entry should be readable after cleanup retry")
                    .file_name()
            })
            .collect();
        assert_eq!(
            [sentinel.to_os_string()]
                .into_iter()
                .collect::<BTreeSet<_>>(),
            remaining_entries,
            "cleanup retry should remove every partial resource entry"
        );
        assert_eq!(
            b"preserve".as_slice(),
            std::fs::read(root.path().join("external-sentinel")).expect("external resource remains")
        );
    }
}

#[test]
fn test_temp_create_failure_without_recovery_does_not_claim_partial_effect() {
    let root = tempfile::tempdir().expect("fixture root should exist");
    std::fs::write(root.path().join("external-sentinel"), b"preserve").expect("sentinel should exist");
    let filesystem = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem should open");
    let parent = host_path_to_logical(root.path()).expect("host parent should convert");
    let _fault = install_test_fault("temp-identity-file").expect("pre-cleanup creation fault should install");

    let failure = filesystem
        .create_temp_file(TempFileOptions::default().with_parent(Some(parent)))
        .expect_err("identity verification should fail after cleanup");

    assert_eq!(OpenFailureStage::ProviderOpen, failure.stage());
    assert!(
        failure.recovery().is_none(),
        "successful native cleanup leaves no recovery owner"
    );
    assert_ne!(Some(FsEffectState::PartiallyApplied), failure.error().effect_state());
    assert_eq!(
        b"preserve".as_slice(),
        std::fs::read(root.path().join("external-sentinel")).expect("external sentinel remains")
    );
}

/// Temporary resources retain the caller's parent alias across creation,
/// explicit publication, and generated keep targets.
#[cfg(unix)]
#[test]
fn test_temp_resources_preserve_requested_parent_alias() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().expect("alias fixture");
    std::fs::create_dir(root.path().join("real")).expect("real parent");
    symlink("real", root.path().join("alias")).expect("relative parent alias");
    let host_parent = host_path_to_logical(&root.path().join("alias")).expect("host alias path");
    let host = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem");
    let rooted = LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded()).expect("rooted filesystem");
    for (filesystem, parent) in [
        (host, host_parent),
        (rooted.clone(), Path::parse("/alias").expect("rooted alias")),
    ] {
        let prefix = format!("{}/", parent.as_str());
        let mut file = filesystem
            .create_temp_file(TempFileOptions::default().with_parent(Some(parent.clone())))
            .expect("create aliased temporary file");
        assert!(file.path().as_str().starts_with(&prefix));
        let target = Path::parse(&format!("{prefix}published")).expect("publication target");
        let outcome = file
            .persist(&target, PersistOptions::default())
            .expect("publish through alias");
        assert_eq!(outcome.target(), &target);
        assert!(
            !(filesystem
                .delete_file(&target, DeleteOptions::default())
                .expect("remove publication"))
            .already_missing(),
            "remove publication"
        );
        let mut kept_file = filesystem
            .create_temp_file(TempFileOptions::default().with_parent(Some(parent.clone())))
            .expect("create file to keep through alias");
        let outcome = kept_file.keep().expect("keep file under requested parent");
        assert!(outcome.target().as_str().starts_with(&prefix));
        assert!(
            !(filesystem
                .delete_file(outcome.target(), DeleteOptions::default())
                .expect("remove kept file"))
            .already_missing(),
            "remove kept file"
        );
        let mut directory = filesystem
            .create_temp_directory(TempDirectoryOptions::default().with_parent(Some(parent)))
            .expect("create aliased temporary directory");
        assert!(directory.path().as_str().starts_with(&prefix));
        let outcome = directory.keep().expect("keep under requested parent");
        assert!(outcome.target().as_str().starts_with(&prefix));
        assert!(
            !(filesystem
                .delete_directory(outcome.target(), DeleteOptions::default())
                .expect("remove kept directory"))
            .already_missing(),
            "remove kept directory"
        );
    }

    let relative_alias = Path::parse("alias").expect("relative rooted alias");
    let mut relative_file = rooted
        .create_temp_file(TempFileOptions::default().with_parent(Some(relative_alias.clone())))
        .expect("create temporary file through relative alias");
    assert!(relative_file.path().as_str().starts_with("/alias/"));
    let relative_file_target = Path::parse("/alias/published-relative").expect("relative alias target");
    let outcome = relative_file
        .persist(&relative_file_target, PersistOptions::default())
        .expect("publish through relative alias");
    assert_eq!(outcome.target(), &relative_file_target);
    assert!(
        !(rooted
            .delete_file(&relative_file_target, DeleteOptions::default())
            .expect("remove relative alias publication"))
        .already_missing(),
        "remove relative alias publication"
    );
    let mut relative_directory = rooted
        .create_temp_directory(TempDirectoryOptions::default().with_parent(Some(relative_alias)))
        .expect("create temporary directory through relative alias");
    assert!(relative_directory.path().as_str().starts_with("/alias/"));
    let outcome = relative_directory.keep().expect("keep through relative alias");
    assert!(outcome.target().as_str().starts_with("/alias/"));
    assert!(
        !(rooted
            .delete_directory(outcome.target(), DeleteOptions::default())
            .expect("remove relative alias kept directory"))
        .already_missing(),
        "remove relative alias kept directory"
    );
}

/// Relative Rooted parents project to usable absolute logical paths.
#[test]
fn test_rooted_temp_file_relative_parent() {
    let root = tempfile::tempdir().expect("fixture root");
    std::fs::create_dir(root.path().join("reports")).expect("reports parent");
    let filesystem =
        LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded()).expect("rooted filesystem");

    for (parent, prefix, creates_parent) in [("reports", "/reports/", false), ("new/reports", "/new/reports/", true)] {
        for keep in [false, true] {
            let options = TempFileOptions::default()
                .with_parent(Some(Path::parse(parent).expect("relative parent")))
                .with_create_parent(creates_parent);
            let mut resource = filesystem.create_temp_file(options).expect("relative parent creation");
            let created = resource.path().clone();
            assert!(created.is_absolute());
            assert!(created.as_str().starts_with(prefix));
            filesystem.stat(&created).expect("returned path is usable");
            if keep {
                let outcome = resource.keep().expect("keep temporary file");
                assert!(outcome.target().as_str().starts_with(prefix));
                filesystem.stat(outcome.target()).expect("kept target is usable");
                assert!(
                    !(filesystem
                        .delete_file(outcome.target(), DeleteOptions::default())
                        .expect("remove kept file"))
                    .already_missing(),
                    "remove kept file"
                );
            } else {
                resource.cleanup().expect("explicit cleanup");
                assert_eq!(
                    filesystem.stat(&created).expect_err("resource removed").kind(),
                    FsErrorKind::NotFound
                );
            }
            if creates_parent {
                filesystem
                    .stat(&Path::parse(parent).expect("relative parent"))
                    .expect("created parent remains after resource lifecycle");
            }
        }
    }
}

/// Relative Rooted parents project to usable absolute logical paths.
#[test]
fn test_rooted_temp_directory_relative_parent() {
    let root = tempfile::tempdir().expect("fixture root");
    std::fs::create_dir(root.path().join("reports")).expect("reports parent");
    let filesystem =
        LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded()).expect("rooted filesystem");

    for (parent, prefix, creates_parent) in [("reports", "/reports/", false), ("new/reports", "/new/reports/", true)] {
        for keep in [false, true] {
            let options = TempDirectoryOptions::default()
                .with_parent(Some(Path::parse(parent).expect("relative parent")))
                .with_create_parent(creates_parent);
            let mut resource = filesystem
                .create_temp_directory(options)
                .expect("relative parent creation");
            let created = resource.path().clone();
            assert!(created.is_absolute());
            assert!(created.as_str().starts_with(prefix));
            filesystem.stat(&created).expect("returned path is usable");
            if keep {
                let outcome = resource.keep().expect("keep temporary directory");
                assert!(outcome.target().as_str().starts_with(prefix));
                filesystem.stat(outcome.target()).expect("kept target is usable");
                assert!(
                    !(filesystem
                        .delete_directory(outcome.target(), DeleteOptions::default())
                        .expect("remove kept directory"))
                    .already_missing(),
                    "remove kept directory"
                );
            } else {
                resource.cleanup().expect("explicit cleanup");
                assert_eq!(
                    filesystem.stat(&created).expect_err("resource removed").kind(),
                    FsErrorKind::NotFound
                );
            }
            if creates_parent {
                filesystem
                    .stat(&Path::parse(parent).expect("relative parent"))
                    .expect("created parent remains after resource lifecycle");
            }
        }
    }
}

/// A successful child with no matching test must not certify fault execution.
#[test]
#[should_panic(expected = "fault child did not complete requested action")]
fn test_fault_child_rejects_missing_exact_test() {
    run_in_test_fault_process(
        "__qubit_fs_local_nonexistent_fault_test__",
        "persist-install-indeterminate",
        || panic!("a nonexistent test cannot execute this action"),
    );
}

fn run_in_test_fault_process<F>(test_name: &str, fault: &str, action: F)
where
    F: FnOnce(),
{
    const TEST_FAULT_ENV: &str = "QUBIT_LOCAL_FILES_TEST_FAULT";
    const TEST_FAULT_CHILD_ENV: &str = "QUBIT_LOCAL_FILES_TEST_FAULT_CHILD";
    let completion = format!("QUBIT_FS_LOCAL_FAULT_COMPLETED:{test_name}:{fault}");
    if std::env::var_os(TEST_FAULT_ENV).is_some_and(|selected| selected == OsStr::new(fault)) {
        let _fault = install_test_fault(fault).expect("test fault controller should install");
        action();
        eprintln!("{completion}");
        return;
    }
    if std::env::var_os(TEST_FAULT_CHILD_ENV).is_some() {
        return;
    }
    let executable = std::env::current_exe().expect("test executable should be available");
    let output = std::process::Command::new(executable)
        .arg("--exact")
        .arg(test_name)
        .arg("--nocapture")
        .env(TEST_FAULT_ENV, fault)
        .env(TEST_FAULT_CHILD_ENV, "1")
        .output()
        .expect("test fault child should launch");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "test fault child should pass\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stderr.lines().any(|line| line == completion),
        "fault child did not complete requested action: {test_name}\nstdout:\n{stdout}\nstderr:\n{stderr}",
    );
}

fn generated_keep_target(parent: &Path, source: &Path) -> Path {
    let name = source.file_name().expect("temporary resource has a final name");
    Path::parse(&format!("{}/{name}", parent.as_str().trim_end_matches('/'))).expect("generated keep target")
}

/// Failed keep reports the generated target while retaining the native source.
#[test]
fn test_keep_failure_reports_generated_target() {
    let root = tempfile::tempdir().expect("fixture root");
    std::fs::create_dir(root.path().join("parent")).expect("keep parent");
    let host_parent = host_path_to_logical(&root.path().join("parent")).expect("host parent");
    let host = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem");
    let rooted = LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded()).expect("rooted filesystem");

    for (filesystem, parent) in [
        (host, host_parent),
        (rooted, Path::parse("/parent").expect("rooted parent")),
    ] {
        let mut file = filesystem
            .create_temp_file(TempFileOptions::default().with_parent(Some(parent.clone())))
            .expect("temporary file");
        let source = file.path().clone();
        let expected = generated_keep_target(&parent, &source);
        let native_target = root
            .path()
            .join("parent")
            .join(expected.file_name().expect("target name"));
        std::fs::write(&native_target, b"existing file").expect("conflicting file target");

        let failure = file.keep().expect_err("existing generated file target rejects keep");
        assert_ne!(expected, source);
        assert_eq!(Some(&expected), failure.error().target());
        assert!(failure.error().to_string().contains("InstallDestination"));
        assert_eq!(FsOperation::KeepTemp, failure.error().operation());
        assert!(failure.error().provider().is_some());
        assert_eq!(PersistFailureState::NotPublished, failure.state());
        assert_eq!(Some(FsEffectState::Unchanged), failure.error().effect_state());
        let native = failure
            .error()
            .source()
            .and_then(|source| source.downcast_ref::<LocalFileError>())
            .expect("native keep cause");
        assert_eq!(LocalFileErrorKind::AlreadyExists, native.kind());
        assert_eq!(TempResourceState::Owned, file.state());
        assert_eq!(
            b"existing file",
            std::fs::read(&native_target).expect("target remains").as_slice()
        );
        file.cleanup().expect("source remains recoverable");

        let mut directory = filesystem
            .create_temp_directory(TempDirectoryOptions::default().with_parent(Some(parent.clone())))
            .expect("temporary directory");
        let source = directory.path().clone();
        let expected = generated_keep_target(&parent, &source);
        let native_target = root
            .path()
            .join("parent")
            .join(expected.file_name().expect("target name"));
        std::fs::create_dir(&native_target).expect("conflicting directory target");
        std::fs::write(native_target.join("marker"), b"existing directory").expect("directory marker");

        let failure = directory
            .keep()
            .expect_err("existing generated directory target rejects keep");
        assert_ne!(expected, source);
        assert_eq!(Some(&expected), failure.error().target());
        assert!(failure.error().to_string().contains("InstallDestination"));
        assert_eq!(FsOperation::KeepTemp, failure.error().operation());
        assert!(failure.error().provider().is_some());
        assert_eq!(PersistFailureState::NotPublished, failure.state());
        assert_eq!(Some(FsEffectState::Unchanged), failure.error().effect_state());
        let native = failure
            .error()
            .source()
            .and_then(|source| source.downcast_ref::<LocalFileError>())
            .expect("native keep cause");
        assert_eq!(LocalFileErrorKind::AlreadyExists, native.kind());
        assert_eq!(TempResourceState::Owned, directory.state());
        assert_eq!(
            b"existing directory",
            std::fs::read(native_target.join("marker"))
                .expect("marker remains")
                .as_slice()
        );
        directory.cleanup().expect("source remains recoverable");
    }
}

/// A Host install failure retains the generated target and unknown publication
/// state.
#[test]
fn test_keep_install_failure_retains_target_and_state() {
    const TEST_NAME: &str = "test_keep_install_failure_retains_target_and_state";
    run_in_test_fault_process(TEST_NAME, "persist-install-indeterminate", || {
        let root = tempfile::tempdir().expect("fixture root");
        std::fs::create_dir(root.path().join("parent")).expect("keep parent");
        let host_parent = host_path_to_logical(&root.path().join("parent")).expect("host parent");
        let host = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem");
        let mut file = host
            .create_temp_file(TempFileOptions::default().with_parent(Some(host_parent.clone())))
            .expect("temporary file");
        let expected = generated_keep_target(&host_parent, file.path());
        let failure = file.keep().expect_err("injected installation failure");

        assert_eq!(Some(&expected), failure.error().target());
        assert!(failure.error().to_string().contains("InstallDestination"));
        assert_eq!(FsOperation::KeepTemp, failure.error().operation());
        assert!(failure.error().provider().is_some());
        assert_eq!(PersistFailureState::Indeterminate, failure.state());
        assert_eq!(Some(FsEffectState::Indeterminate), failure.error().effect_state());
        assert_eq!(None, failure.publication_target());
        assert_eq!(TempResourceState::Indeterminate, file.state());
        assert!(
            failure
                .error()
                .source()
                .and_then(|source| source.downcast_ref::<LocalFileError>())
                .is_some()
        );
    });
}

/// Keep failures retain the caller's parent alias in both authority modes.
#[cfg(unix)]
#[test]
fn test_keep_failure_preserves_requested_parent_alias() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().expect("fixture root");
    std::fs::create_dir(root.path().join("real")).expect("real parent");
    symlink("real", root.path().join("alias")).expect("parent alias");
    let host_parent = host_path_to_logical(&root.path().join("alias")).expect("host alias");
    let host = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem");
    let rooted = LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded()).expect("rooted filesystem");

    for (filesystem, parent) in [
        (host, host_parent),
        (rooted, Path::parse("/alias").expect("rooted alias")),
    ] {
        let mut file = filesystem
            .create_temp_file(TempFileOptions::default().with_parent(Some(parent.clone())))
            .expect("temporary file");
        let source = file.path().clone();
        let expected = generated_keep_target(&parent, &source);
        let target_name = expected.file_name().expect("target name").to_string();
        std::fs::write(root.path().join("real").join(&target_name), b"existing").expect("conflicting target");
        let failure = file.keep().expect_err("alias target conflict");
        assert_eq!(Some(&expected), failure.error().target());
        assert_ne!(Some(&source), failure.error().target());
        file.cleanup().expect("source remains recoverable");

        let mut directory = filesystem
            .create_temp_directory(TempDirectoryOptions::default().with_parent(Some(parent.clone())))
            .expect("temporary directory");
        let source = directory.path().clone();
        let expected = generated_keep_target(&parent, &source);
        let target_name = expected.file_name().expect("target name").to_string();
        std::fs::create_dir(root.path().join("real").join(&target_name)).expect("conflicting target directory");
        let failure = directory.keep().expect_err("alias target directory conflict");
        assert_eq!(Some(&expected), failure.error().target());
        assert_ne!(Some(&source), failure.error().target());
        directory.cleanup().expect("source remains recoverable");
    }
}

/// A recursive native copy failure exposes both the logical request root and
/// the logical child entry that failed.
#[test]
fn test_copy_failure_maps_recursive_failed_child_paths() {
    const TEST_NAME: &str = "test_copy_failure_maps_recursive_failed_child_paths";
    run_in_test_fault_process(TEST_NAME, "copy-staging-copy-second", || {
        let directory = tempfile::tempdir().expect("copy fixture directory must be created");
        let source = directory.path().join("source");
        let target = directory.path().join("target");
        std::fs::create_dir(&source).expect("copy source must be created");
        std::fs::write(source.join("first"), b"payload").expect("first source child must be written");
        std::fs::write(source.join("second"), b"payload").expect("second source child must be written");
        let source_logical = host_path_to_logical(&source).expect("source path must convert to logical path");
        let target_logical = host_path_to_logical(&target).expect("target path must convert to logical path");
        let source_children = ["first", "second"].map(|name| {
            host_path_to_logical(&source.join(name)).expect("source child path must convert to logical path")
        });
        let target_children = ["first", "second"].map(|name| {
            host_path_to_logical(&target.join(name)).expect("target child path must convert to logical path")
        });

        let failure = LocalFileSystems::host(LocalResourcePolicy::unbounded())
            .expect("host filesystem must be created")
            .copy(&source_logical, &target_logical, CopyOptions::tree())
            .expect_err("second child fault must fail the copy");

        assert_eq!(CopyFailureState::PartiallyPublished, failure.state());
        assert_eq!(Some(FsEffectState::PartiallyApplied), failure.error().effect_state());
        assert_eq!(Some(&source_logical), failure.error().path());
        assert_eq!(Some(&target_logical), failure.error().target());
        assert_eq!(1, failure.partial_stats().files);
        assert_eq!(7, failure.partial_stats().bytes);
        assert_eq!(0, failure.partial_stats().symlinks);
        assert_eq!(Some("local-file"), failure.error().provider());
        assert!(
            failure
                .error()
                .source()
                .and_then(|source| source.downcast_ref::<LocalCopyFailure>())
                .and_then(|native| native.source())
                .and_then(|source| source.downcast_ref::<LocalFileError>())
                .is_some()
        );
        let failed_source = failure.error().failure_path().expect("failed child source path");
        let failed_target = failure.error().failure_target().expect("failed child target path");
        let failed_child_index = source_children
            .iter()
            .position(|path| path == failed_source)
            .expect("failure path must identify one of the source children");
        assert_eq!(Some(&target_children[failed_child_index]), Some(failed_target));
        assert!(target.is_dir(), "the partially published tree remains visible");
        assert_eq!(
            1,
            std::fs::read_dir(&target)
                .expect("target tree should be readable")
                .count()
        );
    });
}

/// A copy deadline after creating a missing parent remains partially applied
/// even though the destination itself was never published.
#[test]
fn test_copy_failure_maps_created_parent_without_published_target() {
    const TEST_NAME: &str = "test_copy_failure_maps_created_parent_without_published_target";
    run_in_test_fault_process(TEST_NAME, "host-copy-parent-after-first-create", || {
        let directory = tempfile::tempdir().expect("copy fixture directory must be created");
        let source = directory.path().join("source");
        let parent = directory.path().join("new-parent");
        let target = parent.join("child").join("target");
        std::fs::write(&source, b"payload").expect("copy source must be written");
        let source_logical = host_path_to_logical(&source).expect("source path must convert to logical path");
        let target_logical = host_path_to_logical(&target).expect("target path must convert to logical path");

        let failure = LocalFileSystems::host(LocalResourcePolicy::unbounded())
            .expect("host filesystem must be created")
            .copy(
                &source_logical,
                &target_logical,
                CopyOptions::file()
                    .with_create_parent(true)
                    .with_deadline(Some(Duration::from_secs(60))),
            )
            .expect_err("parent creation deadline must fail the copy");

        assert_eq!(CopyFailureState::PartiallyPublished, failure.state());
        assert_eq!(FsErrorKind::Timeout, failure.error().kind());
        assert_eq!(FsOperation::Copy, failure.error().operation());
        assert!(
            failure
                .error()
                .source()
                .and_then(|source| source.downcast_ref::<LocalCopyFailure>())
                .is_some_and(|native| native.error().io_error_kind() == std::io::ErrorKind::TimedOut),
            "the timeout remains available as a typed native copy cause"
        );
        assert_eq!(Some(FsEffectState::PartiallyApplied), failure.error().effect_state());
        assert_eq!(Some(&source_logical), failure.error().path());
        assert_eq!(Some(&target_logical), failure.error().target());
        assert_eq!(CopyStats::default(), *failure.partial_stats());
        assert!(parent.is_dir(), "the first parent component was created");
        assert!(!parent.join("child").exists(), "later parent components remain absent");
        assert!(!target.exists(), "the requested destination was never published");
        assert!(source.exists(), "the source remains intact");
        assert_eq!(
            b"payload".as_slice(),
            std::fs::read(&source).expect("copy source remains readable")
        );
    });
}

#[test]
fn test_rooted_tree_copy_failure_retains_partial_effect_and_native_cause() {
    const TEST_NAME: &str = "test_rooted_tree_copy_failure_retains_partial_effect_and_native_cause";
    run_in_test_fault_process(TEST_NAME, "rooted-copy-directory-read", || {
        let root = tempfile::tempdir().expect("copy fixture directory must be created");
        let source_native = root.path().join("source");
        let target_native = root.path().join("target");
        std::fs::create_dir(&source_native).expect("source directory should exist");
        std::fs::write(source_native.join("child"), b"payload").expect("source child should exist");
        let source = Path::parse("source").expect("relative Rooted source");
        let target = Path::parse("target").expect("relative Rooted target");
        let filesystem = LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded())
            .expect("Rooted filesystem should open");

        let failure = filesystem
            .copy(&source, &target, CopyOptions::tree())
            .expect_err("source directory reader fault should fail the tree copy");

        assert_eq!(CopyFailureState::PartiallyPublished, failure.state());
        assert_eq!(Some(FsEffectState::PartiallyApplied), failure.error().effect_state());
        assert_eq!(Some(&source), failure.error().path());
        assert_eq!(Some(&target), failure.error().target());
        assert_eq!(Some(&source), failure.error().failure_path());
        assert_eq!(Some(&target), failure.error().failure_target());
        assert_eq!(1, failure.partial_stats().directories);
        assert_eq!(0, failure.partial_stats().files);
        assert_eq!(0, failure.partial_stats().bytes);
        assert_eq!(Some("local-file"), failure.error().provider());
        assert!(
            failure
                .error()
                .source()
                .and_then(|source| source.downcast_ref::<LocalCopyFailure>())
                .and_then(|native| native.source())
                .and_then(|source| source.downcast_ref::<LocalFileError>())
                .is_some()
        );
        assert!(source_native.is_dir());
        assert!(target_native.is_dir(), "partial destination root remains visible");
        assert_eq!(
            0,
            std::fs::read_dir(&target_native)
                .expect("partial target should be readable")
                .count()
        );
    });
}

#[test]
fn test_host_and_rooted_temp_persist_install_faults_retain_retry_ownership() {
    macro_rules! assert_persist_fault_and_retry {
        ($temporary:ident, $filesystem:ident, $target:ident, $target_native:ident, $parent_native:ident, $rooted:ident, $directory:ident) => {{
            let source = $temporary.path().clone();
            assert!(
                !$parent_native.exists(),
                "parent must start absent; rooted={}, directory={}",
                $rooted,
                $directory
            );
            let fault = install_test_fault("temp-persist-install").expect("persist fault should install");
            let failure = $temporary
                .persist(&$target, PersistOptions::default().with_create_parent())
                .expect_err("injected destination install error should preserve the temporary resource");

            assert_eq!(PersistFailureState::NotPublished, failure.state());
            assert_eq!(
                FsErrorKind::AlreadyExists,
                failure.error().kind(),
                "rooted={}, directory={}, mapped={failure}",
                $rooted,
                $directory
            );
            assert_eq!(FsOperation::PersistTemp, failure.error().operation());
            assert_eq!(Some(&source), failure.error().path());
            assert_eq!(Some(&$target), failure.error().target());
            assert_eq!(Some("local-file"), failure.error().provider());
            assert!(
                $parent_native.is_dir(),
                "parent persists; rooted={}, directory={}",
                $rooted,
                $directory
            );
            let native_cause = failure
                .error()
                .source()
                .and_then(|cause| cause.downcast_ref::<LocalFileError>())
                .expect("native persist error should remain the cause");
            assert_eq!(
                LocalFileErrorKind::AlreadyExists,
                native_cause.kind(),
                "rooted={}, directory={}, cause={native_cause}",
                $rooted,
                $directory
            );
            assert_eq!(
                Some(LocalFileEffectState::PartiallyApplied),
                native_cause.effect_state(),
                "rooted={}, directory={}",
                $rooted,
                $directory
            );
            assert_eq!(
                Some(FsEffectState::PartiallyApplied),
                failure.error().effect_state(),
                "rooted={}, directory={}",
                $rooted,
                $directory
            );
            assert_eq!(TempResourceState::Owned, $temporary.state());
            assert!(!$target_native.exists());
            assert!(
                $filesystem.stat(&source).is_ok(),
                "owned source remains after failed persistence"
            );
            drop(fault);

            $temporary
                .persist(&$target, PersistOptions::default().with_create_parent())
                .expect("retained source should retry after the injected fault is consumed");
            assert_eq!(TempResourceState::Persisted, $temporary.state());
            assert!($filesystem.stat(&$target).is_ok(), "retry publishes target");
        }};
    }

    for rooted in [false, true] {
        for directory in [false, true] {
            let root = tempfile::tempdir().expect("persist fixture root should exist");
            std::fs::write(root.path().join("external-sentinel"), b"preserve").expect("external sentinel should exist");
            let filesystem = if rooted {
                LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded())
                    .expect("Rooted filesystem should open")
            } else {
                LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("Host filesystem should open")
            };
            let target_native = root.path().join("created-parent").join("published");
            let target = if rooted {
                Path::parse("/created-parent/published").expect("absolute Rooted target")
            } else {
                host_path_to_logical(&target_native).expect("absolute Host target")
            };
            let parent_native = root.path().join("created-parent");
            let temp_parent = if rooted {
                Path::parse("/").expect("Rooted filesystem root")
            } else {
                host_path_to_logical(root.path()).expect("absolute Host temp parent")
            };

            if directory {
                let options = TempDirectoryOptions::default().with_parent(Some(temp_parent.clone()));
                let mut temporary = filesystem
                    .create_temp_directory(options)
                    .expect("temporary directory should open");
                assert_persist_fault_and_retry!(
                    temporary,
                    filesystem,
                    target,
                    target_native,
                    parent_native,
                    rooted,
                    directory
                );
            } else {
                let mut temporary = filesystem
                    .create_temp_file(TempFileOptions::default().with_parent(Some(temp_parent)))
                    .expect("temporary file should open");
                assert_persist_fault_and_retry!(
                    temporary,
                    filesystem,
                    target,
                    target_native,
                    parent_native,
                    rooted,
                    directory
                );
            }
            assert_eq!(
                b"preserve".as_slice(),
                std::fs::read(root.path().join("external-sentinel")).expect("external resource remains")
            );
        }
    }
}

/// Invalid target conversion reports the target while retaining cleanup access.
#[test]
fn test_invalid_persist_target_retains_temp_files_and_directories_for_cleanup() {
    let root = tempfile::tempdir().expect("fixture root");
    let filesystem =
        LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded()).expect("rooted filesystem");
    let target = Path::parse("/invalid%00target").expect("NUL target remains a logical path");

    let mut file = filesystem
        .create_temp_file(TempFileOptions::default())
        .expect("temporary file");
    let file_source = file.path().clone();
    let file_failure = file
        .persist(&target, PersistOptions::default())
        .expect_err("target conversion should fail");
    assert_eq!(FsErrorKind::InvalidPath, file_failure.error().kind());
    assert_eq!(FsOperation::PersistTemp, file_failure.error().operation());
    assert_eq!(Some(&file_source), file_failure.error().path());
    assert_eq!(Some(&target), file_failure.error().target());
    assert_eq!(Some(&target), file_failure.error().failure_target());
    assert_eq!(Some("local-file"), file_failure.error().provider());
    assert_eq!(Some(FsEffectState::Unchanged), file_failure.error().effect_state());
    assert!(file_failure.error().source().is_some());
    assert!(
        file_failure
            .error()
            .source()
            .and_then(|cause| cause.source())
            .and_then(|cause| cause.downcast_ref::<LocalFileError>())
            .is_some()
    );
    file.cleanup().expect("failed file publication remains cleanable");

    let mut directory = filesystem
        .create_temp_directory(TempDirectoryOptions::default())
        .expect("temporary directory");
    let directory_source = directory.path().clone();
    let directory_failure = directory
        .persist(&target, PersistOptions::default())
        .expect_err("target conversion should fail");
    assert_eq!(FsErrorKind::InvalidPath, directory_failure.error().kind());
    assert_eq!(FsOperation::PersistTemp, directory_failure.error().operation());
    assert_eq!(Some(&directory_source), directory_failure.error().path());
    assert_eq!(Some(&target), directory_failure.error().target());
    assert_eq!(Some(&target), directory_failure.error().failure_target());
    assert_eq!(Some("local-file"), directory_failure.error().provider());
    assert_eq!(Some(FsEffectState::Unchanged), directory_failure.error().effect_state());
    assert!(directory_failure.error().source().is_some());
    assert!(
        directory_failure
            .error()
            .source()
            .and_then(|cause| cause.source())
            .and_then(|cause| cause.downcast_ref::<LocalFileError>())
            .is_some()
    );
    directory
        .cleanup()
        .expect("failed directory publication remains cleanable");
}

#[test]
fn test_temp_file_persist_conflict_retains_resource_for_retry() {
    let root = tempfile::tempdir().expect("test root must be created");
    let id = FileSystemId::new("persist-recovery-root").expect("test identity must be valid");
    let file_system = LocalFileSystems::rooted_with_id(id, root.path(), LocalResourcePolicy::unbounded())
        .expect("rooted filesystem must be created");
    let target = Path::parse("/published.txt").expect("target path must be valid");

    file_system
        .write_all(&target, b"existing", WriteOptions::default())
        .expect("conflicting target must be created");
    let mut temporary = file_system
        .create_temp_file(TempFileOptions::default())
        .expect("temporary file must be created");
    let source = temporary.path().clone();
    assert_ne!(source, target);

    let failure = temporary
        .persist(&target, PersistOptions::default())
        .expect_err("persist must report the existing destination");
    assert_eq!(failure.state(), PersistFailureState::NotPublished);
    assert!(failure.error().to_string().contains("InstallDestination"));
    assert_eq!(failure.error().kind(), FsErrorKind::AlreadyExists);
    assert_eq!(Some(&source), failure.error().path());
    assert_eq!(Some(&target), failure.error().target());
    assert_eq!(Some("local-file"), failure.error().provider());
    assert_eq!(FsOperation::PersistTemp, failure.error().operation());
    assert_eq!(failure.error().effect_state(), Some(FsEffectState::Unchanged),);
    assert_eq!(
        Some(LocalFileErrorKind::AlreadyExists),
        failure
            .error()
            .source()
            .and_then(|source| source.downcast_ref::<LocalFileError>())
            .map(LocalFileError::kind),
    );
    assert_eq!(temporary.state(), TempResourceState::Owned);

    assert!(
        !(file_system
            .delete_file(&target, DeleteOptions::default())
            .expect("conflicting target must be removed"))
        .already_missing(),
        "conflicting target must be removed"
    );
    let outcome = temporary
        .persist(&target, PersistOptions::default())
        .expect("retained temporary file must be persistable after conflict removal");

    assert_eq!(outcome.target(), &target);

    let host = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem");
    let host_parent = host_path_to_logical(root.path()).expect("host parent");
    let host_target = Path::parse(&format!(
        "{}/host-published.txt",
        host_parent.as_str().trim_end_matches('/')
    ))
    .expect("host target");
    host.write_all(&host_target, b"existing", WriteOptions::default())
        .expect("host conflict target");
    let mut temporary = host
        .create_temp_file(TempFileOptions::default().with_parent(Some(host_parent)))
        .expect("host temporary file");
    let source = temporary.path().clone();
    assert_ne!(source, host_target);
    let failure = temporary
        .persist(&host_target, PersistOptions::default())
        .expect_err("host persist reports the existing destination");
    assert!(failure.error().to_string().contains("InstallDestination"));
    assert_eq!(PersistFailureState::NotPublished, failure.state());
    assert_eq!(Some(&source), failure.error().path());
    assert_eq!(Some(&host_target), failure.error().target());
    assert_eq!(Some("local-file"), failure.error().provider());
    assert_eq!(FsOperation::PersistTemp, failure.error().operation());
    assert_eq!(Some(FsEffectState::Unchanged), failure.error().effect_state());
    assert!(
        failure
            .error()
            .source()
            .and_then(|source| source.downcast_ref::<LocalFileError>())
            .is_some()
    );
    assert_eq!(temporary.state(), TempResourceState::Owned);
    std::fs::remove_file(root.path().join("host-published.txt")).expect("remove host conflict");
    assert_eq!(
        &host_target,
        temporary
            .persist(&host_target, PersistOptions::default())
            .expect("host retry")
            .target()
    );
}

/// A confirmed destination conflict retains the native temporary directory for
/// retry.
#[test]
fn test_temp_directory_persist_conflict_retains_resource_for_retry() {
    let root = tempfile::tempdir().expect("test root must be created");
    let id = FileSystemId::new("persist-directory-recovery-root").expect("test identity must be valid");
    let file_system = LocalFileSystems::rooted_with_id(id, root.path(), LocalResourcePolicy::unbounded())
        .expect("rooted filesystem must be created");
    let target = Path::parse("/published-directory").expect("target path must be valid");

    assert!(
        !(file_system
            .create_directory(&target, CreateDirectoryOptions::default())
            .expect("conflicting target directory must be created"))
        .already_existed(),
        "conflicting target directory must be created"
    );
    let mut temporary = file_system
        .create_temp_directory(TempDirectoryOptions::default())
        .expect("temporary directory must be created");
    let source = temporary.path().clone();
    assert_ne!(source, target);

    let failure = temporary
        .persist(&target, PersistOptions::default())
        .expect_err("persist must report the existing destination");
    assert_eq!(failure.state(), PersistFailureState::NotPublished);
    assert!(failure.error().to_string().contains("InstallDestination"));
    assert_eq!(failure.error().kind(), FsErrorKind::AlreadyExists);
    assert_eq!(Some(&source), failure.error().path());
    assert_eq!(Some(&target), failure.error().target());
    assert_eq!(Some("local-file"), failure.error().provider());
    assert_eq!(FsOperation::PersistTemp, failure.error().operation());
    assert_eq!(failure.error().effect_state(), Some(FsEffectState::Unchanged),);
    assert_eq!(
        Some(LocalFileErrorKind::AlreadyExists),
        failure
            .error()
            .source()
            .and_then(|source| source.downcast_ref::<LocalFileError>())
            .map(LocalFileError::kind),
    );
    assert_eq!(temporary.state(), TempResourceState::Owned);

    assert!(
        !(file_system
            .delete_directory(&target, DeleteOptions::default())
            .expect("conflicting target directory must be removed"))
        .already_missing(),
        "conflicting target directory must be removed"
    );
    let outcome = temporary
        .persist(&target, PersistOptions::default())
        .expect("retained temporary directory must be persistable after conflict removal");

    assert_eq!(outcome.target(), &target);

    let host = LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem");
    let host_parent = host_path_to_logical(root.path()).expect("host parent");
    let host_target = Path::parse(&format!(
        "{}/host-published-directory",
        host_parent.as_str().trim_end_matches('/')
    ))
    .expect("host target directory");
    assert!(
        !(host
            .create_directory(&host_target, CreateDirectoryOptions::default())
            .expect("host conflict directory"))
        .already_existed(),
        "host conflict directory"
    );
    let mut temporary = host
        .create_temp_directory(TempDirectoryOptions::default().with_parent(Some(host_parent)))
        .expect("host temporary directory");
    let source = temporary.path().clone();
    assert_ne!(source, host_target);
    let failure = temporary
        .persist(&host_target, PersistOptions::default())
        .expect_err("host persist reports the existing directory");
    assert!(failure.error().to_string().contains("InstallDestination"));
    assert_eq!(PersistFailureState::NotPublished, failure.state());
    assert_eq!(Some(&source), failure.error().path());
    assert_eq!(Some(&host_target), failure.error().target());
    assert_eq!(Some("local-file"), failure.error().provider());
    assert_eq!(FsOperation::PersistTemp, failure.error().operation());
    assert_eq!(Some(FsEffectState::Unchanged), failure.error().effect_state());
    assert!(
        failure
            .error()
            .source()
            .and_then(|source| source.downcast_ref::<LocalFileError>())
            .is_some()
    );
    assert_eq!(temporary.state(), TempResourceState::Owned);
    assert!(
        !(host
            .delete_directory(&host_target, DeleteOptions::default())
            .expect("remove host conflict directory"))
        .already_missing(),
        "remove host conflict directory"
    );
    assert_eq!(
        &host_target,
        temporary
            .persist(&host_target, PersistOptions::default())
            .expect("host retry")
            .target()
    );
}

/// A temporary directory replaces an empty destination when persistence allows
/// overwriting it.
#[test]
fn test_temp_directory_persist_overwrites_empty_destination() {
    let root = tempfile::tempdir().expect("test root must be created");
    let id = FileSystemId::new("persist-directory-overwrite-root").expect("test identity must be valid");
    let file_system = LocalFileSystems::rooted_with_id(id, root.path(), LocalResourcePolicy::unbounded())
        .expect("rooted filesystem must be created");
    let target = Path::parse("/published-directory").expect("target path must be valid");

    assert!(
        !(file_system
            .create_directory(&target, CreateDirectoryOptions::default())
            .expect("empty destination directory must be created"))
        .already_existed(),
        "empty destination directory must be created"
    );
    let mut temporary = file_system
        .create_temp_directory(TempDirectoryOptions::default())
        .expect("temporary directory must be created");

    let outcome = temporary
        .persist(&target, PersistOptions::default().with_overwrite(true))
        .expect("overwrite persistence must replace the empty destination");

    assert_eq!(outcome.target(), &target);
}

/// A temporary file replaces an existing file when persistence allows it, and
/// the published resource rejects every later lifecycle operation.
#[test]
fn test_temp_file_persist_overwrites_and_becomes_terminal() {
    let root = tempfile::tempdir().expect("test root must be created");
    let id = FileSystemId::new("persist-file-overwrite-root").expect("test identity must be valid");
    let file_system = LocalFileSystems::rooted_with_id(id, root.path(), LocalResourcePolicy::unbounded())
        .expect("rooted filesystem must be created");
    let target = Path::parse("/published.txt").expect("target path must be valid");

    file_system
        .write_all(&target, b"existing", WriteOptions::default())
        .expect("destination file must be created");
    let mut temporary = file_system
        .create_temp_file(TempFileOptions::default())
        .expect("temporary file must be created");
    std::fs::write(
        root.path().join(temporary.path().as_str().trim_start_matches('/')),
        b"published",
    )
    .expect("temporary file fixture must be written");
    let outcome = temporary
        .persist(&target, PersistOptions::default().with_overwrite(true))
        .expect("overwrite persistence must replace the destination file");

    assert_eq!(outcome.target(), &target);
    assert_eq!(temporary.state(), TempResourceState::Persisted);
    let failure = temporary
        .persist(&target, PersistOptions::default())
        .expect_err("published temporary file must reject persistence");
    assert_eq!(PersistFailureState::PublishedSourceReleased, failure.state(),);
    assert_eq!(FsErrorKind::InvalidState, failure.error().kind());
    assert_eq!(None, failure.error().effect_state());
    let keep_failure = temporary.keep().expect_err("published temporary file must reject keep");
    assert_eq!(PersistFailureState::PublishedSourceReleased, keep_failure.state(),);
    assert_eq!(FsErrorKind::InvalidState, keep_failure.error().kind());
    assert_eq!(None, keep_failure.error().effect_state());
    let cleanup_error = temporary
        .cleanup()
        .expect_err("published temporary file must reject cleanup");
    assert_eq!(FsErrorKind::InvalidState, cleanup_error.kind());
    assert_eq!(None, cleanup_error.effect_state());
    drop(temporary);
    assert_eq!(
        b"published",
        std::fs::read(root.path().join("published.txt"))
            .expect("dropping the terminal handle must preserve the target")
            .as_slice(),
    );
}

/// Persistence can create a missing destination parent without changing the
/// requested publication target.
#[test]
fn test_temp_file_persist_creates_missing_parent() {
    let root = tempfile::tempdir().expect("test root must be created");
    let file_system = LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded())
        .expect("rooted filesystem must be created");
    let target = Path::parse("/missing/parent/published.txt").expect("target path must be valid");
    let mut temporary = file_system
        .create_temp_file(TempFileOptions::default())
        .expect("temporary file must be created");
    std::fs::write(
        root.path().join(temporary.path().as_str().trim_start_matches('/')),
        b"payload",
    )
    .expect("temporary file fixture must be written");

    let outcome = temporary
        .persist(&target, PersistOptions::default().with_create_parent())
        .expect("persistence must create missing parents");

    assert_eq!(&target, outcome.target());
    assert_eq!(TempResourceState::Persisted, temporary.state());
    assert_eq!(
        b"payload",
        std::fs::read(root.path().join("missing/parent/published.txt"))
            .expect("published target must be readable")
            .as_slice(),
    );
}

/// An injected install failure reports indeterminate effects and does not let
/// handle destruction reclaim a pre-existing destination.
#[test]
fn test_temp_file_indeterminate_persist_preserves_existing_target_on_drop() {
    const TEST_NAME: &str = "test_temp_file_indeterminate_persist_preserves_existing_target_on_drop";
    run_in_test_fault_process(TEST_NAME, "persist-install-indeterminate", || {
        let root = tempfile::tempdir().expect("test root must be created");
        let parent = host_path_to_logical(root.path()).expect("host parent path must be valid");
        let target = host_path_to_logical(&root.path().join("existing.txt")).expect("host target path must be valid");
        let file_system =
            LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem must be created");
        std::fs::write(root.path().join("existing.txt"), b"existing")
            .expect("existing target fixture must not invoke the injected install path");
        let mut temporary = file_system
            .create_temp_file(TempFileOptions::default().with_parent(Some(parent)))
            .expect("temporary file must be created");

        let failure = temporary
            .persist(&target, PersistOptions::default())
            .expect_err("injected install failure must be reported");

        assert_eq!(PersistFailureState::Indeterminate, failure.state());
        assert_eq!(FsErrorKind::PermissionDenied, failure.error().kind());
        assert_eq!(Some(FsEffectState::Indeterminate), failure.error().effect_state(),);
        assert_eq!(TempResourceState::Indeterminate, temporary.state());
        drop(temporary);
        assert_eq!(
            b"existing",
            std::fs::read(root.path().join("existing.txt"))
                .expect("drop must preserve the existing target")
                .as_slice(),
        );
    });
}

/// Verifies the local provider preserves residual native sandbox cleanup state.
#[test]
fn test_temp_file_persist_reports_residual_cleanup_state() {
    run_in_test_fault_process(
        "test_temp_file_persist_reports_residual_cleanup_state",
        "temp-file-sandbox-remove",
        || {
            let root = tempfile::tempdir().expect("test root must be created");
            let id = FileSystemId::new("persist-cleanup-state-root").expect("test identity must be valid");
            let file_system = LocalFileSystems::rooted_with_id(id, root.path(), LocalResourcePolicy::unbounded())
                .expect("rooted filesystem must be created");
            let target = Path::parse("/published.txt").expect("target path must be valid");
            let mut temporary = file_system
                .create_temp_file(TempFileOptions::default())
                .expect("temporary file must be created");

            let outcome = temporary
                .persist(&target, PersistOptions::default())
                .expect("publication should succeed");

            assert_eq!(PersistCleanupState::ResidualTemporaryContainer, outcome.cleanup_state());
            assert!(file_system.stat(&target).is_ok());
        },
    );
}

/// A non-conflict installation failure leaves the publication result
/// indeterminate and blocks later lifecycle commands.
#[test]
fn test_temp_file_persist_install_failure_is_indeterminate() {
    let root = tempfile::tempdir().expect("test root must be created");
    let id = FileSystemId::new("persist-file-indeterminate-root").expect("test identity must be valid");
    let file_system = LocalFileSystems::rooted_with_id(id, root.path(), LocalResourcePolicy::unbounded())
        .expect("rooted filesystem must be created");
    let target = Path::parse("/directory-target").expect("target path must be valid");

    assert!(
        !(file_system
            .create_directory(&target, CreateDirectoryOptions::default())
            .expect("incompatible destination directory must be created"))
        .already_existed(),
        "incompatible destination directory must be created"
    );
    let mut temporary = file_system
        .create_temp_file(TempFileOptions::default())
        .expect("temporary file must be created");
    let failure = temporary
        .persist(&target, PersistOptions::default().with_overwrite(true))
        .expect_err("file persistence cannot replace a directory");

    #[cfg(not(windows))]
    {
        assert_eq!(failure.state(), PersistFailureState::NotPublished);
        assert_eq!(temporary.state(), TempResourceState::Owned);
        temporary
            .cleanup()
            .expect("known-unpublished temporary file should remain recoverable");
    }
    #[cfg(windows)]
    {
        // The native Windows rename failure does not certify publication state.
        assert_eq!(failure.state(), PersistFailureState::Indeterminate);
        assert_eq!(temporary.state(), TempResourceState::Indeterminate);
    }
    assert!(root.path().join("directory-target").is_dir());
}

/// Keeping a temporary directory preserves it and releases automatic cleanup.
#[test]
fn test_temp_directory_keep_preserves_directory() {
    let root = tempfile::tempdir().expect("test root must be created");
    let id = FileSystemId::new("temp-directory-keep-root").expect("test identity must be valid");
    let file_system = LocalFileSystems::rooted_with_id(id, root.path(), LocalResourcePolicy::unbounded())
        .expect("rooted filesystem must be created");
    let mut temporary = file_system
        .create_temp_directory(TempDirectoryOptions::default())
        .expect("temporary directory must be created");
    let path = temporary.path().clone();

    let outcome = temporary.keep().expect("temporary directory must be keepable");

    assert_eq!(temporary.state(), TempResourceState::Kept);
    assert_eq!(outcome.target(), temporary.path());
    assert_ne!(&path, temporary.path());
    file_system
        .stat(temporary.path())
        .expect("kept temporary directory must remain accessible");
}

/// Cleaning a temporary directory removes it and makes its session terminal.
#[test]
fn test_temp_directory_cleanup_removes_directory() {
    let root = tempfile::tempdir().expect("test root must be created");
    let id = FileSystemId::new("temp-directory-cleanup-root").expect("test identity must be valid");
    let file_system = LocalFileSystems::rooted_with_id(id, root.path(), LocalResourcePolicy::unbounded())
        .expect("rooted filesystem must be created");
    let mut temporary = file_system
        .create_temp_directory(TempDirectoryOptions::default())
        .expect("temporary directory must be created");
    let path = temporary.path().clone();

    temporary.cleanup().expect("temporary directory must be removable");

    assert_eq!(temporary.state(), TempResourceState::Cleaned);
    let error = file_system
        .stat(&path)
        .expect_err("cleaned temporary directory must be absent");
    assert_eq!(error.kind(), FsErrorKind::NotFound);
}

/// A replacement at the original path is rejected instead of being removed by
/// a cleanup retry.
#[test]
fn test_temp_directory_cleanup_failure_rejects_replacement_path() {
    let root = tempfile::tempdir().expect("test root must be created");
    let id = FileSystemId::new("temp-directory-cleanup-retry-root").expect("test identity must be valid");
    let file_system = LocalFileSystems::rooted_with_id(id, root.path(), LocalResourcePolicy::unbounded())
        .expect("rooted filesystem must be created");
    let mut temporary = file_system
        .create_temp_directory(TempDirectoryOptions::default())
        .expect("temporary directory must be created");
    let path = temporary.path().clone();

    assert!(
        !(file_system
            .delete_directory(&path, DeleteOptions::default())
            .expect("temporary directory fixture must be removed"))
        .already_missing(),
        "temporary directory fixture must be removed"
    );
    let error = temporary
        .cleanup()
        .expect_err("missing temporary directory must make cleanup fail");
    assert_cleanup_source_uncertainty(&error, true);
    assert_eq!(temporary.state(), TempResourceState::Indeterminate);

    std::fs::write(root.path().join(path.as_str().trim_start_matches('/')), b"replacement")
        .expect("replacement fixture must be restored");
    let error = temporary
        .cleanup()
        .expect_err("replacement directory must fail identity validation");
    assert_eq!(error.kind(), FsErrorKind::InvalidState);
    assert_eq!(temporary.state(), TempResourceState::Indeterminate);
    file_system.stat(&path).expect("replacement entry must remain");
}

/// A missing native temporary file is reported through the file-specific
/// cleanup mapping and permanently loses source authority.
#[test]
fn test_temp_file_cleanup_failure_preserves_source_uncertainty() {
    let root = tempfile::tempdir().expect("test root must be created");
    let id = FileSystemId::new("temp-file-cleanup-retry-root").expect("test identity must be valid");
    let file_system = LocalFileSystems::rooted_with_id(id, root.path(), LocalResourcePolicy::unbounded())
        .expect("rooted filesystem must be created");
    let mut temporary = file_system
        .create_temp_file(TempFileOptions::default())
        .expect("temporary file must be created");
    let path = temporary.path().clone();

    assert!(
        !(file_system
            .delete_file(&path, DeleteOptions::default())
            .expect("temporary file fixture must be removed"))
        .already_missing(),
        "temporary file fixture must be removed"
    );
    let error = temporary
        .cleanup()
        .expect_err("missing temporary file must make cleanup fail");

    assert_cleanup_source_uncertainty(&error, true);
    assert_eq!(temporary.state(), TempResourceState::Indeterminate);
}

/// Keeping a temporary file preserves it and makes later lifecycle commands
/// invalid.
#[test]
fn test_temp_file_keep_releases_cleanup_ownership() {
    let root = tempfile::tempdir().expect("test root must be created");
    let id = FileSystemId::new("temp-file-keep-root").expect("test identity must be valid");
    let file_system = LocalFileSystems::rooted_with_id(id, root.path(), LocalResourcePolicy::unbounded())
        .expect("rooted filesystem must be created");
    let mut temporary = file_system
        .create_temp_file(TempFileOptions::default())
        .expect("temporary file must be created");
    let path = temporary.path().clone();

    let outcome = temporary.keep().expect("temporary file must be keepable");
    assert_eq!(temporary.state(), TempResourceState::Kept);
    assert_eq!(outcome.target(), temporary.path());
    assert_ne!(&path, temporary.path());
    file_system
        .stat(temporary.path())
        .expect("kept temporary file must remain accessible");
    let error = temporary
        .cleanup()
        .expect_err("kept temporary file must reject cleanup");
    assert_eq!(error.kind(), FsErrorKind::InvalidState);
}

/// A cleaned temporary file rejects a later persistence request without
/// publishing any target.
#[test]
fn test_temp_file_cleanup_makes_persist_terminal() {
    let root = tempfile::tempdir().expect("test root must be created");
    let id = FileSystemId::new("temp-file-cleanup-root").expect("test identity must be valid");
    let file_system = LocalFileSystems::rooted_with_id(id, root.path(), LocalResourcePolicy::unbounded())
        .expect("rooted filesystem must be created");
    let mut temporary = file_system
        .create_temp_file(TempFileOptions::default())
        .expect("temporary file must be created");
    temporary.cleanup().expect("temporary file must be removable");

    let failure = temporary
        .persist(
            &Path::parse("/terminal.txt").expect("target path must be valid"),
            PersistOptions::default(),
        )
        .expect_err("cleaned temporary file must reject persistence");
    assert_eq!(failure.state(), PersistFailureState::NotPublishedSourceReleased);
    assert_eq!(FsErrorKind::InvalidState, failure.error().kind());
    assert_eq!(None, failure.error().effect_state());
    assert_eq!(temporary.state(), TempResourceState::Cleaned);
    let cleanup_error = temporary
        .cleanup()
        .expect_err("cleaned temporary file must reject another cleanup");
    assert_eq!(FsErrorKind::InvalidState, cleanup_error.kind());
    assert_eq!(None, cleanup_error.effect_state());
}

/// A kept temporary directory rejects a later keep request.
#[test]
fn test_temp_directory_keep_makes_lifecycle_terminal() {
    let root = tempfile::tempdir().expect("test root must be created");
    let id = FileSystemId::new("temp-directory-terminal-root").expect("test identity must be valid");
    let file_system = LocalFileSystems::rooted_with_id(id, root.path(), LocalResourcePolicy::unbounded())
        .expect("rooted filesystem must be created");
    let mut temporary = file_system
        .create_temp_directory(TempDirectoryOptions::default())
        .expect("temporary directory must be created");
    temporary.keep().expect("temporary directory must be keepable");

    let error = temporary
        .keep()
        .expect_err("kept temporary directory must reject another keep");
    assert_eq!(error.error().kind(), FsErrorKind::InvalidState);
}

/// Host temporary resources translate persisted and cleaned paths back into
/// the absolute host namespace.
#[cfg(unix)]
#[test]
fn test_host_temp_resources_persist_and_cleanup() {
    let root = tempfile::tempdir().expect("test root must be created");
    let parent = Path::parse(root.path().to_str().expect("test root path must be valid UTF-8"))
        .expect("host parent path must be valid");
    let file_system =
        LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem must be created");
    let target = Path::parse(
        root.path()
            .join("published.txt")
            .to_str()
            .expect("target path must be valid UTF-8"),
    )
    .expect("host target path must be valid");
    let mut file = file_system
        .create_temp_file(
            TempFileOptions::default()
                .with_parent(Some(parent.clone()))
                .with_prefix("host-file-".to_owned())
                .with_suffix(".tmp".to_owned()),
        )
        .expect("host temporary file must be created");
    let outcome = file
        .persist(&target, PersistOptions::default())
        .expect("host temporary file must persist");
    assert_eq!(outcome.target(), &target);

    let mut directory = file_system
        .create_temp_directory(
            TempDirectoryOptions::default()
                .with_parent(Some(parent))
                .with_prefix("host-directory-".to_owned())
                .with_suffix(".tmp".to_owned()),
        )
        .expect("host temporary directory must be created");
    let directory_path = directory.path().clone();
    directory.cleanup().expect("host temporary directory must clean up");
    let error = file_system
        .stat(&directory_path)
        .expect_err("cleaned host temporary directory must be absent");
    assert_eq!(error.kind(), FsErrorKind::NotFound);
}

/// Replacing a host file cannot restore publication or cleanup authority.
#[test]
fn test_host_temp_file_replacement_preserves_source_uncertainty() {
    for keep in [false, true] {
        verify_file_replacement(false, keep, false, false);
    }
}

/// Replacing a rooted file cannot restore publication or cleanup authority.
#[test]
fn test_rooted_temp_file_replacement_preserves_source_uncertainty() {
    for keep in [false, true] {
        verify_file_replacement(true, keep, false, false);
    }
}

/// Replacing a host directory cannot restore publication or cleanup authority.
#[test]
fn test_host_temp_directory_replacement_preserves_source_uncertainty() {
    for keep in [false, true] {
        verify_directory_replacement(false, keep, false, false);
    }
}

/// Replacing a rooted directory cannot restore publication or cleanup
/// authority.
#[test]
fn test_rooted_temp_directory_replacement_preserves_source_uncertainty() {
    for keep in [false, true] {
        verify_directory_replacement(true, keep, false, false);
    }
}

/// Exercises replacement through the public file facade with an independently
/// retained original inode, then checks rejected retries and cleanup before
/// Drop.
fn verify_file_replacement(rooted: bool, keep: bool, cleanup_first: bool, missing: bool) {
    let root = tempfile::tempdir().expect("replacement test root");
    let (filesystem, parent) = replacement_filesystem(root.path(), rooted);
    let target = parent.child(&PathComponent::parse("published").expect("target component"));
    let mut temporary = filesystem
        .create_temp_file(TempFileOptions::default().with_parent(Some(parent.clone())))
        .expect("temporary file");
    let native_source = root.path().join(
        temporary
            .path()
            .as_str()
            .strip_prefix(parent.as_str())
            .expect("temporary parent")
            .trim_start_matches('/'),
    );
    std::fs::write(&native_source, b"original").expect("original file content");
    std::fs::rename(&native_source, root.path().join("retained-original")).expect("retain original inode");
    if !missing {
        std::fs::write(&native_source, b"replacement").expect("replacement file");
    }
    if cleanup_first {
        let error = temporary.cleanup().expect_err("identity loss rejects cleanup");
        assert_cleanup_source_uncertainty(&error, missing);
        assert_eq!(TempResourceState::Indeterminate, temporary.state());
        if missing {
            std::fs::write(&native_source, b"replacement").expect("replacement after missing source");
        }
    }

    let failure = if keep {
        temporary.keep()
    } else {
        temporary.persist(&target, PersistOptions::default())
    }
    .expect_err("replacement must reject publication");
    assert_eq!(TempResourceState::Indeterminate, temporary.state());
    assert_eq!(
        if cleanup_first {
            None
        } else {
            Some(FsEffectState::Unchanged)
        },
        failure.error().effect_state(),
    );
    assert_eq!(PersistFailureState::NotPublishedSourceIndeterminate, failure.state());
    let source_failure = failure.state();
    assert!(!root.path().join("published").exists());
    let invalid_target = Path::parse("/").expect("root target");
    let retry = temporary
        .persist(&invalid_target, PersistOptions::default())
        .expect_err("invalid retry");
    assert_eq!(source_failure, retry.state());
    assert_eq!(FsErrorKind::InvalidState, retry.error().kind());
    assert_eq!(source_failure, temporary.keep().expect_err("keep retry").state());
    let cleanup_error = temporary.cleanup().expect_err("uncertain source cannot be cleaned");
    assert_eq!(FsErrorKind::InvalidState, cleanup_error.kind());
    assert_eq!(FsOperation::CleanupTemp, cleanup_error.operation());
    assert_eq!(None, cleanup_error.effect_state());
    assert_eq!(TempResourceState::Indeterminate, temporary.state());
    assert_eq!(
        source_failure,
        temporary
            .persist(&target, PersistOptions::default())
            .expect_err("retry after cleanup")
            .state()
    );
    drop(temporary);
    assert_eq!(
        b"replacement",
        std::fs::read(&native_source)
            .expect("replacement survives Drop")
            .as_slice()
    );
    assert_eq!(
        b"original",
        std::fs::read(root.path().join("retained-original"))
            .expect("original survives Drop")
            .as_slice()
    );
    assert!(!root.path().join("published").exists());
}

/// Exercises the same ownership boundary for a directory, including its child
/// content, through the public facade and both publication entry points.
fn verify_directory_replacement(rooted: bool, keep: bool, cleanup_first: bool, missing: bool) {
    let root = tempfile::tempdir().expect("replacement test root");
    let (filesystem, parent) = replacement_filesystem(root.path(), rooted);
    let target = parent.child(&PathComponent::parse("published").expect("target component"));
    let mut temporary = filesystem
        .create_temp_directory(TempDirectoryOptions::default().with_parent(Some(parent.clone())))
        .expect("temporary directory");
    let native_source = root.path().join(
        temporary
            .path()
            .as_str()
            .strip_prefix(parent.as_str())
            .expect("temporary parent")
            .trim_start_matches('/'),
    );
    std::fs::write(native_source.join("content"), b"original").expect("original directory content");
    std::fs::rename(&native_source, root.path().join("retained-original")).expect("retain original inode");
    if !missing {
        std::fs::create_dir(&native_source).expect("replacement directory");
        std::fs::write(native_source.join("content"), b"replacement").expect("replacement directory content");
    }
    if cleanup_first {
        let error = temporary.cleanup().expect_err("identity loss rejects cleanup");
        assert_cleanup_source_uncertainty(&error, missing);
        assert_eq!(TempResourceState::Indeterminate, temporary.state());
        if missing {
            std::fs::create_dir(&native_source).expect("replacement after missing directory");
            std::fs::write(native_source.join("content"), b"replacement").expect("replacement directory content");
        }
    }

    let failure = if keep {
        temporary.keep()
    } else {
        temporary.persist(&target, PersistOptions::default())
    }
    .expect_err("replacement must reject publication");
    assert_eq!(TempResourceState::Indeterminate, temporary.state());
    assert_eq!(
        if cleanup_first {
            None
        } else {
            Some(FsEffectState::Unchanged)
        },
        failure.error().effect_state(),
    );
    assert_eq!(PersistFailureState::NotPublishedSourceIndeterminate, failure.state());
    let source_failure = failure.state();
    assert!(!root.path().join("published").exists());
    let invalid_target = Path::parse("/").expect("root target");
    let retry = temporary
        .persist(&invalid_target, PersistOptions::default())
        .expect_err("invalid retry");
    assert_eq!(source_failure, retry.state());
    assert_eq!(FsErrorKind::InvalidState, retry.error().kind());
    assert_eq!(source_failure, temporary.keep().expect_err("keep retry").state());
    let cleanup_error = temporary.cleanup().expect_err("uncertain source cannot be cleaned");
    assert_eq!(FsErrorKind::InvalidState, cleanup_error.kind());
    assert_eq!(FsOperation::CleanupTemp, cleanup_error.operation());
    assert_eq!(None, cleanup_error.effect_state());
    assert_eq!(TempResourceState::Indeterminate, temporary.state());
    assert_eq!(
        source_failure,
        temporary
            .persist(&target, PersistOptions::default())
            .expect_err("retry after cleanup")
            .state()
    );
    drop(temporary);
    assert_eq!(
        b"replacement",
        std::fs::read(native_source.join("content"))
            .expect("replacement survives Drop")
            .as_slice()
    );
    assert_eq!(
        b"original",
        std::fs::read(root.path().join("retained-original/content"))
            .expect("original survives Drop")
            .as_slice()
    );
    assert!(!root.path().join("published").exists());
}

/// Builds a facade and its logical scratch parent for the selected authority.
fn replacement_filesystem(root: &NativePath, rooted: bool) -> (FileSystem, Path) {
    if rooted {
        (
            LocalFileSystems::rooted(root, LocalResourcePolicy::unbounded()).expect("rooted filesystem"),
            Path::parse("/").expect("rooted parent"),
        )
    } else {
        (
            LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem"),
            host_path_to_logical(root).expect("host parent"),
        )
    }
}

/// First cleanup detects a missing or replaced host file before any
/// publication.
#[test]
fn test_host_temp_file_cleanup_first_preserves_source_uncertainty() {
    for missing in [false, true] {
        verify_file_replacement(false, false, true, missing);
    }
}

/// First cleanup detects a missing or replaced rooted file before publication.
#[test]
fn test_rooted_temp_file_cleanup_first_preserves_source_uncertainty() {
    for missing in [false, true] {
        verify_file_replacement(true, false, true, missing);
    }
}

/// First cleanup detects a missing or replaced host directory before
/// publication.
#[test]
fn test_host_temp_directory_cleanup_first_preserves_source_uncertainty() {
    for missing in [false, true] {
        verify_directory_replacement(false, false, true, missing);
    }
}

/// First cleanup detects a missing or replaced rooted directory before
/// publication.
#[test]
fn test_rooted_temp_directory_cleanup_first_preserves_source_uncertainty() {
    for missing in [false, true] {
        verify_directory_replacement(true, false, true, missing);
    }
}

/// Verifies source uncertainty without claiming a cleanup mutation and retains
/// the original native failure and its diagnostic path for either identity
/// loss.
fn assert_cleanup_source_uncertainty(error: &FsError, missing: bool) {
    assert_eq!(FsErrorKind::Indeterminate, error.kind());
    assert_eq!(Some(FsEffectState::Unchanged), error.effect_state());
    assert_eq!(FsOperation::CleanupTemp, error.operation());
    assert!(error.provider().is_some());
    assert!(error.path().is_some());
    let native = error
        .source()
        .and_then(|source| source.downcast_ref::<LocalFileError>())
        .expect("native cleanup cause");
    assert_eq!(
        if missing {
            LocalFileErrorKind::NotFound
        } else {
            LocalFileErrorKind::InvalidPath
        },
        native.kind()
    );
    assert!(native.path().is_some());
}

#[test]
fn test_persist_metadata_policies_preserve_source_fields() {
    let policies = [
        MetadataPreservePolicy::None,
        MetadataPreservePolicy::Portable,
        MetadataPreservePolicy::UserMetadata,
        MetadataPreservePolicy::ProviderNative,
        MetadataPreservePolicy::All,
    ];
    for rooted_scope in [false, true] {
        for policy in policies {
            verify_file_persist_metadata(rooted_scope, policy);
            verify_directory_persist_metadata(rooted_scope, policy);
        }
    }
}

fn verify_file_persist_metadata(rooted_scope: bool, policy: MetadataPreservePolicy) {
    let root = tempfile::tempdir().expect("persist metadata fixture");
    let filesystem = metadata_test_filesystem(root.path(), rooted_scope);
    let parent = metadata_test_parent(root.path(), rooted_scope);
    let target = Path::parse(&format!("{}/meta-file", parent.as_str().trim_end_matches('/'))).expect("target path");
    let mut resource = filesystem
        .create_temp_file(TempFileOptions::default().with_parent(Some(parent)))
        .expect("create temporary file");
    let source_path = resource.path().clone();
    let source_native = metadata_test_native_path(root.path(), &source_path, rooted_scope);
    std::fs::write(&source_native, b"persist metadata").expect("seed file payload");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&source_native, std::fs::Permissions::from_mode(0o640)).expect("set source mode");
    }
    #[cfg(windows)]
    {
        let mut permissions = std::fs::metadata(&source_native)
            .expect("read source permissions")
            .permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&source_native, permissions).expect("set source readonly flag");
    }
    let outcome = resource
        .persist(&target, PersistOptions::default().with_preserve_metadata(policy))
        .expect("persist file under metadata policy");
    assert_eq!(&target, outcome.target());
    assert!(!filesystem.exists(&source_path).expect("check source removal"));
    let target_native = metadata_test_native_path(root.path(), &target, rooted_scope);
    assert_eq!(
        b"persist metadata".as_slice(),
        std::fs::read(&target_native).expect("read payload")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            0o640,
            std::fs::metadata(&target_native)
                .expect("read target mode")
                .permissions()
                .mode()
                & 0o777
        );
    }
    #[cfg(windows)]
    {
        assert!(
            std::fs::metadata(&target_native)
                .expect("read target permissions")
                .permissions()
                .readonly()
        );
    }
}

fn verify_directory_persist_metadata(rooted_scope: bool, policy: MetadataPreservePolicy) {
    let root = tempfile::tempdir().expect("persist metadata fixture");
    let filesystem = metadata_test_filesystem(root.path(), rooted_scope);
    let parent = metadata_test_parent(root.path(), rooted_scope);
    let target =
        Path::parse(&format!("{}/meta-directory", parent.as_str().trim_end_matches('/'))).expect("target path");
    let mut resource = filesystem
        .create_temp_directory(TempDirectoryOptions::default().with_parent(Some(parent)))
        .expect("create temporary directory");
    let source_path = resource.path().clone();
    let source_native = metadata_test_native_path(root.path(), &source_path, rooted_scope);
    let child = source_native.join("payload");
    std::fs::write(&child, b"persist metadata").expect("seed directory payload");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&source_native, std::fs::Permissions::from_mode(0o750)).expect("set source mode");
    }
    #[cfg(windows)]
    {
        let mut permissions = std::fs::metadata(&child).expect("read child permissions").permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&child, permissions).expect("set child readonly flag");
    }
    let outcome = resource
        .persist(&target, PersistOptions::default().with_preserve_metadata(policy))
        .expect("persist directory under metadata policy");
    assert_eq!(&target, outcome.target());
    assert!(!filesystem.exists(&source_path).expect("check source removal"));
    let target_native = metadata_test_native_path(root.path(), &target, rooted_scope);
    assert_eq!(
        b"persist metadata".as_slice(),
        std::fs::read(target_native.join("payload")).expect("read payload")
    );
    #[cfg(windows)]
    assert!(
        std::fs::metadata(target_native.join("payload"))
            .expect("read published child permissions")
            .permissions()
            .readonly()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            0o750,
            std::fs::metadata(&target_native)
                .expect("read target mode")
                .permissions()
                .mode()
                & 0o777
        );
    }
}

fn metadata_test_filesystem(root: &NativePath, rooted_scope: bool) -> FileSystem {
    if rooted_scope {
        LocalFileSystems::rooted(root, LocalResourcePolicy::unbounded()).expect("rooted filesystem")
    } else {
        LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem")
    }
}

fn metadata_test_parent(root: &NativePath, rooted_scope: bool) -> Path {
    if rooted_scope {
        Path::parse("/").expect("root parent")
    } else {
        host_path_to_logical(root).expect("host fixture parent")
    }
}

fn metadata_test_native_path(root: &NativePath, logical: &Path, rooted_scope: bool) -> std::path::PathBuf {
    if rooted_scope {
        root.join(logical.as_str().trim_start_matches('/'))
    } else {
        let logical_root = host_path_to_logical(root).expect("host fixture parent");
        let suffix = logical
            .as_str()
            .strip_prefix(logical_root.as_str())
            .expect("host logical path must be under fixture root");
        let relative = suffix
            .strip_prefix('/')
            .expect("host logical path must be below fixture root");
        root.join(relative)
    }
}

#[test]
fn test_persist_metadata_overwrite_uses_source_attributes() {
    {
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        for rooted_scope in [false, true] {
            let root = tempfile::tempdir().expect("persist overwrite fixture");
            let filesystem = if rooted_scope {
                LocalFileSystems::rooted(root.path(), LocalResourcePolicy::unbounded()).expect("rooted filesystem")
            } else {
                LocalFileSystems::host(LocalResourcePolicy::unbounded()).expect("host filesystem")
            };
            let parent = if rooted_scope {
                Path::parse("/").expect("root parent")
            } else {
                host_path_to_logical(root.path()).expect("host fixture parent")
            };
            let target =
                Path::parse(&format!("{}/overwrite-meta", parent.as_str().trim_end_matches('/'))).expect("target path");
            filesystem
                .write_all(&target, b"old", WriteOptions::default())
                .expect("seed old target");
            let target_native = metadata_test_native_path(root.path(), &target, rooted_scope);
            #[cfg(unix)]
            std::fs::set_permissions(&target_native, std::fs::Permissions::from_mode(0o600)).expect("set target mode");
            #[cfg(windows)]
            {
                let mut permissions = std::fs::metadata(&target_native)
                    .expect("read target permissions")
                    .permissions();
                permissions.set_readonly(false);
                std::fs::set_permissions(&target_native, permissions).expect("set target readonly flag");
            }
            let mut resource = filesystem
                .create_temp_file(TempFileOptions::default().with_parent(Some(parent.clone())))
                .expect("create temporary file");
            let source_native = metadata_test_native_path(root.path(), resource.path(), rooted_scope);
            std::fs::write(&source_native, b"new").expect("seed source");
            #[cfg(unix)]
            std::fs::set_permissions(&source_native, std::fs::Permissions::from_mode(0o640)).expect("set source mode");
            #[cfg(windows)]
            {
                let mut permissions = std::fs::metadata(&source_native)
                    .expect("read source permissions")
                    .permissions();
                permissions.set_readonly(true);
                std::fs::set_permissions(&source_native, permissions).expect("set source readonly flag");
            }
            resource
                .persist(
                    &target,
                    PersistOptions::default()
                        .with_overwrite(true)
                        .with_preserve_metadata(MetadataPreservePolicy::Portable),
                )
                .expect("overwrite with portable metadata policy");
            assert_eq!(
                b"new".as_slice(),
                std::fs::read(&target_native).expect("read replacement")
            );
            #[cfg(unix)]
            assert_eq!(
                0o640,
                std::fs::metadata(&target_native)
                    .expect("read target mode")
                    .permissions()
                    .mode()
                    & 0o777
            );
            #[cfg(windows)]
            assert!(
                std::fs::metadata(&target_native)
                    .expect("read target permissions")
                    .permissions()
                    .readonly()
            );
        }
    }
}
