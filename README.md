# qubit-fs-local

[![Rust CI](https://github.com/qubit-ltd/rs-fs-local/actions/workflows/ci.yml/badge.svg)](https://github.com/qubit-ltd/rs-fs-local/actions/workflows/ci.yml)
[![Coverage](https://img.shields.io/endpoint?url=https://qubit-ltd.github.io/rs-fs-local/coverage-badge.json)](https://qubit-ltd.github.io/rs-fs-local/coverage/)
[![Crates.io](https://img.shields.io/crates/v/qubit-fs-local.svg?color=blue)](https://crates.io/crates/qubit-fs-local)
[![Rust](https://img.shields.io/badge/rust-1.100.1+-blue.svg?logo=rust)](https://www.rust-lang.org)
[![License](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](LICENSE)
[![中文文档](https://img.shields.io/badge/文档-中文版-blue.svg)](README.zh_CN.md)

`qubit-fs-local` gives a `qubit-fs` application a synchronous local `file:`
backend. Use it when the application needs the process host filesystem or one
native directory retained as a rooted filesystem authority, without making URI
parsing and native-path conversion part of application code.

This README documents `qubit-fs-local` 0.12.0 (package version `0.12.0`).

This version uses `qubit-fs` 0.4 and `qubit-local-files` 0.6.0. Provider ceilings tighten resources
without overriding request behavior. Writers request native `PreserveExisting`
metadata behavior for staged replacement; first creation and append follow their
own native behavior.
Logical path and temporary publication contracts remain those of the portable
facade. See the [user guide](doc/user_guide.md#provider-resource-ceilings).
Subtree list prefixes also prune unrelated directory descent while preserving
the original listing root; see [listing subtree behavior](doc/user_guide.md#listing-a-subtree).
Applications that need a bounded temporary-directory cleanup recovery path can
attach a separately shared, adjustable cleanup budget; see the
[cleanup guide](doc/user_guide.md#temporary-directory-cleanup-budgets).

## Installation

```bash
cargo add qubit-fs@0.4 qubit-fs-local@0.12
```

Enable registry integration only when registering the optional `file`
provider with `qubit-fs-registry`:

```bash
cargo add qubit-fs-registry@0.8
cargo add qubit-fs-local@0.12 --features registry
```

These are the candidate version constraints. A crates.io install remains pending
publication of the compatible `qubit-fs` 0.4, `qubit-local-files` 0.6, and
`qubit-fs-registry` 0.8 releases; the current validation uses the registered
candidate path graph. Clients on `qubit-fs-local` 0.11 must migrate the core
and adapter together because public types cross that dependency boundary.

## Quick Start

For an application that must keep reports below a stable native root such as
`/srv/app-data`, create a rooted facade with the application's stable filesystem
identity, then use logical paths inside that authority. Rooted relative paths
resolve from the virtual working directory, which starts at `/`; absolute
logical paths are also accepted. The example uses an exclusively owned
temporary root, so it runs without elevated access and leaves existing
directories untouched. The runnable documentation snippets use `tempfile`;
add it with `cargo add --dev tempfile@3.27` for tests and examples, or
`cargo add tempfile@3.27` for a regular binary.

<!-- fs-local-example: direct -->
```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
use qubit_fs::Path as LogicalPath;
use qubit_fs::metadata::FileSystemId;
use qubit_fs_local::{LocalFileSystems, LocalResourcePolicy};

let policy = LocalResourcePolicy::standard();
let root = tempfile::tempdir()?;
std::fs::create_dir_all(root.path().join("reports"))?;
std::fs::write(root.path().join("reports/summary.csv"), b"name,total\nsample,1\n")?;
let file_system = LocalFileSystems::rooted_with_id(
    FileSystemId::new("app-data")?,
    root.path(),
    policy,
)?;
let metadata = file_system.stat(&LogicalPath::parse("/reports/summary.csv")?)?;
println!("{metadata:?}");
drop(file_system);
root.close()?;
    Ok(())
}
```

Use `LocalFileSystems::host(policy)` for the process host namespace,
`rooted(root, policy)` for a generated process-local identity, or
`rooted_with_id(id, root, policy)` when the filesystem identity must stay
stable outside the process. Every constructor requires an explicit
`LocalResourcePolicy`; prefer `standard()` unless the application needs custom
limits.

When a native host path comes from an API such as `std::env::current_dir`,
convert it with `host_path_to_logical` before passing it to the facade. This
preserves percent escapes and non-UTF-8 Unix names. Use `qubit_fs::Path::parse`
for a path that is already a rooted logical path; the two representations have
different authorities.

<!-- fs-local-example: direct -->
```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
use qubit_fs::read::ReadOptions;
use qubit_fs_local::{host_path_to_logical, LocalFileSystems, LocalResourcePolicy};

let policy = LocalResourcePolicy::standard();
let file_system = LocalFileSystems::host(policy)?;
let native = std::env::current_dir()?.join("Cargo.toml");
let path = host_path_to_logical(&native)?;
let prefix = file_system.read_prefix(&path, ReadOptions::default(), 4096)?;
assert!(prefix.bytes().len() <= 4096);
    Ok(())
}
```

Every constructor requires an explicit `LocalResourcePolicy`. Prefer
`standard()` for finite per-operation budgets unless the application needs
custom limits. Use `LocalResourcePolicy::bounded(list, copy, delete)` when
listing, copy, and deletion ceilings must be chosen explicitly. Provider
ceilings, publication recovery, registry fallback, and
listing or range-read contracts are documented in the
[user guide](doc/user_guide.md).

## Why This Project Exists

Applications on `qubit-fs` address storage through logical paths and optional
connection URIs. When the backend is the process host or one retained native
directory, something must map those contracts to native I/O without pushing URI
decoding, provider rules, and resource ceilings into every caller.
`qubit-fs-local` is that adapter: `LocalFileSystems` builds direct facades, and
the optional `registry` feature registers a `file:` provider factory.

The crate does not implement remote storage, credential resolution, or an
asynchronous local `FileSystem` facade.

## What It Provides

- A concrete synchronous `FileSystem` facade over local files, with host and
  rooted construction paths.
- The local provider supports the optional `qubit-fs` random-access session by
  retaining the native reader opened for the request. Its cached length is an
  upper bound from that opened handle, not a snapshot of file contents; callers
  should see the `qubit-fs` user guide for the API and error boundaries.
- Optional `LocalFileSystemProvider` registration behind the `registry`
  feature; it resolves supported `file:` configurations to a filesystem, path,
  and canonical URI.
- The `registry` feature submits one host provider with the finite
  `LocalResourcePolicy::standard()` limits to the linked provider inventory.
  Applications must link this crate (for example, `use qubit_fs_local as _;`)
  before calling `FileSystemRegistry::from_inventory()`.
- The provider accepts absolute `file:` URIs only. It rejects a remote
  authority, query, relative path, non-`file` scheme, and non-empty configuration
  options, metadata, or credentials. A recognized `file:` configuration error
  is terminal under `OnAbsence`; only an unsupported scheme can continue through
  that fallback policy.
- Rooted provider construction opens the native authority immediately. If it
  fails, construction returns an error and no provider is available for
  registration or fallback. The default `rooted` descriptor is `local-file`
  with the `file` alias; `rooted_with_descriptor` preserves the supplied
  descriptor and aliases unchanged.
- Use `LocalFileSystemProvider::rooted_with_descriptor` when multiple rooted
  local authorities must be registered in one registry; each descriptor ID
  becomes the provider identity exposed by its filesystem.

Fallback is enabled only by an explicit provider `chain`, an automatic
`ProviderSelection::auto()` selection, or the registry's default selection.
When `FileSystemConfig` has no selection, `resolve_config` derives a named
selection from the URI scheme; that single-provider selection never falls back.
With `FallbackPolicy::OnAbsence`, a `file:` configuration error remains
terminal, while an unsupported scheme may continue to another provider.

This crate is synchronous today. It does not provide an asynchronous local
filesystem facade.

## Learn More

- [English user guide](doc/user_guide.md)
- [中文用户手册](doc/user_guide.zh_CN.md)
- [Core random-access session guide](https://github.com/qubit-ltd/rs-fs/blob/main/doc/user_guide.md#sampling-the-same-opened-object-at-several-offsets)
- [核心随机读取会话说明](https://github.com/qubit-ltd/rs-fs/blob/main/doc/user_guide.zh_CN.md#从同一已打开对象的多个位置采样)
- [Adapter design](doc/local_file_system_adapter_design.md)
- [中文设计文档](doc/local_file_system_adapter_design.zh_CN.md)
- [API documentation](https://docs.rs/qubit-fs-local)
- [中文 README](README.zh_CN.md)

## Testing

```bash
# Run tests with the default feature set
cargo test

# Run tests with all declared features
cargo test --all-features

# Project CI checks
./.infra/bin/ci-check.sh

# Check code coverage
./.infra/bin/coverage.sh
```

## License

Copyright (c) 2025 - 2026. Haixing Hu. All rights reserved.

Licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE) for the
full license text.

## Contributing

Contributions are welcome. Please follow the Rust API guidelines, keep public
API documentation and tests current, and run `./.infra/bin/align-ci.sh` to format code and
`./.infra/bin/ci-check.sh` to satisfy CI requirements before submitting a pull request.

## Author

**Haixing Hu** - *Qubit Co. Ltd.*

Repository: [https://github.com/qubit-ltd/rs-fs-local](https://github.com/qubit-ltd/rs-fs-local)
