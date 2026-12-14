# qubit-fs-local User Guide

[中文](user_guide.zh_CN.md) · [README](../README.md) · [API documentation](https://docs.rs/qubit-fs-local)

## Purpose and Audience

This guide is for Rust applications using `qubit-fs` that need a synchronous
filesystem backed by the local host. It covers the current `qubit-fs-local`
0.12.0 release: direct host/rooted facades and the optional registry provider
(package version `0.12.0`). This release integrates `qubit-fs` 0.4 and
`qubit-local-files` 0.6.0.

## Conceptual Model

`LocalFileSystems` is a factory for a concrete `FileSystem` facade.

```text
application logical Path
        │
        ├─ host() ──────────────► process host namespace
        └─ rooted*_with_id() ───► one retained native root
```

Host accepts absolute, hierarchical `qubit_fs::Path` values. Rooted accepts
absolute and relative logical paths; relative paths resolve from its virtual
working directory, initially `/`. It keeps a native root and uses logical paths
below it. `rooted` creates a
process-local ID; `rooted_with_id` uses the supplied `FileSystemId`.

With the `registry` feature, `LocalFileSystemProvider` is a provider factory
for supported `file:` configurations. A successful registry resolution exposes
the configured filesystem, provider-decoded logical path, and a canonical URI.

## Scenario

An application stores generated reports beneath a stable native root such as
`/srv/app-data` and must not treat that native root as an application path on
every operation. The success condition is that `/reports/summary.csv` is
addressed as a logical path through one rooted facade. The runnable example
uses a temporary project-local root so it does not require elevated access.

## Installation and Minimal Configuration

```bash
cargo add qubit-fs@0.4 qubit-fs-local@0.12
```

For registry use, enable the feature and add the registry crate in the
application:

```bash
cargo add qubit-fs-registry@0.8
cargo add qubit-fs-local@0.12 --features registry
```

These commands describe the candidate version constraints. A crates.io install
requires publication of compatible `qubit-fs` 0.4, `qubit-local-files` 0.6,
and `qubit-fs-registry` 0.8 releases; the current validation uses the
registered candidate path graph. Runnable guide examples use `tempfile` for
exclusive fixture ownership; add it as a dev dependency with
`cargo add --dev tempfile@3.27` (or as a regular dependency for a binary).
Clients on `qubit-fs-local` 0.11 must migrate
the core and adapter together because public core types cross that dependency
boundary. Clients enabling registry support must align the registry crate too.

## Core Workflow

<!-- fs-local-example: direct -->
```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
use std::time::Duration;

use qubit_fs::Path as LogicalPath;
use qubit_fs::metadata::FileSystemId;
use qubit_fs_local::{
    LocalCopyResourceLimits, LocalDeleteResourceLimits, LocalFileSystems,
    LocalListResourceLimits, LocalResourcePolicy,
};

let root = tempfile::tempdir()?;
std::fs::create_dir_all(root.path().join("reports"))?;
std::fs::write(root.path().join("reports/summary.csv"), b"name,total\nsample,1\n")?;
let policy = LocalResourcePolicy::bounded(
    LocalListResourceLimits::new(32, 10_000, 4 * 1024 * 1024, 32, Duration::from_secs(30))?,
    LocalCopyResourceLimits::new(32, 10_000, 64 * 1024 * 1024, 32, Duration::from_secs(30))?,
    LocalDeleteResourceLimits::new(32, 10_000, 4 * 1024 * 1024, Duration::from_secs(30)),
);
let fs = LocalFileSystems::rooted_with_id(
    FileSystemId::new("app-data")?,
    root.path(),
    policy,
)?;
let report = LogicalPath::parse("/reports/summary.csv")?;
let metadata = fs.stat(&report)?;
assert_eq!(metadata.len(), Some(b"name,total\nsample,1\n".len() as u64));
println!("{metadata:?}");
drop(fs);
root.close()?;
    Ok(())
}
```

The printed metadata confirms that the logical report path resolves through the
retained local authority. From here, continue with the resource-ceiling choices
below, or use the registry workflow when the application receives `file:` URIs.

Every constructor requires `LocalResourcePolicy`; pass complete bounded list,
copy, and delete limits for ordinary recursive workflows. Use `unbounded()` only
after explicitly accepting unbounded recursive resource use. Choose `host(policy)`
only when the intended authority is the process host namespace. Use
`rooted_with_id` when the filesystem identity must be supplied by the
application; use `rooted` when a distinct process-local identity is sufficient.

## Provider resource ceilings

Native `LocalFileSystem` defaults are replaceable convenience Options. This
adapter treats `LocalResourcePolicy` as per-request ceilings: list/copy request
limits are intersected with provider limits, and omitting a request limit cannot
remove a provider limit. These are not aggregate quotas across concurrent requests.

The adapter constructs operation behavior from the complete request, then
applies native `tighten_resource_limits`. Provider ceilings cannot turn on
recursion, ignore a missing target, create parents, or change overwrite policy.
Writers select native `PreserveExisting` for staged replacement. On Unix this
protocol preserves owner, permissions, and supported extended metadata;
Windows Host uses native replacement merging, while Windows Rooted preserves
portable permissions. First creation publishes staging metadata and append
follows native write behavior. The portable API does not expose this native
policy switch. Temporary publication passes absolute namespace targets to
`persist_with`. Logical `qubit_fs::Path` normalization
remains the facade contract; native Host preservation of `link/..` does not
change logical path syntax or restore components already normalized by the
portable layer. Native dot traversal is available through `qubit-local-files`.

`LocalResourcePolicy::bounded(list, copy, delete)` sets independent ceilings for
the three ordinary recursive operation families. Deletion requests preserve
these ceilings while selecting recursion and missing-entry behavior. The requested
directory counts as one entry at depth zero; pending-path bytes measure encoded
native lengths, excluding allocator overhead. Deadlines are cooperative.
`with_delete_limits(None)` explicitly removes deletion ceilings at provider
construction time. No deletion limit is inferred from a listing or copy limit.

`LocalResourcePolicy::with_open_retry_timeout` sets the maximum duration spent
retrying Unix lease-conflicting opens for `open_reader`,
`open_random_access_reader`, and `open_writer`. It is a retry-duration budget,
not a retry interval or a general I/O timeout. `None` uses the native default
behavior, which performs only the initial attempt; a zero duration also permits
only the initial attempt. Positive durations permit retries only on Unix and
only for lease conflicts; other open errors are returned unchanged. This
setting does not limit the duration of later reads or writes.

`LocalResourcePolicy::with_temp_max_attempts` is separate: it limits the
number of attempts to generate a temporary name, not elapsed time or file-open
retries.

The three limit families count different work:

| Limit | Counted work | Applied by |
| --- | --- | --- |
| Provider list `max_entries` | Entries actually observed by the native walker, including ancestors and observed siblings | Native walker |
| Request list `max_entries` | Entries returned after prefix filtering | Facade |
| Copy/delete limits | Native traversal and payload work for that operation | Native operation |

### Copy skip outcomes

With `CopyConflictPolicy::Skip`, a complete skip has at least one skipped item
and no copied, published, byte, overwrite, or failed items. It can still create
destination parent directories; if that happens, no target item is published
and `unchanged()` is false. Only a confirmed unchanged full skip is exempt from
a requested atomicity guarantee. Every confirmed full skip is exempt from
requested durability and metadata guarantees because it publishes no target
item. The outcome reports its actual atomicity, durability, metadata, and
statistics. The local provider owns the copy request once it starts native copy;
failures retain native state and partial statistics and do not fall back to a
facade stream copy.

### Listing a subtree

When `ListOptions` uses a subtree prefix, the adapter keeps the requested
listing root and result filter, and also tells the native walker which
directories it may enter. The walker visits the path components leading to the
prefix and its descendants, while pruning unrelated directory descendants.
This reduces traversal work when a large tree contains a small requested
subtree. The matching prefix entry itself remains in the results.

Provider depth is still measured from the original listing root. The provider
entry budget counts entries the walker actually observes, including ancestors
and siblings it encounters while locating the prefix; pruned descendants do
not consume entries. Enumeration order still matters, so the budget can run out
before the walker reaches the requested prefix. A missing prefix returns an
empty listing. Errors from pruned descendants are no longer observable, while
an error on a sibling entry that the walker has already encountered can still
fail the listing. A cooperative deadline cannot interrupt an I/O call already
in progress.

This complete Host example lists a report subtree beneath an explicit logical
root. The selected prefix entry is included, iteration ends at normal EOF, and
a request limit that cannot return all selected entries reports an error.

<!-- fs-local-example: direct -->
```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
    use qubit_fs::directory::{ListFilter, ListOptions, ListScope};
    use qubit_fs::Path;
    use qubit_fs_local::{host_path_to_logical, LocalFileSystems, LocalResourcePolicy};

    let temp = tempfile::tempdir()?;
    let temp_path = temp.path();
    std::fs::create_dir_all(temp_path.join("reports/archive"))?;
    std::fs::write(temp_path.join("reports/summary.csv"), b"total\n1\n")?;
    std::fs::write(temp_path.join("outside.txt"), b"ignored")?;
    let filesystem = LocalFileSystems::host(LocalResourcePolicy::unbounded())?;
    let root = host_path_to_logical(temp_path)?;
    let prefix = Path::parse(&format!("{}/reports", root.as_str()))?;
    let report = Path::parse(&format!("{}/reports/summary.csv", root.as_str()))?;
    let outside = Path::parse(&format!("{}/outside.txt", root.as_str()))?;
    let mut listing = filesystem.list(
        &ListScope::Path(root.clone()),
        ListOptions::default()
            .with_recursive(true)
            .with_filter(Some(ListFilter::Subtree("reports".to_owned()))),
    )?;
    let mut paths = Vec::new();
    while let Some(entry) = listing.next_entry()? {
        paths.push(entry.path);
    }
    assert!(paths.contains(&prefix));
    assert!(paths.contains(&report));
    assert!(!paths.contains(&outside));

    let mut limited = filesystem.list(
        &ListScope::Path(root),
        ListOptions::default()
            .with_recursive(true)
            .with_filter(Some(ListFilter::Subtree("reports".to_owned())))
            .with_max_entries(Some(1)),
    )?;
    let _prefix = limited.next_entry()?.expect("subtree prefix is returned");
    assert!(limited.next_entry().is_err(), "entry budget exhaustion is an error");
    drop(limited);
    drop(listing);
    drop(filesystem);
    temp.close()?;
    Ok(())
}
```

Listing depth is a boundary, not a completeness check: the root is depth zero,
and reaching the effective depth ends normally with EOF. That EOF only covers
the selected depth; it does not prove that the full tree was scanned. The
effective depth is the stricter request/provider value. Omitting a request
depth does not remove the provider ceiling. `with_list_limits(None)` removes
all provider listing ceilings, not only depth. For a deeper scan, increase the
provider depth and retain the other listing budgets.

The following values are application scenario examples, not library defaults:

<!-- fs-local-example: direct -->
```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
use std::time::Duration;
use qubit_fs_local::{
    LocalCopyResourceLimits, LocalDeleteResourceLimits, LocalFileSystems,
    LocalListResourceLimits, LocalResourcePolicy,
};

let policy = LocalResourcePolicy::bounded(
    LocalListResourceLimits::new(
        32, 10_000, 4 * 1024 * 1024, 32, Duration::from_secs(30),
    )?,
    LocalCopyResourceLimits::new(
        32, 10_000, 64 * 1024 * 1024, 32, Duration::from_secs(30),
    )?,
    LocalDeleteResourceLimits::new(
        32, 10_000, 4 * 1024 * 1024, Duration::from_secs(30),
    ),
);
let file_system = LocalFileSystems::host(policy)?;
let _ = file_system;
    Ok(())
}
```

Logical path text limits are reported as `Unknown` because native component
limits do not account for percent expansion or non-UTF-8 names. Convert an
absolute native host path with `host_path_to_logical`; parse a path that is
already rooted logical text with `qubit_fs::Path::parse`. On Windows, an
ordinary absolute drive path such as `C:\data\file.txt` is supported;
UNC and verbatim-prefix paths return `InvalidPath`. `std::fs::canonicalize`
may return a verbatim path, so inspect its result before conversion.
Temporary-resource cleanup, Drop, and native publication cleanup have an
independent lifecycle scope and do not inherit ordinary deletion ceilings. Explicit
cleanup reports its own error; Drop is best effort. The local provider takes over every copy it
can express and does not decline into a facade fallback. Copy failures after
native work starts retain their state and partial statistics.

### Temporary-directory cleanup budgets

Temporary cleanup starts without a cleanup-specific ceiling (`None`, or
unbounded) unless construction supplies a cleanup control with limits. The
registry provider's control starts at `None`; its shared setting can be changed
at any time. Clones share one setting across all associated directories. New
temporary directories receive a snapshot of the current limits at creation.
Construction without a cleanup control supplies no control for later adapter
refreshes; `None` selects unbounded native cleanup. These limits are independent
of ordinary recursive delete budgets.

A normal temporary-directory session that still owns its successfully created
directory and has a cleanup control refreshes the shared control immediately
before `persist`, `keep`, explicit `cleanup`, and `Drop`. A refresh updates the
native directory's limit for that lifecycle attempt. A control update does not
interrupt an operation already using its native snapshot or change native
internal cleanup retries. Without a cleanup control, these adapter refreshes
do not occur.

The same refresh rule applies after a projection failure: while the cleanup-
only session still holds the native directory and bound control, explicit
`cleanup` and best-effort `Drop` refresh immediately before their native
attempts. Its `persist` and `keep` requests return `InvalidState` without a
refresh. If native directory creation fails and recovery retains an entry, the
retained-entry session follows native recovery using its acquired snapshot; it
has no bound adapter control and does not refresh the adapter budget. Explicit
cleanup reports its result; `Drop` remains best effort. Refreshing does not interrupt
an attempt already underway or change native internal retries.

For registry use, provider construction starts with unbounded temporary
cleanup, which can be adjusted through its shared control. Each provider
instance has a fixed authority mode, Host or Rooted, and all its resolutions
use that mode. Provider clones share the control; independently constructed
providers have isolated controls. Retain
`LocalFileSystemProvider::temp_cleanup_control()` to configure cleanup for its
associated resources, including those from later resolutions; provider clones
and control clones share the setting. For direct construction,
pass a control to `LocalFileSystems::host_with_temp_cleanup` or
`LocalFileSystems::rooted_with_id_and_temp_cleanup`; direct SPI users can call
`with_temp_cleanup_control` before building the filesystem. Control clones
share updates, while separately created controls isolate their directories.

<!-- fs-local-example: direct-cleanup -->
```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
use std::time::Duration;

use qubit_fs::metadata::FileSystemId;
use qubit_fs::temp::TempOptions;
use qubit_fs_local::{
    LocalFileSystems, LocalResourcePolicy, LocalTempCleanupControl,
    LocalTempCleanupResourceLimits,
};

let root = tempfile::tempdir()?;
let control = LocalTempCleanupControl::new(Some(
    LocalTempCleanupResourceLimits::new(8, 0, 4096, Duration::from_secs(5)),
));
let fs = LocalFileSystems::rooted_with_id_and_temp_cleanup(
    FileSystemId::new("cleanup-guide")?, root.path(), LocalResourcePolicy::standard(), control.clone(),
)?;
let mut directory = fs.create_temp_directory(TempOptions::default())?;
assert!(root.path().read_dir()?.next().is_some());
let cleanup_error = directory.cleanup().expect_err("zero-entry budget blocks cleanup");
assert_eq!(directory.state(), qubit_fs::temp::TempResourceState::CleanupRequired);
let _diagnostic = cleanup_error;
control.set_limits(Some(LocalTempCleanupResourceLimits::new(
    8, 100, 1 << 20, Duration::from_secs(30),
)));
directory.cleanup()?;
assert_eq!(root.path().read_dir()?.count(), 0);
drop(directory);
drop(fs);
root.close()?;
    Ok(())
}
```

This runnable test/example needs `tempfile` as a development dependency:
`cargo add --dev tempfile@3.27`. For a regular application binary, use
`cargo add tempfile@3.27` instead so the dependency is available outside test builds.

Keep the temporary handle and inspect the explicit cleanup error before
increasing the relevant budget and retrying that same handle. There is no
automatic widening. Native directory `Drop` cleanup is best effort and makes
at most one further attempt using the limits currently applied to that native
handle. Use explicit cleanup when the result matters; neither it nor `Drop`
provides guaranteed cleanup or one total budget across attempts. Changing a
budget cannot restore authority for a source whose ownership is indeterminate.
Use separate controls when independent tasks need isolated budgets.

The adapter preserves native deletion classification: deleting a directory through
`delete_file` reports `IsDirectory`, and deleting a regular file or final symbolic
link through `delete_directory` reports `NotDirectory` without removing it. If
recursive deletion has already removed entries, inspect the returned `FsError`
effect state before retrying. Its native `LocalFileError` source exposes
`cause_kind()` separately; an absent effect state means that no effect was proven.

### Standard budgets and explicit overrides

`LocalResourcePolicy::standard()` performs no I/O and selects these finite
per-operation ceilings. It is an explicit constructor, not a `Default` implementation.

| Operation | Depth | Entries | Byte budget | Open directories | Deadline |
| --- | --- | --- | --- | --- | --- |
| list | 64 | 100,000 | 16 MiB path/name text | 32 | 30 seconds |
| copy | 64 | 100,000 | 1 GiB payload | 32 | 30 seconds |
| delete | 64 | 100,000 | 16 MiB pending path text | not separately configured | 30 seconds |

Host accepts absolute logical paths. Rooted accepts absolute and relative logical paths; relative
paths resolve from its virtual working directory, initially `/`. Registry `file:` URIs must be
absolute. Temporary-resource paths returned by the facade are absolute logical paths.

The reopen setting applies only to recursive directory listing walkers. Copy uses an
independently configured open-directory handle budget: `LocalResourcePolicy::standard()`
sets it to 32, custom copy limits may select another positive value, and
`with_copy_limits(None)` or `LocalResourcePolicy::unbounded()` removes the provider
ceiling for this resource. Changing listing reopen behavior does not change the copy budget.

Use `with_list_limits(Some(...))`, `with_copy_limits(Some(...))`, or
`with_delete_limits(Some(...))` to replace one domain. Passing `None` explicitly
removes that domain's ceiling. Other domains remain unchanged. Deadlines are
cooperative, not interruption of blocked native calls; budgets are not process
RSS limits or aggregate concurrent-request quotas. Temporary-resource lifecycle
cleanup remains separate from ordinary deletion budgets.

Opening writer or temporary sessions follows the `qubit-fs` 0.4 `OpenFailure` contract.
If temporary creation fails after native work began and cleanup also fails,
the open failure can retain a recovery session. Keep it and inspect its
explicit cleanup error before retrying cleanup. Preserve its recovery session;
see the
[core recovery guide](https://github.com/qubit-ltd/rs-fs/blob/main/doc/user_guide.md).

## Advanced Usage

For an application that links this crate, the `registry` feature submits a
host provider with `LocalResourcePolicy::standard()` to the synchronous
filesystem inventory. A Cargo dependency declaration alone does not ensure
the provider crate is linked into the final binary:

<!-- fs-local-example: registry -->
```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
use qubit_fs_local as _;
use qubit_fs_registry::FileSystemRegistry;

let registry = FileSystemRegistry::from_inventory()?;
assert!(registry.provider_ids().iter().any(|id| id.as_str() == "local-file"));
    Ok(())
}
```

Rooted providers retain an opened native authority and must be constructed
and registered explicitly with the application's root and policy.

Register a local provider to resolve a validated `file:` URI at application
assembly time:

<!-- fs-local-example: registry -->
```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
use qubit_fs::metadata::FileSystemId;
use qubit_fs::path::ConnectionUri;
use qubit_fs_local::{LocalFileSystemProvider, LocalResourcePolicy};
use qubit_fs_registry::{FileSystemConfig, FileSystemRegistry};

let root = tempfile::tempdir()?;
std::fs::create_dir_all(root.path().join("reports"))?;
let payload = b"tenant,amount\nA,1\n";
std::fs::write(root.path().join("reports/summary.csv"), payload)?;
let registry = FileSystemRegistry::default();
registry.register(LocalFileSystemProvider::rooted(
    FileSystemId::new("guide-reports")?,
    root.path(),
    LocalResourcePolicy::standard(),
)?)?;
let config = FileSystemConfig::new(ConnectionUri::parse("file:///reports/summary.csv")?);
let resolution = registry.resolve_config(&config)?;
assert_eq!(resolution.path().as_str(), "/reports/summary.csv");
assert_eq!(resolution.file_system().properties().info().id().as_str(), "guide-reports");
assert_eq!(resolution.file_system().stat(resolution.path())?.len(), Some(payload.len() as u64));
drop(resolution);
drop(registry);
root.close()?;
    Ok(())
}
```

`LocalFileSystemProvider::rooted(id, root, policy)` opens the supplied native authority
during provider construction and returns `FsResult<LocalFileSystemProvider>`.
Every later resolution reuses that opened authority instead of reopening the
configured root path.
If opening the authority fails, construction returns an error, so no provider is
registered or considered by a later fallback. The convenience `rooted`
constructor uses the default `local-file` descriptor with the `file` alias.
Use `rooted_with_descriptor` when registering multiple rooted authorities in one
registry; each descriptor ID must be distinct and becomes the filesystem
provider identity. The supplied descriptor is preserved exactly, including its
aliases; the constructor does not add the default `file` alias.

For example, two rooted providers can resolve the same logical path while
retaining separate native authorities and identities:

Install the SPI crate as a direct dependency for this selection example:

```bash
cargo add qubit-spi@0.14
```

<!-- fs-local-example: selection -->
```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
use qubit_fs::{metadata::FileSystemId, path::ConnectionUri};
use qubit_fs_local::{LocalFileSystemProvider, LocalResourcePolicy};
use qubit_fs_registry::{FileSystemConfig, FileSystemRegistry};
use qubit_spi::{ProviderDescriptor, ProviderId, ProviderSelection};

let root_a = tempfile::tempdir()?;
let root_b = tempfile::tempdir()?;
std::fs::create_dir_all(root_a.path().join("reports"))?;
std::fs::create_dir_all(root_b.path().join("reports"))?;
let payload_a = b"tenant,amount\nA,1\n";
let payload_b = b"tenant,amount\nB,200\n";
std::fs::write(root_a.path().join("reports/summary.csv"), payload_a)?;
std::fs::write(root_b.path().join("reports/summary.csv"), payload_b)?;
let registry = FileSystemRegistry::default();
registry.register(LocalFileSystemProvider::rooted_with_descriptor(
    ProviderDescriptor::new(ProviderId::new("tenant-a")?),
    FileSystemId::new("tenant-a-files")?,
    root_a.path(),
    LocalResourcePolicy::standard(),
)?)?;
registry.register(LocalFileSystemProvider::rooted_with_descriptor(
    ProviderDescriptor::new(ProviderId::new("tenant-b")?),
    FileSystemId::new("tenant-b-files")?,
    root_b.path(),
    LocalResourcePolicy::standard(),
)?)?;

let uri = ConnectionUri::parse("file:///reports/summary.csv")?;
let first = registry.resolve_config(&FileSystemConfig::new(uri.clone()).with_selection(
    ProviderSelection::named("tenant-a")?,
))?;
let second = registry.resolve_config(&FileSystemConfig::new(uri).with_selection(
    ProviderSelection::named("tenant-b")?,
))?;
assert_eq!(first.canonical_uri(), second.canonical_uri());
assert_ne!(
    first.file_system().properties().info().id(),
    second.file_system().properties().info().id(),
);
assert_eq!(first.file_system().stat(first.path())?.len(), Some(payload_a.len() as u64));
assert_eq!(second.file_system().stat(second.path())?.len(), Some(payload_b.len() as u64));
drop(first);
drop(second);
drop(registry);
root_a.close()?;
root_b.close()?;
    Ok(())
}
```

The canonical URI for both resolutions is `file:///reports/summary.csv`: it
contains the provider-decoded logical path and carries no rooted native
authority. A canonical URI therefore cannot recover a rooted provider or a
filesystem identity by itself. Persist a provider selection/descriptor and
filesystem identity with the URI. Replaying only the canonical URI through a
host provider produces the same URI and logical path, but resolves to the
`local-host` filesystem rather than either rooted filesystem.

## Metadata preservation

Copy and temporary-resource persistence have different metadata behavior. The
table describes this provider's accepted requests and observable guarantees;
unknown or unrepresented fields are outside the contract, not necessarily
lost.

Writer metadata is a separate native contract. The adapter uses
`LocalWriteMetadataPolicy::PreserveExisting` for staged replacement of an
existing target. It does not change initial creation, which publishes staging
metadata subject to native inheritance rules, or append, which follows native
write behavior. Unix replacement preserves owner, permissions, and supported
extended metadata; Windows Host uses native replacement merging, while Windows
Rooted preserves portable permissions. This writer policy does not expand the
copy or temporary-persist guarantees in the table.

| Policy | Copy | Successful `persist` (file and directory) |
| --- | --- | --- |
| `None` | Accepted; does not request source metadata copying. | Accepted; does not clear attributes already attached to the moved source object. |
| `Portable` | Accepted for copies whose published entries can use native permission preservation (Unix mode bits and the Windows file readonly flag). A single-link copy that must publish but cannot satisfy this request fails before target writing; a confirmed `Skip` performs no publish and succeeds. This does not reject every recursive copy containing links. | Accepted; successful same-filesystem rename carries source native permissions (Unix mode bits; Windows file readonly flag). |
| `UserMetadata` | Rejected with `RequirementNotMet` before native copy; user metadata is unsupported. | Accepted; no user key/value metadata is written or separately verified. |
| `ProviderNative` | Rejected with `RequirementNotMet` before native copy; no provider-native metadata copy contract is implemented. | Accepted; native move behavior is used without a provider-specific metadata operation. |
| `All` | Rejected with `RequirementNotMet` before native copy; every metadata category is not representable. | Accepted; native move behavior is used, not a promise to retain every observable field. |

For successful `persist`, Host and Rooted files and directories use native
move/rename paths. Overwrite replaces the old destination with the temporary
source, so source permissions apply to the resulting entry and old destination
attributes do not. The operation does not copy to a new file when native move
cannot be performed; cross-device or otherwise unsupported moves fail.
`None` does not mean “strip permissions.”

For copy, `Portable` requests native permission metadata, including Unix mode
bits and the Windows file readonly flag. If a single-link copy must publish and
the native operation cannot satisfy that request, it is rejected before target
writing. A confirmed `Skip` performs no publish and succeeds; the rule does not
mean every recursive copy containing links is rejected. Timestamps, owner,
ACLs, extended attributes, and user key/value metadata are not promised. For
persist, source permissions carry through successful rename; timestamps,
owner, ACLs, extended attributes, user metadata, and automatically maintained
platform fields have no unchanged-value guarantee. A directory move carries
the directory object and its children; it does not rewrite each child's
metadata.

Metadata preservation is independent of durability. `PersistOutcome` confirms
publication facts, not power-loss durability or a per-field audit.
`CopyOutcome::metadata()` reports its policy category, not field-by-field
verification. Applications requiring a particular field should inspect the
destination. See the [adapter design metadata contract](local_file_system_adapter_design.md#metadata-contract)
for implementation paths and evidence.

## Errors and Diagnostics

Native operation failures are reported through the `qubit-fs` error model. The
host provider and the convenience `rooted` provider use the default provider
ID `local-file`; `rooted_with_descriptor` uses the supplied descriptor ID. For
diagnostics, read the actual ID from the resolved filesystem with
`file_system.properties().info().provider_id()`. Registry creation and
resolution errors are returned by `qubit-fs-registry`. Inspect the returned
error rather than assuming a URI was accepted.

The provider rejects configurations outside its local-file contract: a remote
authority, query, relative path, non-`file` scheme, options, non-empty
`FileSystemConfig` metadata, and credentials. After recognizing the `file:`
scheme and parsing URI structure, it checks options, metadata, and credentials
before decoding the provider-specific URI path. Encoded separators and NUL
bytes are rejected so they cannot alter the logical hierarchy.

Errors follow the stage that rejects the request. A non-`file` scheme returns
`Unsupported` with an `UnsupportedOperation` error, so a provider chain using
`FallbackPolicy::OnAbsence` may continue. After the scheme is recognized as
`file`, malformed URI structure and invalid configuration or path input return
an invalid-configuration failure; `OnAbsence` does not skip these failures.
Failure to open or assemble the selected filesystem, or to assemble its
resolution, is an initialization failure. `LocalFileSystemProvider::rooted`
and `rooted_with_descriptor` open the rooted native authority during
construction and return `FsError` directly. If that construction fails, no
provider exists to register or consider for fallback.

For a Windows Host provider, a `file:` URI must carry an absolute drive path,
for example `file:///C:/reports/summary.csv`; drive-less paths such as
`file:///tmp/data` are invalid Host configuration. Rooted URIs are interpreted
inside the registered rooted authority. Persist the provider selection and
filesystem identity with a canonical URI when replaying a Rooted resolution.
On Unix Host, `file:///reports/summary.csv` resolves to the logical path
`/reports/summary.csv` and replay through Host uses the `local-host` identity.
On Windows Host, `file:///C:/reports/summary.csv` resolves to
`/C:/reports/summary.csv` and retains its drive-qualified logical path on
replay. A Rooted provider interprets `file:///reports/summary.csv` below its
registered root on either platform family. The URI contains neither that root
nor the Rooted filesystem identity.

Fallback requires an explicit `ProviderSelection::chain`, an automatic
`ProviderSelection::auto()`, or resolution through the registry's default
selection. When `FileSystemConfig` has no selection,
`FileSystemRegistry::resolve_config` derives a named selection from the URI
scheme; named selection targets one provider and never falls back.

For native `PublicationIncomplete`, the adapter reports
`FsEffectState::PartiallyApplied` and keeps the underlying native error as the
source. Cause and effect are independent: the effect state describes namespace
progress, while the mapped error kind follows the native cause when available.

Temporary persistence keeps three facts distinct: native publication
(`NotPublished`, `Published`, or `Indeterminate`), source qualification
(`Owned`, `CleanupRequired`, `Released`, or `Indeterminate`), and the namespace
effect of this call. The first two produce `PersistFailureState`; an effect
provided by native is retained. The design table's effect values are fallback
semantics only when native provides no effect. For example,
`test_host_and_rooted_temp_persist_install_faults_retain_retry_ownership`
injects a destination install failure for Host and Rooted temporary files and
directories: `creates_parent` leaves the parent directory, the requested
target remains unpublished, and the original native source remains owned and
can be retried. The state is `NotPublished`, while the native effect is
`PartiallyApplied` because creating the parent changed the namespace. In
particular:

- `NotPublishedSourceIndeterminate` means this call did not publish, but the
  source cannot safely be mutated or deleted; reconcile read-only.
- `PublishedSourceIndeterminate` means the target is confirmed while source
  authority is uncertain; retain the target fact and reconcile the source.
- `NotPublishedSourceCleanupRequired` means this call did not publish and only
  residual cleanup is allowed.

A later invalid target, rejected retry, or cleanup error cannot restore source
ownership. A direct adapter rejection has an `Unchanged` target effect for that
call; the facade can instead retain its earlier published recovery state and
`PersistFailure::publication_target()` without another provider call. That
historical snapshot is not a new publication. After `PublishedSourceRetained`,
cleanup acts on the retained native sandbox; it is not a target rollback. Keep
the failure and the temporary handle until the state permits cleanup or
application-specific read-only reconciliation.

For native `persist` and `keep` failures, the diagnostic message identifies the
`LocalPersistStage` where publication failed. Treat this text as diagnostic
context, not a string-parsing interface: recovery decisions come from the typed
`PersistFailureState` and effect state. The original `LocalFileError` remains
the direct error source.

## Troubleshooting

| Symptom | Check |
| --- | --- |
| `LocalFileSystemProvider` is unavailable | Enable the `registry` feature. |
| A `file:` URI does not resolve | Verify it is absolute, has no remote authority or query, and has no options or credentials. |
| A rooted facade cannot be opened | Verify the native root exists and can be opened by the process. |
| A path cannot be used | Host requires an absolute hierarchical `qubit_fs::Path`; Rooted accepts absolute or relative paths resolved from its virtual working directory (initially `/`). A temporary-resource path returned by the facade is absolute. |

## Limitations and Best Practices

- Capability support is conditional on the native platform and filesystem. Linux
  and Windows are the adapter's regular behavioral-test platforms; atomicity
  and durability requirements can still be rejected for a particular operation
  or filesystem. FreeBSD is temporarily unsupported by `qubit-local-files` for
  important copy, rename, staged-write, and temporary-publication paths. A
  passing build or an isolated successful API call does not establish full
  FreeBSD support. Reconsideration requires verified safe Host and Rooted
  no-replace operations, recorded CI filesystem and mount details for metadata
  failures, resolution of descriptor-exhaustion cleanup, and the relevant native
  tests and doctests passing on a declared FreeBSD filesystem. See the
  [native FreeBSD compatibility status](https://github.com/qubit-ltd/rs-local-files/blob/main/doc/freebsd-compatibility.md).
- The public facade is synchronous; this crate has no asynchronous local
  filesystem facade.
- Rooted containment and native filesystem behavior are provider boundaries;
  retain the rooted facade instead of repeatedly joining native paths in the
  application.
- Treat a `file:` URI as local-only input. Remote authorities and URI options
  are intentionally not configuration channels for this provider.
- Keep the provider selection and filesystem identity alongside a canonical URI
  when a rooted resolution must be replayed; the URI alone does not identify
  its retained native authority.
- Listing requires `ListScope::Path(path)`. For Rooted filesystems, use
  `ListScope::Path(Path::root())` for the retained authority root; on Unix Host it
  denotes the native `/`. Windows Host has no cross-drive global root: choose a
  native drive root (for example, `C:\`), convert it with
  `host_path_to_logical`, and pass the resulting logical path to
  `ListScope::Path`. `ListScope::Namespace` is rejected before native I/O.
- This provider advertises Conditional `RangeRead` for native regular-file windows.
  The adapter wraps the already opened `LocalFileReader` in `LimitInput`; it does
  not reopen the path. It seeks and reads through the same native handle, retaining
  full resource metadata. After opening the resource, zero-length windows return
  empty without seeking; missing paths still fail. EOF and beyond-EOF reads
  normally return empty, but native seek or read errors still propagate. An
  offset above the signed native position range is treated as empty only when
  metadata from that same opened handle proves it is at or beyond EOF. Metadata
  is an opening observation, not a snapshot under concurrent mutation.
  Automatic `read_prefix` narrowing requires Guaranteed range support, so local
  prefix reads continue to use bounded sequential consumption.

## Further Reading

- [README](../README.md)
- [中文用户手册](user_guide.zh_CN.md)
- [Adapter design](local_file_system_adapter_design.md)
- [中文适配器设计](local_file_system_adapter_design.zh_CN.md)
- [API documentation](https://docs.rs/qubit-fs-local)
