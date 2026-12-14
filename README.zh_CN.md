# qubit-fs-local

[![Rust CI](https://github.com/qubit-ltd/rs-fs-local/actions/workflows/ci.yml/badge.svg)](https://github.com/qubit-ltd/rs-fs-local/actions/workflows/ci.yml)
[![Coverage](https://img.shields.io/endpoint?url=https://qubit-ltd.github.io/rs-fs-local/coverage-badge.json)](https://qubit-ltd.github.io/rs-fs-local/coverage/)
[![Crates.io](https://img.shields.io/crates/v/qubit-fs-local.svg?color=blue)](https://crates.io/crates/qubit-fs-local)
[![Rust](https://img.shields.io/badge/rust-1.100.1+-blue.svg?logo=rust)](https://www.rust-lang.org)
[![License](https://img.shields.io/badge/license-Apache%202.0-blue.svg)](LICENSE)
[![English Document](https://img.shields.io/badge/Document-English-blue.svg)](README.md)

`qubit-fs-local` 为 `qubit-fs` 应用提供同步的本地 `file:` 后端。当应用需要访问进程
主机文件系统，或希望把一个原生目录固定为 rooted 文件系统的 authority，同时不想在业务代码中
重复处理 URI 解析和原生路径转换时，可以使用本 crate。

本文档适用于 `qubit-fs-local` 0.12.0（包版本 `0.12.0`）。

本版本使用 `qubit-fs` 0.4 和 `qubit-local-files` 0.6.0。provider 上限只收紧资源预算，不改变请求行为。
writer 在暂存替换时请求原生 `PreserveExisting` 元数据策略；首次创建和追加则遵循各自的原生行为。
逻辑路径与临时资源发布仍遵循可移植门面的契约，
详见[用户指南](doc/user_guide.zh_CN.md#provider-资源上限)。
子树 prefix 还会跳过无关目录的后代，同时保留原请求根；详见[子树列举行为](doc/user_guide.zh_CN.md#列举子树)。
需要限制临时目录清理并保留恢复路径的应用，可绑定独立的共享可调预算，详见[清理预算指南](doc/user_guide.zh_CN.md#临时目录清理预算)。

## 安装

```bash
cargo add qubit-fs@0.4 qubit-fs-local@0.12
```

只有需要通过 `qubit-fs-registry` 注册可选的 `file` provider 时，才需要启用 registry 集成：

```bash
cargo add qubit-fs-registry@0.8
cargo add qubit-fs-local@0.12 --features registry
```

这些命令描述候选版本约束。crates.io 安装仍需等待兼容的 `qubit-fs` 0.4、
`qubit-local-files` 0.6 和 `qubit-fs-registry` 0.8 发布；当前验证使用已登记的候选 path
依赖图。使用 `qubit-fs-local` 0.11 的客户端必须同时迁移 core 与 adapter，因为公开类型会
跨越这条依赖边界。

## 快速开始

如果应用必须将报表保留在 `/srv/app-data` 等稳定原生根目录下，请以应用的稳定文件系统标识
创建 rooted 门面，并在该 authority 内使用逻辑路径。Rooted 相对路径从初始为 `/` 的虚拟工作
目录解析，也接受绝对逻辑路径。示例使用独占的临时根目录，无需提升权限，也不会改动已有目录。
可运行文档示例使用 `tempfile`；测试和示例可通过
`cargo add --dev tempfile@3.27` 添加依赖，普通应用 binary 则使用
`cargo add tempfile@3.27`。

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

访问进程主机命名空间时使用 `LocalFileSystems::host(policy)`；`rooted(root, policy)` 生成进程内
唯一标识；若标识必须在进程外保持稳定，则使用 `rooted_with_id(id, root, policy)`。所有构造函数都必须
显式传入 `LocalResourcePolicy`，通常优先使用 `standard()`；需要分别指定列举、复制和删除
上限时，再使用 `LocalResourcePolicy::bounded(list, copy, delete)`。

当原生主机路径来自 `std::env::current_dir` 等 API 时，应先使用
`host_path_to_logical` 转换，再传给门面。这样可以保留百分号转义和 Unix 非 UTF-8 文件名。
已经是 rooted 逻辑路径时使用 `qubit_fs::Path::parse`；两者表示的 authority 不同。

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

provider 上限、发布恢复、registry fallback，以及列举和范围读取契约详见
[用户手册](doc/user_guide.zh_CN.md)。

## 为什么需要本项目

基于 `qubit-fs` 的应用通过逻辑路径，以及可选的连接 URI 访问存储。当后端是进程主机或
某个固定的原生目录时，需要有一层适配把上述契约映射到原生 I/O，而不是让业务代码各自处理
URI 解码、provider 规则和资源上限。`qubit-fs-local` 承担这一角色：`LocalFileSystems`
用于直接创建门面，可选的 `registry` feature 则注册 `file:` provider 工厂。

本 crate 不提供远程存储、凭据解析，也不提供异步本地 `FileSystem` 门面。

## 核心能力

- 通过 host 和 rooted 构造路径提供本地文件的具体同步 `FileSystem` 门面。
- 本地 provider 支持 `qubit-fs` 的可选随机读取会话，并保留该请求打开的原生 reader。
  缓存长度来自这个已打开句柄，只限定本会话范围，不是文件内容快照。API 和错误边界见
  `qubit-fs` 用户手册。
- 可选的 `LocalFileSystemProvider` 位于 `registry` feature 后；它将支持的 `file:` 配置
  解析为文件系统、路径和 canonical URI。
- `registry` feature 会向链接期 inventory 提交一个采用有限
  `LocalResourcePolicy::standard()` 上限的 host provider。应用需显式链接本 crate
  （例如 `use qubit_fs_local as _;`），再调用 `FileSystemRegistry::from_inventory()`。
- provider 仅接受绝对 `file:` URI；会拒绝远程 authority、query、相对路径、非 `file`
  scheme，以及非空配置 options、metadata 或 credentials。已识别的 `file:` 配置错误在
  `OnAbsence` 策略下仍是终止错误；只有不支持的 scheme 才可能继续 fallback。
- rooted provider 会在构造阶段打开原生 authority。打开失败时构造函数返回错误，不会产生可
  注册或参与 fallback 的 provider。默认 `rooted` descriptor 是带有 `file` alias 的
  `local-file`；`rooted_with_descriptor` 原样保留调用方传入的 descriptor 及其 aliases。
- 如果同一个 registry 需要注册多个 rooted authority，请使用
  `LocalFileSystemProvider::rooted_with_descriptor`，每个 descriptor ID 会成为其文件系统的
  provider identity。

只有显式的 provider `chain`、自动的 `ProviderSelection::auto()`，或 registry 默认 selection
才会启用 fallback。`FileSystemConfig` 未设置 selection 时，`resolve_config` 会从 URI scheme
派生一个 named selection；该单 provider selection 不会自动 fallback。在
`FallbackPolicy::OnAbsence` 下，`file:` 配置错误仍然是终止错误，unsupported scheme 才可能
继续交给下一个 provider。

当前版本仅提供同步本地文件系统门面，不提供异步本地文件系统门面。

## 延伸阅读

- [English user guide](doc/user_guide.md)
- [中文用户手册](doc/user_guide.zh_CN.md)
- [Core random-access session guide](https://github.com/qubit-ltd/rs-fs/blob/main/doc/user_guide.md#sampling-the-same-opened-object-at-several-offsets)
- [核心随机读取会话说明](https://github.com/qubit-ltd/rs-fs/blob/main/doc/user_guide.zh_CN.md#从同一已打开对象的多个位置采样)
- [English adapter design](doc/local_file_system_adapter_design.md)
- [中文适配器设计](doc/local_file_system_adapter_design.zh_CN.md)
- [API 文档](https://docs.rs/qubit-fs-local)
- [English README](README.md)

## 测试

```bash
# 使用默认 feature 集运行测试
cargo test

# 使用项目声明的全部 feature 运行测试
cargo test --all-features

# 运行项目 CI 检查
./.infra/bin/ci-check.sh

# 检查代码覆盖率
./.infra/bin/coverage.sh
```

## 许可证

Copyright (c) 2025 - 2026. Haixing Hu. All rights reserved.

本项目基于 Apache License 2.0 授权。完整许可证文本请参阅
[LICENSE](LICENSE)。

## 贡献

欢迎贡献。请遵循 Rust API 指南，及时更新公共 API 文档与测试，并在提交
Pull Request 前运行 `./.infra/bin/align-ci.sh`格式化代码，运行`./.infra/bin/ci-check.sh`对齐CI要求。

## 作者

**Haixing Hu** - *Qubit Co. Ltd.*

仓库地址：[https://github.com/qubit-ltd/rs-fs-local](https://github.com/qubit-ltd/rs-fs-local)
