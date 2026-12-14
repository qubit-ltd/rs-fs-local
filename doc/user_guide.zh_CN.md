# qubit-fs-local 用户手册

[English](user_guide.md) · [README](../README.zh_CN.md) · [API 文档](https://docs.rs/qubit-fs-local)

## 手册目标与读者

本手册面向需要使用本地主机提供同步文件系统的 `qubit-fs` Rust 应用，覆盖当前
`qubit-fs-local` 0.12.0 版本（包版本 `0.12.0`）：直接创建 host/rooted 门面，以及可选的
registry provider。本版本集成 `qubit-fs` 0.4 与 `qubit-local-files` 0.6.0。

## 概念模型

`LocalFileSystems` 是创建具体 `FileSystem` 门面的工厂。

```text
应用逻辑 Path
      │
      ├─ host() ──────────────► 进程主机命名空间
      └─ rooted*_with_id() ───► 一个保留的原生根目录
```

Host 仅接受绝对、层级化的 `qubit_fs::Path`。Rooted 接受绝对和相对逻辑路径；相对路径从其
虚拟工作目录（初始为 `/`）解析。它保留一个原生根目录，并使用其下的逻辑路径。`rooted` 创建
进程本地 ID；`rooted_with_id` 使用给定的 `FileSystemId`。

启用 `registry` feature 后，`LocalFileSystemProvider` 会为符合要求的 `file:` 配置创建
provider 工厂。解析成功后，registry 会返回已配置的文件系统、provider 解码后的逻辑路径和
canonical URI。

## 实战场景

某应用将生成的报表放在 `/srv/app-data` 等稳定原生根目录下，且不应在每次操作时将该原生
根目录当作应用路径处理。成功标准是经由一个 rooted 门面以逻辑路径
`/reports/summary.csv` 访问文件。可运行示例使用项目内临时根目录，因此无需提升权限。

## 安装与最小配置

```bash
cargo add qubit-fs@0.4 qubit-fs-local@0.12
```

如需 registry，请启用 feature，并在应用中添加 registry crate：

```bash
cargo add qubit-fs-registry@0.8
cargo add qubit-fs-local@0.12 --features registry
```

这些命令描述候选版本约束。crates.io 安装需要等待兼容的 `qubit-fs` 0.4、
`qubit-local-files` 0.6 和 `qubit-fs-registry` 0.8 发布；当前验证使用已登记的候选 path
依赖图。指南示例使用 `tempfile` 独占拥有测试目录；可通过
`cargo add --dev tempfile@3.27` 添加测试依赖，普通 binary 则将它作为常规依赖。
使用 `qubit-fs-local` 0.11 的客户端必须同时迁移 core 与 adapter，因为公开 core
类型会跨越这条依赖边界。启用 registry 的客户端还应同步 registry crate。

## 核心工作流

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

所有构造函数都需要 `LocalResourcePolicy`；普通递归工作流应传入完整的列表、复制和删除上限，
只有明确接受无界递归资源使用时才使用 `unbounded()`。只有当进程主机命名空间就是预期的
authority 时才选择 `host(policy)`。当文件系统标识需要由应用提供时使用 `rooted_with_id`；
进程内唯一标识足够时使用 `rooted`。

示例打印出的 metadata 表明逻辑路径已通过保留的本地 authority 解析成功。接下来可以继续
阅读资源上限，或在应用接收 `file:` URI 时改用 registry 工作流。

## Provider 资源上限

原生 `LocalFileSystem` 的默认 `Options` 只是可替换的便捷配置；本适配层将
`LocalResourcePolicy` 作为每次请求的强制上限。list/copy 请求预算与 provider 预算
取更严格者，请求省略预算也不会移除 provider 上限。这不是跨并发请求的累计配额。

适配层先根据完整请求构造操作行为，再调用原生 `tighten_resource_limits` 收紧预算。
provider 上限不会开启递归、忽略缺失目标、创建父目录或改变覆盖策略。writer 在暂存替换时
使用原生 `PreserveExisting`：Unix 会保留 owner、权限和受支持的扩展元数据；Windows Host
使用原生替换合并，Windows Rooted 则保留可移植权限。首次创建发布暂存文件的元数据，追加
遵循原生写入行为。可移植 API 不提供这个原生策略开关。临时资源发布把命名空间绝对目标传给
`persist_with`。门面仍遵循 `qubit_fs::Path` 的逻辑规范化契约；
原生 Host 对 `link/..` 的保留不改变逻辑路径语法，也不会恢复已由可移植层折叠的组件。
如果需要原生的点组件遍历，应直接使用 `qubit-local-files`。

`LocalResourcePolicy::bounded(list, copy, delete)` 为三类普通递归操作设置彼此独立的上限。
删除请求选择递归或忽略缺失时仍保留这些
上限。请求目录自身计为一个条目、深度为零；待处理路径按原生编码长度计费，不包括分配器
开销。期限采用协作式检查。构造 provider 时可用 `with_delete_limits(None)` 显式取消
删除上限；不会从 list/copy 预算推导隐藏的删除限制。

`LocalResourcePolicy::with_open_retry_timeout` 设置在 `open_reader`、
`open_random_access_reader` 和 `open_writer` 打开文件时，针对 Unix lease 冲突
进行重试的最长时长。它是重试时长预算，不是重试间隔，也不是通用 I/O 超时。
`None` 使用原生默认行为，只执行首次尝试；零时长也只允许首次尝试。正时长仅允许
在 Unix 上针对 lease 冲突重试；其他打开错误原样返回。此设置不限制后续读写所花费的时长。

`LocalResourcePolicy::with_temp_max_attempts` 与之独立：它限制生成临时名称的尝试
次数，不限制经过的时长，也不控制文件打开重试。

三类上限的计量对象不同：

| 上限 | 计量的工作 | 执行位置 |
| --- | --- | --- |
| provider list `max_entries` | 原生 walker 实际观察到的条目，包括祖先及已遇到的兄弟条目 | 原生 walker |
| request list `max_entries` | prefix 过滤后返回的条目 | 门面 |
| copy/delete 上限 | 对应操作的原生遍历和 payload 工作 | 原生操作 |

### Copy 跳过结果

使用 `CopyConflictPolicy::Skip` 时，完整跳过至少有一项计入 skipped，且没有复制、发布、字节、
覆盖或失败条目。它仍可能创建目标父目录；若创建了父目录，就没有发布目标条目，
`unchanged()` 也为 false。只有确认未变的完整跳过才豁免请求的 atomicity 保证。所有已确认的
完整跳过都豁免请求的 durability 和 metadata 保证，因为没有发布目标条目。结果仍报告实际的
atomicity、durability、metadata 和统计。Local provider 一旦开始 native copy 就接管请求；失败会
保留原生状态和部分统计，不会回退到门面的 stream copy。

### 列举子树

`ListOptions` 使用子树 prefix 时，适配层仍以原请求根启动列举，并保留结果过滤；同时会告知
原生 walker 可以进入哪些目录。Walker 会经过通往 prefix 的路径组件并列举其后代，跳过无关目录的
后代。目录树很大而目标子树较小时，这能减少遍历工作；匹配到的 prefix 条目仍会出现在结果中。

Provider 深度仍从原请求根计算。Provider 条目预算统计 walker 实际观察到的条目，包括查找 prefix
时经过的祖先和已遇到的兄弟条目；被剪枝的后代不计入预算。目录枚举顺序仍会影响结果，因此预算可能在
walker 到达目标 prefix 前耗尽。目标不存在时返回空列举。被剪枝后代上的错误不再可见；walker 已经
遇到的兄弟条目仍可能因错误导致列举失败。协作式 deadline 无法中断已经开始的 I/O 调用。

以下完整 Host 示例以明确的逻辑根列举报表子树。匹配 prefix 本身会返回，迭代以正常 EOF
结束；若请求预算不足以返回所选条目，stream 会报告错误。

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
    let _prefix = limited.next_entry()?.expect("子树 prefix 会返回");
    assert!(limited.next_entry().is_err(), "条目预算耗尽会返回错误");
    drop(limited);
    drop(listing);
    drop(filesystem);
    temp.close()?;
    Ok(())
}
```

列举正常返回 EOF 不代表整棵树已扫描完。深度边界及预算调整方式见
[标准预算与显式覆盖](#标准预算与显式覆盖)。

下面的数值是应用场景示例，不是库默认值：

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

逻辑路径文本上限报告为 `Unknown`，因为原生 component 上限无法涵盖百分号展开和非 UTF-8
文件名。绝对原生主机路径应使用 `host_path_to_logical` 转换；已经是 rooted 逻辑文本时使用
`qubit_fs::Path::parse`。Windows 上普通绝对盘符路径（例如 `C:\data\file.txt`）可转换；UNC
和 verbatim 前缀路径会返回 `InvalidPath`。`std::fs::canonicalize` 可能返回 verbatim 路径，
转换前应检查结果。临时资源 cleanup、Drop 和原生发布清理属于独立生命周期范围，不继承
普通删除上限。显式 cleanup 会报告自身错误；Drop 采用尽力而为策略。local provider 会接管所有
它能够表达的 copy，不会以 `Declined` 退回门面 fallback；原生工作开始后的失败会保留状态和部分统计。

adapter 保留 native 的删除分类：通过 `delete_file` 删除目录返回 `IsDirectory`，通过
`delete_directory` 删除普通文件或最终符号链接返回 `NotDirectory`，且不会删除该 entry。
递归删除已经移除条目后失败时，应在重试前检查返回 `FsError` 的副作用状态。其 native
`LocalFileError` source 单独提供 `cause_kind()`；effect 缺失表示没有证据证明副作用。

### 标准预算与显式覆盖

`LocalResourcePolicy::standard()` 不执行 I/O，并为每次操作设置下表中的有限上限。
它是显式构造方法，不提供隐式 `Default` 实现。

| 操作 | 深度 | 条目数 | 字节预算 | 打开的目录数 | 期限 |
| --- | --- | --- | --- | --- | --- |
| list | 64 | 100,000 | 16 MiB 路径／名称文本 | 32 | 30 秒 |
| copy | 64 | 100,000 | 1 GiB payload | 32 | 30 秒 |
| delete | 64 | 100,000 | 16 MiB 待处理路径文本 | 不单独配置 | 30 秒 |

Host 仅接受绝对逻辑路径。Rooted 接受绝对或相对逻辑路径；相对路径从其虚拟工作目录解析，初始为 `/`。
Registry 的 `file:` URI 必须是绝对 URI。门面返回的临时资源路径是绝对逻辑路径。

目录 reopen 设置仅影响递归目录 listing walker。copy 使用独立配置的打开目录句柄预算：
`LocalResourcePolicy::standard()` 将其设为 32，自定义 copy limits 可以选择其他正值，
`with_copy_limits(None)` 或 `LocalResourcePolicy::unbounded()` 则取消 provider 对此资源的
上限。更改 listing reopen 行为不会改变 copy 预算。

用 `with_list_limits(Some(...))`、`with_copy_limits(Some(...))` 或
`with_delete_limits(Some(...))` 覆盖对应领域；传入 `None` 表示显式取消该领域的上限，
不改变其他操作预算。期限采用协作式检查，不能打断阻塞的原生调用；预算不等于进程 RSS
上限，也不是并发请求的累计配额。临时资源的生命周期清理仍独立于普通删除预算。

listing 深度是裁剪边界，不是完整性检查：请求根深度为零，达到实际深度后正常以 EOF 结束。
该 EOF 仅覆盖所选深度，不能证明整棵树均已扫描。实际深度取请求和 provider 上限中更严格者；
省略请求深度不会取消 provider 上限。`with_list_limits(None)` 会取消全部 provider listing
预算，而不只是深度。需要更深扫描时，应增大 provider 深度并保留其他 listing 预算。

### 临时目录清理预算

除非构造时传入带有限上限的 cleanup control，否则临时清理初始没有专用上限（`None`，即无界）。registry
provider 自带的 control 初始为 `None`，可随时调整其共享配置。control 的 clone 共享同一配置，因此关联目录会共同受影响。
新建临时目录时会快照当前上限。普通 session 仍持有成功创建的目录且绑定 cleanup control 时，adapter 会在 `persist`、`keep`、显式
`cleanup` 和 `Drop` 前刷新 control，并更新本次生命周期操作的 native 目录上限。没有 cleanup control 时不执行 adapter 刷新。
更新 control 不会中断已经使用 native 快照的操作，native 内部清理重试
也不会重新读取共享 control。`None` 表示
native cleanup 无界。这些限制与普通递归删除预算互相独立。

恢复 session 有两种不同情况。如果 native 目录创建失败并保留 entry，恢复遵循 native 保留 entry 的逻辑；该 session
没有 adapter cleanup control，因此不会刷新 adapter 预算。如果 native 创建成功，但 adapter
无法投影生成目录的路径，cleanup-only session 仍持有 `LocalTempDirectory` 和绑定的共享 control 时，显式
`cleanup` 与尽力而为的 `Drop` 会在 native 尝试前刷新一次。此时 `persist`、`keep` 返回 `InvalidState`，
不会刷新上限。
显式 cleanup 会报告结果，`Drop` 仍是尽力而为；刷新不会中断正在执行的尝试，也不会改变 native 内部重试。

通过 registry 使用时，provider 自带的 control 初始为 `None`，可通过共享 control 调整。每个 provider 实例
固定为 Host 或 Rooted authority mode，且其所有 resolution 都使用该模式。provider clone 共享 control；独立构造的
provider 各自拥有隔离的 control。保留
`LocalFileSystemProvider::temp_cleanup_control()` 返回的 control，可调整其关联资源的清理预算，
包括之后创建的 resolution；provider clone 和 control clone 共享这份配置。
直接构造门面时，可把 control 传给 `LocalFileSystems::host_with_temp_cleanup` 或
`LocalFileSystems::rooted_with_id_and_temp_cleanup`；直接使用 SPI，则在创建 filesystem 前调用
`with_temp_cleanup_control`。control clone 共享更新；分别创建的 control 可以隔离不同目录的预算。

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
    FileSystemId::new("cleanup-guide-zh")?, root.path(), LocalResourcePolicy::standard(), control.clone(),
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

此可运行的测试/示例需要将 `tempfile` 加为开发依赖：
`cargo add --dev tempfile@3.27`。普通应用 binary 应使用 `cargo add tempfile@3.27`，
以便在测试构建之外也能使用该依赖。

保留临时句柄并检查显式 cleanup 错误，确认适合恢复后增大对应预算，再对同一句柄重试。系统不会
自动放宽预算。native 目录的 `Drop` cleanup 属于尽力而为，最多再尝试一次，使用的是此前应用到
该 native 句柄的上限。需要确定结果时应显式 cleanup；显式操作和 Drop 都不保证清理成功，也不
保证多个尝试共用一个总预算。调整预算不能恢复 source 所有权不确定时的清理权限。需要隔离的任务
应分别创建 control。

writer 和临时会话的打开遵循 `qubit-fs` 0.4 的 `OpenFailure` 契约。如果临时资源创建已开始，
随后创建失败且清理也失败，open failure 可以保留恢复会话。应保留该会话，先检查显式 cleanup
错误，再决定是否重试。更多说明见[核心恢复指南](https://github.com/qubit-ltd/rs-fs/blob/main/doc/user_guide.zh_CN.md)。

## 进阶用法

应用链接本 crate 后，`registry` feature 会向同步文件系统 inventory 提交一个采用
`LocalResourcePolicy::standard()` 有限资源上限的 host provider。仅在 Cargo 中声明依赖
不能保证 provider crate 进入最终二进制，需要显式链接：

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

rooted provider 持有已打开的原生 authority，必须由应用传入 root 和 policy 显式构造并注册。

在应用组装阶段注册本地 provider，解析经过校验的 `file:` URI：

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

如改用 `LocalFileSystemProvider::rooted(id, root, policy)` 注册 provider，它会在构造阶段打开给定的
原生 authority，并返回 `FsResult<LocalFileSystemProvider>`。后续 resolution 会复用已打开的
authority，不会重新打开配置的根路径。打开 authority 失败时构造函数返回错误，因此不会注册
provider，也不会让它进入后续 fallback。便捷的 `rooted` 构造函数使用带有 `file` alias 的
默认 `local-file` descriptor。
如果同一个 registry 需要多个 rooted authority，请改用
`rooted_with_descriptor`，并为每个 provider 使用不同的 descriptor ID。该构造函数会原样保留
调用方传入的 descriptor（包括 aliases），不会自动添加默认的 `file` alias。

例如，两个 rooted provider 可以解析同一个逻辑路径，同时保留各自的原生 authority 和 identity：

该 selection 示例需要将 SPI crate 作为直接依赖安装：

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

两个 resolution 的 canonical URI 都是 `file:///reports/summary.csv`：其中只有 provider
解码后的逻辑路径，不携带 rooted 原生 authority。因此，单独使用 canonical URI 无法恢复
rooted provider 或 filesystem identity。若要持久化或重放 rooted resolution，必须将
provider selection/descriptor 和 filesystem identity 一并保存。只把 canonical URI 交给 host
provider 重放时，会得到相同的 URI 和逻辑路径，但文件系统会变成 `local-host`，不会回到
原来的任一 rooted filesystem。

## 元数据保留

复制与临时资源持久化的元数据行为不同。下表说明本 provider 接受的请求和可观察保证；
未知或无法表达的字段不在契约内，但这不等于它们必然丢失。

| 策略 | Copy | 成功的 `persist`（文件和目录） |
| --- | --- | --- |
| `None` | 接受；不请求复制源元数据。 | 接受；不会清除已附着在移动源对象上的属性。 |
| `Portable` | 对能通过原生权限操作保留权限（Unix mode bits 和 Windows 文件 readonly 标志）的已发布项予以接受。单链接复制确实需要发布、但无法满足该请求时，会在写入目标前失败；确认 `Skip` 后不发布并成功。这不表示所有包含链接的递归复制都会被拒绝。 | 接受；成功的同文件系统 rename 会携带源对象权限（Unix mode bits；Windows 文件 readonly 标志）。 |
| `UserMetadata` | 在原生复制前以 `RequirementNotMet` 拒绝；本 provider 不支持用户元数据复制。 | 接受；不会写入或单独验证用户键值元数据。 |
| `ProviderNative` | 在原生复制前以 `RequirementNotMet` 拒绝；没有 provider 原生元数据复制契约。 | 接受；使用原生移动行为，不执行 provider 专属元数据操作。 |
| `All` | 在原生复制前以 `RequirementNotMet` 拒绝；无法表达全部元数据类别。 | 接受；使用原生移动行为，不承诺保留所有可观察字段。 |

Writer 元数据遵循另一套原生契约。Adapter 对已有目标的暂存替换使用
`LocalWriteMetadataPolicy::PreserveExisting`。首次创建只发布暂存文件的元数据，并遵循原生
继承规则；追加遵循原生写入行为。Unix 替换会保留 owner、权限和受支持的扩展元数据；Windows
Host 使用原生替换合并，Windows Rooted 保留可移植权限。该 writer 策略不会扩大上表中 copy
或临时资源 persist 的保证。

成功的 `persist` 中，Host 和 Rooted 文件及目录均通过原生 move/rename 路径发布。
overwrite 会用临时源替换旧目标，因此结果项采用源权限，旧目标属性随旧项移除。
原生移动无法执行时不会复制到新文件；跨设备或其他不支持的移动会作为发布失败返回。
`None` 不表示“移除权限”。

对于 copy，`Portable` 请求原生权限元数据，包括 Unix mode bits 和 Windows 文件 readonly 标志。单链接复制
确实需要发布但原生操作无法满足该请求时，会在写入目标前拒绝；确认 `Skip` 后不发生发布并成功。这条规则
不意味着所有包含链接的递归复制都会被拒绝。不承诺时间戳、owner、ACL、扩展属性或用户键值元数据。
对于 persist，成功 rename 会携带源权限；不保证时间戳、owner、ACL、扩展属性、用户元数据或
平台自动维护字段保持不变。移动目录会携带目录对象及其子项，不会逐项重写子项元数据。

元数据保留与 durability 无关。`PersistOutcome` 确认发布事实，不代表断电持久性或逐字段验收。
`CopyOutcome::metadata()` 报告 copy 声明的策略类别，不是逐字段验证。应用若依赖具体字段，
应检查目标。实现路径与依据见[适配器设计中的元数据契约](local_file_system_adapter_design.zh_CN.md#元数据契约)。

## 错误与诊断

原生操作失败会经由 `qubit-fs` 错误模型报告。host provider 和便捷的 `rooted` provider 使用默认
provider ID `local-file`；`rooted_with_descriptor` 使用传入的 descriptor ID。诊断时，应从已解析的
filesystem 读取实际 ID：`file_system.properties().info().provider_id()`。registry 的创建和解析错误由
`qubit-fs-registry` 返回。应检查返回错误，而非假设 URI 已被接受。

provider 会拒绝超出本地文件契约的配置：远程 authority、query、相对路径、非 `file` scheme、
options、非空的 `FileSystemConfig` metadata 和 credentials。识别 `file:` scheme 并解析 URI
结构后，provider 会先检查 options、metadata 和 credentials，再解码 provider 专属 URI path。
编码后的分隔符和 NUL 字节会被拒绝，避免它们改变逻辑层级。

错误类别取决于失败发生的阶段。非 `file` scheme 返回 `Unsupported`（错误 kind 为
`UnsupportedOperation`），因此使用 `FallbackPolicy::OnAbsence` 的 provider chain 可以继续尝试下一个
provider。识别为 `file` 后，URI 结构错误、远程 authority、query、options、credentials 或非法路径属于
invalid-configuration；`OnAbsence` 不会跳过这些失败。打开或组装选中的 filesystem，以及组装 resolution
失败，属于 initialization failure。`LocalFileSystemProvider::rooted` 和 `rooted_with_descriptor` 会在构造时
打开 rooted 原生 authority，并直接返回 `FsError`；若构造失败，就没有 provider 可注册或供后续 fallback 尝试。

Windows Host provider 的 `file:` URI 必须带绝对盘符路径，例如
`file:///C:/reports/summary.csv`；`file:///tmp/data` 等无盘符路径属于非法 Host 配置。
Rooted URI 则在已注册的 rooted authority 内解释。重放 Rooted resolution 时，应将 provider
selection 和 filesystem identity 与 canonical URI 一并保存。
Unix Host 的 `file:///reports/summary.csv` 会解析为逻辑路径 `/reports/summary.csv`，经 Host
重放时使用 `local-host` identity。Windows Host 的 `file:///C:/reports/summary.csv` 会解析为
`/C:/reports/summary.csv`，重放时仍保留盘符。Rooted provider 在 Unix 和 Windows 上都会把
`file:///reports/summary.csv` 解释为已注册根目录下的逻辑路径；URI 本身不包含该根目录或
Rooted filesystem identity。

只有显式的 `ProviderSelection::chain`、自动的 `ProviderSelection::auto()`，或经由 registry
默认 selection 的解析才会启用 fallback。`FileSystemConfig` 未设置 selection 时，
`FileSystemRegistry::resolve_config` 会从 URI scheme 派生 named selection；named selection
只选择一个 provider，不会自动 fallback。

native `PublicationIncomplete` 会映射为 `FsEffectState::PartiallyApplied`，并将底层 native
错误保留为 source。原因与副作用彼此独立：副作用状态描述命名空间进度，映射后的错误类别
在可用时遵循 native cause。

临时资源持久化将三项事实分开处理：native publication（`NotPublished`、`Published` 或
`Indeterminate`）、源资格（`Owned`、`CleanupRequired`、`Released` 或 `Indeterminate`），以及本次
调用对 namespace 的 effect。前两项组合成 `PersistFailureState`；native 提供的 effect 会被保留。
设计表中的 effect 仅在 native 没有提供 effect 时作为回退语义。例如，回归测试
`test_host_and_rooted_temp_persist_install_faults_retain_retry_ownership` 为 Host 和 Rooted 的临时
文件与目录注入目标安装失败：`creates_parent` 会留下父目录，请求目标仍未发布，原生源仍归调用方
所有且可重试。该状态为 `NotPublished`，而 native effect 是 `PartiallyApplied`，因为创建父目录
改变了 namespace。其中：

- `NotPublishedSourceIndeterminate` 表示本次调用没有发布目标，但不能安全变更或删除源，
  只能只读核查；
- `PublishedSourceIndeterminate` 表示目标已确认，但源权限不确定，应保留目标事实并核查源；
- `NotPublishedSourceCleanupRequired` 表示本次调用没有发布，只允许清理残留资源。

后续非法目标、被拒绝的重试或 cleanup 错误都不能恢复源所有权。在直接 adapter 边界，
被拒绝调用的目标 effect 为 `Unchanged`；门面也可能不再调用 provider，而是继续保留此前
published 的恢复状态和 `PersistFailure::publication_target()`。这份历史快照不表示本次
发生了新发布。`PublishedSourceRetained` 之后的 cleanup 只处理保留的原生 sandbox，
不回滚目标。应用应保留失败和临时句柄，直到状态允许 cleanup 或完成应用自己的只读核查。

原生 `persist` 和 `keep` 失败时，诊断文案会标明发布失败所在的 `LocalPersistStage`。
这段文字仅供诊断，不是供程序解析的接口；恢复决策应依据类型化的
`PersistFailureState` 和 effect state。原始 `LocalFileError` 仍是错误的直接 source。

## 排障

| 现象 | 检查项 |
| --- | --- |
| 无法使用 `LocalFileSystemProvider` | 启用 `registry` feature。 |
| `file:` URI 无法解析 | 确认它是绝对 URI、没有远程 authority 或 query，且未提供 options、非空 metadata 或 credentials。 |
| rooted 门面无法打开 | 确认原生根目录存在并能被进程打开。 |
| 路径不可用 | Host 要求绝对层级化 `qubit_fs::Path`；Rooted 接受绝对或相对路径，相对路径从虚拟工作目录（初始为 `/`）解析。门面返回的临时资源路径是绝对路径。 |

## 限制与最佳实践

- 能力支持取决于原生平台和文件系统。Linux 与 Windows 是 adapter 的常规行为测试平台；
  具体操作或文件系统仍可能无法满足 atomicity、durability 等请求级要求。`qubit-local-files`
  暂时不支持 FreeBSD 上的重要 copy、rename、暂存写入和临时发布路径。编译通过或某个孤立 API
  调用成功，都不能证明 FreeBSD 全面受支持。重新考虑支持前，需验证安全的 Host/Rooted
  no-replace 操作、记录 metadata 失败时 CI runner 的文件系统与挂载参数、解决 descriptor 耗尽后的
  cleanup 情况，并在明确声明的 FreeBSD 文件系统上通过相关原生测试与 doctest。详见
  [原生 FreeBSD 兼容性说明](https://github.com/qubit-ltd/rs-local-files/blob/main/doc/freebsd-compatibility.zh_CN.md)。
- 公共门面是同步的；本 crate 不提供异步本地文件系统门面。
- rooted containment 与原生文件系统行为属于 provider 边界；应保留 rooted 门面，而非在应用中反复拼接原生路径。
- 将 `file:` URI 视为仅本地输入。远程 authority 和 URI options 有意不作为该 provider 的配置通道。
- 如果需要 replay rooted resolution，应将 provider selection 和 filesystem identity 与 canonical URI 一起保存；URI 本身不能标识其保留的原生 authority。
- 列举时传入 `ListScope::Path(path)`。Rooted 文件系统使用
  `ListScope::Path(Path::root())` 表示保留的权限根；Unix Host 中它表示原生 `/`。
  Windows Host 不提供跨盘全局根：应选择原生盘符根（例如 `C:\`），经
  `host_path_to_logical` 转换后，将所得逻辑路径传入 `ListScope::Path`。
  `ListScope::Namespace` 会在 native I/O 前被拒绝。
- 本地 provider 为原生普通文件窗口声明 Conditional `RangeRead`。适配层在同一个已打开
  句柄上的 `LocalFileReader` 外层包装 `LimitInput`，不会重新打开路径。它在同一 native
  句柄上 seek 和读取，metadata 仍描述完整资源。资源打开后，零长度窗口不执行 seek，直接
  返回空；不存在的路径仍报错。EOF 或超出 EOF 的读取通常返回空，但原生 seek/read 错误仍会
  传播。超出有符号原生位置范围的偏移，只有在同一已打开句柄的 metadata 证明其位于 EOF
  或之后时才按空窗口处理。metadata 是打开时的观察，并发修改时不构成内容快照。自动前缀
  范围优化要求 Guaranteed 能力，因此本地 `read_prefix` 仍使用有界顺序消费。

## 延伸阅读

- [README](../README.zh_CN.md)
- [English user guide](user_guide.md)
- [English adapter design](local_file_system_adapter_design.md)
- [中文适配器设计](local_file_system_adapter_design.zh_CN.md)
- [API 文档](https://docs.rs/qubit-fs-local)
