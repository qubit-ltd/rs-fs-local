# Qubit FS Local Adapter 设计

> 状态：已批准的目标设计，已按最终版 `qubit-fs` 与
> `qubit-local-files` 0.6.0 公共边界复核。本文定义 `qubit-fs-local` 重构后的职责和映射
> 契约；实现与回归测试以本文定义的公共边界和映射契约为收敛目标。
>
> 适用于 `qubit-fs-local` 0.12.0（包版本 `0.12.0`）与 `qubit-fs` 0.4 · [English design](local_file_system_adapter_design.md) ·
> [用户手册](user_guide.zh_CN.md)

## 1. 定位

`qubit-fs-local` 是 `qubit-fs` 与 `qubit-local-files` 之间的薄适配层：

```text
qubit-fs FileSystem 门面
          │ FileSystemSpi
          ▼
LocalFileSystemSpi ──► LocalPathMapper / 路径投影
       │              ├─ LocalRandomAccessReader
       │              └─ LocalRangeReader
       └─► LocalTempResourceSpi ──► LocalTempCleanupControl
          │ native 操作与清理生命周期
          ▼
qubit-local-files 本地语义与平台实现
```

本 crate 不实现第二套本地文件系统算法。它只负责类型、路径、错误、结果和 session
之间的翻译。

## 2. 目标与非目标

目标：

1. 提供可直接使用的 local `FileSystem` 门面；
2. 实现 `qubit_fs::spi::FileSystemSpi`；
3. 将所有 native 业务逻辑委托给 `qubit-local-files`；
4. 准确声明 local configured filesystem 的 properties；
5. 把 local outcome 和部分成功状态无损映射到 provider-neutral 类型；
6. 可选集成 `qubit-fs-registry` 的 `file:` provider；
7. 不向普通应用暴露 operation SPI。

非目标：

- 实现 copy、walk、temp、publication、durability 或 root guard；
- 复制 Unix/Windows 条件分支；
- 重新校验门面已经保证的通用 request；
- 让 `qubit-local-files` 依赖 `qubit-fs`；
- 为 async API 包装 blocking local I/O；
- 在 adapter 中引入 runtime。

## 3. 依赖与命名

```rust
use qubit_local_files as native_files;
```

不为 `qubit-local-files` 类型增加 `Native` 前缀。三个层次通过完整路径区分：

```text
qubit_fs::FileSystem
qubit_fs_local::spi::LocalFileSystemSpi
qubit_local_files::LocalFileSystem
```

Host 与 rooted 不对应两套 SPI 类型。`LocalFileSystemSpi` 内部持有已配置的
`native_files::LocalFileSystem`，由 native instance 决定 namespace。

## 4. 普通调用入口

应用通过仅作为类型命名空间的空枚举 `LocalFileSystems` 的关联方法创建门面：

```rust
pub enum LocalFileSystems {}

impl LocalFileSystems {
    pub fn host(policy: LocalResourcePolicy) -> FsResult<FileSystem>;

    pub fn rooted(
        root: &Path,
        policy: LocalResourcePolicy,
    ) -> FsResult<FileSystem>;

    pub fn rooted_with_id(
        id: FileSystemId,
        root: &Path,
        policy: LocalResourcePolicy,
    ) -> FsResult<FileSystem>;
}
```

`rooted` 为该 configured instance 生成稳定到其生命周期结束的 identity；
`rooted_with_id` 供 registry、持久配置和测试显式指定 identity。Identity 不从可能含
敏感信息的 native path 文本直接派生，也不通过含义不清的可选参数传入。

常见使用：

<!-- fs-local-example: direct -->
```rust
fn main() -> Result<(), Box<dyn std::error::Error>> {
use qubit_fs::Path as LogicalPath;
use qubit_fs_local::LocalFileSystems;
use qubit_fs_local::LocalResourcePolicy;
use std::path::Path as NativePath;

let file_system = LocalFileSystems::rooted(
    NativePath::new("/data"),
    LocalResourcePolicy::standard(),
)?;
let path = LogicalPath::parse("/reports/summary.csv")?;
let _metadata = file_system.stat(&path)?;
    Ok(())
}
```

`LocalFileSystems` 只组织 factory，不包含文件算法。每个 factory 都要求显式 `LocalResourcePolicy`；
普通工作流使用 standard()；只有明确接受无界递归工作量时才选择 unbounded()。

## 5. SPI 实现

SPI 实现位于明确命名空间：

```rust
pub mod spi {
    pub struct LocalFileSystemSpi {
        native: native_files::LocalFileSystem,
        // configured local identity/codec data
    }
}
```

SPI 类型可以公开，便于 provider 开发与测试，但不在 crate 根部作为普通使用入口。

`LocalFileSystems::host` 和 `rooted` 都：

1. 构造 native filesystem/context；
2. 构造对应 SPI；
3. 调用 `FileSystem::from_spi`；
4. 返回已经校验 properties 快照的具体门面。

不返回 `Arc<dyn FileSystemSpi>`。

## 6. Properties

Local SPI 的 `properties()` 返回稳定、无 I/O 的 `ProviderProperties`，包括：

- `ProviderProperties::new` 中的 `FileSystemInfo`（configured `FileSystemId`、provider id
  和 `PathSemantics::Hierarchical`）；
- host-wide 或 rooted authority 描述；
- 从 native capability 映射出的 `FileSystemCapabilities`；
- 从平台和配置映射出的 `FileSystemLimits`；
- host/rooted namespace 对应的 `PathConstraints`；
- 经过安全校验的非敏感 diagnostics。

Capability 只声明当前平台和当前配置真正保证的语义。例如：

- no-replace atomic rename 只在 native 层证明支持时声明；
- rooted containment 只在使用可靠 descriptor/handle-relative 实现时声明；
- temp atomic persist 取决于同目录 staging 与 publication 能力；
- `SizeLimit::VariesByPath` 和 `SizeLimit::Unknown` 都保守映射为
  `FileSystemLimit::Unknown`，不使用猜测常量。

原生 `NAME_MAX`、`PATH_MAX` 等限制的单位和 authority 不等同于逻辑路径 UTF-8 文本长度，
百分号编码和非 UTF-8 文件名还会造成文本展开。因此 local provider 的
`max_path_text_bytes` 与 `max_component_text_bytes` 报告 `FileSystemLimit::Unknown`；它不
将 native 限制乘以猜测常量写入逻辑属性。解码后的路径仍由 codec、native 校验和操作系统
限制共同约束。

Host 使用 hierarchical、absolute logical path；Rooted 使用 hierarchical path，支持绝对和相对形式：

- host 使用 platform-defined canonical absolute form，不能依赖调用时 current
  working directory；Unix `/` 表示 native root，Windows 第一版使用
  `/<drive>:/...` 且不把 `/` 伪装成跨 drive 的全局 root；
- rooted logical `/` 表示已打开的 native root authority；绝对路径从该 authority 根开始，
  相对路径从初始为 `/` 的 native 虚拟工作目录解析；
- Host 的 absolute 形式由 `PathConstraints` 在 adapter I/O 前校验；Rooted 的词法归一化和
  越界拒绝委托 native resolver；
- platform prefix/drive 与 canonical native text 的转换限制由
  `LocalPaths`/`LocalPathCodec` 在同一无副作用阶段执行；
- 运行时 mount、device、symlink 或 reparse 状态不能伪装成静态
  `PathConstraints`。

Properties 构造完成后不能因某次调用结果而动态改变。

## 7. Path 映射

### 7.1 Codec ownership

Adapter 的私有 `path::local_path_mapper` 不包含平台算法，而是直接委托
`qubit-local-files` 的 codec 和 `LocalPaths`：

```text
qubit_fs::Path canonical component text
  → `path::local_path_mapper::{native,logical}`
  → native_files::path::LocalPaths / LocalPathCodec
  → OsStr / OsString
```

Unix raw byte、Windows UTF-16/WTF-8、canonical escape、separator、root 和 prefix
判定全部由 `qubit-local-files` 提供。Adapter 只组织逻辑 component 与 native
component/path 的组合。

路径转换实际集中在 `path::local_path_mapper` 的私有 free functions
`native` 与 `logical` 中。公共 `host_path_to_logical` 是 host native 路径进入门面的唯一
推荐入口；它要求绝对 native 路径，并保留非 UTF-8 与百分号编码，不通过 lossy display
文本。Codec 或路径校验错误由私有 `path::local_path_mapper` 映射为无副作用的
`FsError`。

### 7.2 Host filesystem

Host SPI 将 absolute hierarchical `qubit_fs::Path` 逐 component 转换为 native
absolute path：

- `local_path_mapper::native` 把 scope 与 logical component iterator 交给
  `native_files::path::LocalPaths::from_canonical_components`；
- native 层统一处理 component codec、separator、root、drive、prefix 和 NUL；
- Windows 第一版只接受 drive-absolute canonical form；UNC/remote authority 在没有
  独立 provider authority 映射前拒绝；
- 不接受依赖 current working directory 的 relative logical path。

### 7.3 Rooted filesystem

Rooted 模式将绝对路径的逻辑 root 映射到 native root；相对路径保留相对形式交给 native
resolver。组件 codec 仍交由 `native_files::path::LocalPaths::from_canonical_components`
（`Rooted` scope），随后调用已通过 `native_files::LocalFileSystem::rooted` 配置的统一 native
service。

Adapter 只执行 provider representation 转换；symlink/reparse containment、descriptor
traversal 和 race-sensitive 逻辑全部由 native 层完成。

### 7.4 多路径与返回路径

Copy、rename、persist 等多路径操作会在 metadata probe 或其他 native I/O 前转换本次调用涉及的
全部路径，因此后续路径转换失败时不会留下此前的副作用。对于 copy，先映射 options，再依次转换
source 和 target。

Provider 返回的 native entry/temp path 必须在离开 adapter 前通过
`native_files::path::LocalPaths::to_canonical_components`（传入对应 scope）编码回 canonical
component text，并构造
`qubit_fs::Path`。Native 诊断路径不能替换 provider-local identity，也不能进入
credential-free canonical URI。

## 8. 操作映射

每个 SPI 方法只执行“读取 request、调用 native、映射结果”：

| `qubit_fs::spi` | `qubit-local-files` |
| --- | --- |
| `StatRequest` | `metadata` |
| `ListRequest` | `LocalDirectoryWalker` 或直接目录 stream |
| `OpenReaderRequest` | `open_reader` |
| `OpenReaderRequest (open_random_access_reader)` | `LocalFileReader` + `LocalRandomAccessReader` |
| `OpenWriterRequest` | `LocalFileWriter` |
| `CreateDirectoryRequest` | `create_directory` |
| `DeleteFileRequest` | `delete_file` |
| `DeleteDirectoryRequest` | `delete_directory` |
| `CopyRequest` | 可选 `try_copy` → 统一 native `copy` |
| `RenameRequest` | `rename` |
| `CreateTempFileRequest` | `LocalTempFile` |
| `CreateTempDirectoryRequest` | `LocalTempDirectory` |

删除映射遵循 native 的类型契约：`delete_file` 遇到目录返回 `IsDirectory`，
`delete_directory` 遇到普通文件或最终符号链接返回 `NotDirectory`，且不删除该 entry。
递归删除已经移除条目后失败时，native `PublicationIncomplete` 通过
`LocalFileError::effect_state()` 映射为 `FsEffectState::PartiallyApplied`；底层原因仍由
`cause_kind()` 和 source 保留。普通错误没有足够副作用证据时 effect 为 `None`，adapter
不得把它推断成 `Unchanged`。

Adapter 不调用公开 options 的 `validate_against`，因为 SPI request 已代表完成的通用
preflight。Native 层仍可拒绝平台运行时条件。

所有 options conversion 集中在 `spi::local_options_mapper` 的私有 free functions 中。特别是
`WriteDisposition::{CreateNew, CreateOrReplace, Append}` 必须逐项映射到 native
disposition；只有 properties 声明 append 且 resolved atomicity 不是 `Required` 时
才能创建 native append writer。未知或不可表示的字段返回 contract error，不能静默
忽略。

### 8.1 随机读取器

`open_random_access_reader` 解析逻辑路径、映射读取选项（包括打开重试超时），打开一个
native reader，并将该 handle 保留在 `LocalRandomAccessReader` 中。每次 `read_at` 都使用此
handle，不会按路径重新打开。返回的长度和 metadata 是打开时观察到的结果。`qubit-fs` 门面
会按该长度裁剪请求，因此后续增长不会扩大本会话边界；截断可能产生短读。替换路径不会让已打开
的会话切换到新对象，但这不承诺并发写入时的一致性。

门面在调用 session 前检查范围溢出和 provider 资源上限；空 buffer 或裁剪为零的请求可以直接
返回而不调用 SPI。范围溢出属于门面的 `InvalidOptions`。非空请求由 SPI 使用
`SeekFrom::Start` seek 后从保留的 handle 读取；`error_mapper` 为 seek/read 错误保留
`Read` 操作、逻辑路径、provider 身份和 source。打开失败携带 `OpenReader` 上下文。不能将
native seek 错误描述为门面的范围校验错误。

参见[随机读取回归测试](../tests/local_random_access_reader_tests.rs)和
[SPI session 实现](../src/spi/local_random_access_reader.rs)。测试源码分别标明共享会话语义与
平台专属的路径替换、seek 错误用例；本设计文档不声称尚未执行的平台测试已经通过。

### 8.2 Copy fast path

Local SPI 的 `try_copy` 采用两阶段规则：

1. 在零副作用阶段先映射 options，再依次转换 source、target 路径；不可表达的
   options 会在路径转换之前拒绝；
2. 只有可完整表达时才调用已配置 native
   `LocalFileSystem` 实例的 `copy`。

结果映射如下：

```text
options 映射先执行。要求不可表达
  → SpiCopyFailure(RequirementNotMet, Unchanged, zero partial stats)

否则先转换 source，再转换 target；转换失败
  → SpiCopyFailure(InvalidPath, Unchanged, zero partial stats)

native copy 成功
  → CopyAttempt::Completed(mapped outcome)

native copy 已被调用且失败
  → SpiCopyFailure(mapped state + partial stats)
```

options 映射先执行；不可表达时返回 `RequirementNotMet`。否则依次转换 source、target，转换
失败返回 `InvalidPath`。两类失败都保留原始请求上下文、报告零部分统计和 `Unchanged`，且不会进入
native copy。不可表达的 options 可以在 codec、options classification 等确定无副作用的检查阶段被
拒绝；不得创建 staging、打开写 handle 或修改 namespace。local provider 不向门面
`Declined`，因此不会触发 facade stream fallback。一旦调用 native copy，任何
`LocalCopyFailure` 都是终止 failure，不能再按 I/O kind、`EXDEV` 或 `Unsupported` 转成
`Declined`。

Native local copy 内部使用流复制、clone 或跨设备 fallback，仍属于 provider-native
attempt。当前 `qubit-fs` 将 provider 已接管的这些原语统一表示为
`CopyMethod::Native`；“native”描述的是调用边界，不要求底层一定使用单次系统调用。
Adapter 仍按事实映射 atomicity、durability、metadata 和统计。

Native listing 返回的 path 已经属于请求的 namespace；Host 下层即使通过 alias 访问物理
目录，也不能在 adapter 中再次 canonicalize 或拼接物理前缀。Native copy 的 entry、byte、
depth 和 open-directory budgets 及其 `ResourceLimit`/partial stats 必须原样映射，不能为了
接受结果而放宽 provider contract。

`LocalCopyFailureState::{Unchanged, PartiallyPublished, Published, Indeterminate}` 与
partial stats 一一映射到 `SpiCopyFailure`。Native staging cleanup failure 保留为
typed source/安全 diagnostics，不能丢弃主 copy failure。只有至少一个条目被 skipped，且
完成的完整 `Skip` 至少有一项 skipped，且没有复制、发布、字节、覆盖或失败条目。它仍可能创建
目标父目录；此时没有发布目标条目，但发生了目录变化，因此 `unchanged()` 为 false。只有确认未变的
完整跳过才豁免请求的 atomicity；所有已确认的完整跳过均豁免 durability 和 metadata 保证。结果报告
实际保证与统计。

### 8.2 Rename primitive

`rename` 始终调用 native rename，不存在 copy+delete fallback。
`LocalRenameFailureState::{Unchanged, Renamed, Indeterminate}` 一一映射到
`SpiRenameFailure`。Native rename 完成但 parent durability 失败时必须保留
`Renamed`，不能压缩成普通 `FsError`。

## 9. Reader、writer 与 stream

### 9.1 Reader

Native reader 被包装为 `qubit_fs::spi::OpenedReader`：

- `OpenedFileInfo` 使用 properties 中的 `FileSystemId` 和请求对应的逻辑 `Path`；
- 只有 native open 已经取得 metadata 时才附带 snapshot；
- 不为补齐 metadata 额外执行 `stat`。

### 9.2 Writer

定义 adapter session：

```text
native_files::LocalFileWriter
  → qubit_fs_local::spi 内部 writer adapter
  → implements qubit_fs::spi::FileWriterSpi
```

映射必须保留：

- write/flush I/O error；
- actual publication method；
- actual atomicity 与 durability；
- `RetryableNotPublished`；
- `NotPublished`；
- `Published`；
- `Indeterminate`。

Adapter 不自行执行 rename、fsync 或 staging cleanup。

Writer options 选择 native `LocalWriteMetadataPolicy::PreserveExisting`。此策略只影响已有目标的
暂存替换：Unix 保留 owner、权限和受支持的扩展元数据；Windows Host 使用原生替换合并，Windows
Rooted 保留可移植权限。首次创建遵循原生继承规则并发布暂存元数据；追加则遵循原生写入行为。

### 9.3 Directory stream

Native lazy walker/stream 被包装为 `DirectoryStreamSpi`。Adapter 把每个 native entry
转换为 `DirEntry`，公开门面随后再次验证 namespace contract。

不把整个目录预加载进 `Vec`，不向上暴露 native continuation 或 directory handle。使用
`Subtree` 列举过滤时，`LocalFileSystemSpi` 通过 rooted path codec 将 canonical 逻辑 prefix 转为
原生相对路径，并配置 native walker 剪枝；stream 仍负责结果过滤和路径投影。深度和预算仍以原请求根
为准。原生条目预算统计实际观察到的条目，包括祖先及已遇到的兄弟条目；被剪掉的后代不计数。
被剪枝目录下的错误不会被观察到；已访问条目上的错误仍可能导致 stream 失败。

## 10. Temporary resource

Native temp handle 被 adapter session 持有，并实现 `TempResourceSpi`：

```text
LocalTempFile / LocalTempDirectory
  → local temp session adapter
  → OpenedTempFile / OpenedTempDirectory
  → TempFile / TempDirectory
```

公开 `TempFile` / `TempDirectory` 由 `FileSystem` 门面绑定，因此保留创建它的原始
filesystem 实例。Adapter 不重新调用 `LocalFileSystems::host()` 来伪造 owning
filesystem。

Host 模式委托 host native temp 入口；rooted 模式委托同一 native service
实例的 `create_temp_file` / `create_temp_directory`。Rooted session 持有 native rooted
temp handle，其
persist、cleanup 和 child 操作继续使用原 root authority，不能把 diagnostic host
path 当作 cleanup 权限。

Persist failure 分别报告三项事实：native publication 状态、native source 资格，以及本次调用
对 namespace 的 effect。前两项决定映射后的 `PersistFailureState`。native failure 提供 effect 时，
保留该 namespace effect；下表 `FsEffectState` 列仅适用于 native failure 没有提供 effect 的回退情形。
Publication 描述请求目标的发布状态；effect 还会计入同次调用造成的其他 namespace 变化。两者都
不代表此前调用的发布历史。

| Native publication | Native source | `qubit-fs` state | `FsEffectState` |
| --- | --- | --- | --- |
| `NotPublished` | `Owned` | `NotPublished` | `Unchanged` |
| `NotPublished` | `Released` | `NotPublishedSourceReleased` | `Unchanged` |
| `NotPublished` | `Indeterminate` | `NotPublishedSourceIndeterminate` | `Unchanged` |
| `NotPublished` | `CleanupRequired` | `NotPublishedSourceCleanupRequired` | `Unchanged` |
| `Published` | `CleanupRequired` | `PublishedSourceRetained` | `Applied` |
| `Published` | `Released` | `PublishedSourceReleased` | `Applied` |
| `Published` | `Indeterminate` | `PublishedSourceIndeterminate` | `Applied` |
| `Indeterminate` | 任意 | `Indeterminate` | `Indeterminate` |
| `Published` | `Owned` | 内部不变量违例，映射为 `Indeterminate` | `Indeterminate` |

目标未发布并不代表 namespace 没有变化。回归测试
`test_host_and_rooted_temp_persist_install_faults_retain_retry_ownership` 覆盖 Host 和 Rooted
下的临时文件与目录：启用 `creates_parent` 后，注入的目标安装失败会留下已创建的父目录，
请求目标未发布，而原生源仍归调用方所有且可重试。这些事实可以同时成立：publication 为
`NotPublished`，source 资格为 `Owned`，native failure 因父目录已创建而提供
`PartiallyApplied`。目标不存在，但 namespace 并非未变化。独立的复制截止时间回归
`test_copy_failure_maps_created_parent_without_published_target` 也检查了这一区分。

Adapter 先把原生错误持有的资源放回 session slot，再构造可移植错误。在直接 adapter
边界，非法重试被拒绝时，本次调用的目标 effect 为 `Unchanged`。门面可能不再调用 adapter，
而是继续返回此前的 published 恢复状态和 `publication_target`；这份历史快照不表示发生了
一次新发布。源资格不确定后，后续路径错误、cleanup 失败以及可移植异步门面的取消都不能
恢复源所有权。

`ResolvedPersistOptions` 只有 `overwrite` 和 `creates_parent` 会映射到
`LocalPersistOptions`；其他持久化要求不在 native persist 选项中伪造，native durability
使用 provider 明确声明的默认 requirement。

普通 `delete_file`/`delete_directory` 的预算不自动应用于 temporary session 的
`cleanup`、Drop 或 publication 失败后的 native 清理。cleanup 仍可能执行同步递归工作；
显式 cleanup 报告错误，Drop 是 best effort。适配层可通过独立共享 control 配置 native
临时目录清理上限；普通删除预算不代表全部生命周期操作的总配额。

Registry provider 构造时会创建初始为 `None`（无界）的共享 cleanup control，可随时调整。每个
provider 实例固定为 Host 或 Rooted authority mode，其所有 resolution 都使用该模式。使用 registry 时，可通过
`LocalFileSystemProvider::temp_cleanup_control()` 获取该 provider 共用的 control。provider 的
clone 和 control 的 clone 都共享同一配置；独立构造的 provider 各自拥有隔离的 control。直接创建 Host 或
Rooted 门面时，可将 control
传给 `LocalFileSystems::host_with_temp_cleanup` 或
`LocalFileSystems::rooted_with_id_and_temp_cleanup`；直接构造 SPI 时，在创建 `FileSystem` 前调用
`with_temp_cleanup_control`。

临时目录 cleanup 使用 native 层独立于普通 `delete_file`/`delete_directory` 的上限。
`LocalTempCleanupControl` 的 clone 共享配置，关联的 adapter 目录也共用该 control；`None` 表示
native cleanup 无界。构造时未提供 cleanup control 就不设置专用清理上限；提供 control 时，其共享配置可调整。
adapter 创建临时目录时会快照当前上限。普通 session 仍持有成功创建的目录且绑定 cleanup control 时，会在
`persist`、`keep`、显式 `cleanup` 和 `Drop` 前刷新上限，并更新本次生命周期操作的 native 上限。没有 cleanup control 时不刷新。更新 control
不会中断已经使用 native 快照的操作，native 内部清理重试也不会重新读取共享 control。投影失败的 cleanup-only
session 可能没有绑定 cleanup control。只有仍持有 native 目录且绑定了 control 的 session 才会刷新；并且仅在显式
`cleanup` 或 session 的 `Drop` 前刷新。被拒绝的 `persist`、`keep` 返回 `InvalidState`，不会刷新。
显式 cleanup 失败后，只要源所有权仍可确认，就能在调整 control 后
保留同一句柄重试。若源所有权已不确定，调整预算不能恢复 cleanup 权限。native `Drop` cleanup
属于尽力而为，最多再尝试一次；它不保证清理成功，也不保证此前显式尝试与 Drop 共用一个总预算。
详见[中文版用户指南的临时目录清理预算](user_guide.zh_CN.md#临时目录清理预算)。

恢复有两种不同情况。若 native 目录创建失败并保留 entry，恢复会遵循 native 保留 entry 的逻辑；该 session 没有关联 adapter
cleanup control，因此不会刷新 adapter 预算。若 native 创建成功但 adapter 无法投影生成目录的路径，
cleanup-only session 会持有生成的 `LocalTempDirectory`，但可能没有绑定的共享 control。此时 `persist`、`keep` 会返回
`InvalidState`，不会刷新上限。只有 native 目录和绑定的 cleanup control 都仍存在时，显式 `cleanup` 和 session `Drop` 才会刷新：
`cleanup` 在 native 清理尝试前刷新；`Drop` 在 native owner 尽力而为的清理前刷新一次。
刷新不会中断正在执行的尝试，也不会改变 native 内部重试。

listing 到达所选深度后会正常结束，该 EOF 不表示更深层级也已完整扫描。

源资格不确定而目标事实明确时，必须使用对应的 `*SourceIndeterminate` 状态并保留已知
目标 effect。未来未知变体及无效的 `Published` + `Owned` 组合保守映射为整体
`Indeterminate`。

## 11. 异步边界

本轮 local adapter 只实现同步 `FileSystemSpi`。在 `qubit-local-files` 提供真正的
nonblocking/async 本地原语之前：

- 不实现 `AsyncFileSystemSpi`；
- 不用 `async fn`、boxed future 或 runtime task 包装 blocking `std::fs` I/O；
- registry feature 不把同步 local provider 自动注册成异步 provider；
- testkit 只对同步 local facade 运行 provider contract suite。

这不影响 `qubit-fs` 的 `AsyncCopyOperation` 契约；它由真正实现
`AsyncFileSystemSpi` 的 provider 验证。

## 12. Error 映射

错误映射集中在 `spi/error_mapper.rs` 的私有 free functions 中，不把 mapper 暴露为应用 API。
原生 `persist` 和 `keep` 失败的诊断文案会包含对应的 `LocalPersistStage`。文案仅用于诊断，
不是供程序解析的接口；恢复应依据类型化的 state/effect，原始 `LocalFileError` 仍是直接 source。
copy failure 则保留 typed `LocalCopyFailure` source。`map` 与 `map_without_path` 根据 adapter
descriptor 添加 provider ID 和可用的逻辑请求上下文，不从 native path 推导 identity。host 与
rooted SPI 共享这组映射函数。

映射规则：

- native `cause_kind()` 对 `InvalidPath`、`InvalidOptions`、`InvalidState`、`NotDirectory`、
  `IsDirectory` 和 `TypeConflict` 优先；其他 cause 在有 typed I/O source 时使用其
  `std::io::ErrorKind`，否则回退 native kind。无 cause 时 `PublicationIncomplete` 映射为 `Io`，
  `Indeterminate` 保持 `Indeterminate`；`PathCodec` 失败保持 `InvalidPath`；
- `InvalidPath`/`InvalidOptions` 与 `NotDirectory`/`IsDirectory` 保持各自分类，不折叠为
  `Conflict` 或普通 I/O；
- public operation、source path 和 target path 取自 request；provider id 使用 adapter
  属性声明的 provider descriptor（host 默认是 `local-file`，rooted provider 可使用
  自定义 descriptor identity）；
- native path 仅在确认不会越过安全边界时进入 message；
- `std::io::Error` 保留为 source，不自动格式化；copy 的 typed failure 保留为
  `LocalCopyFailure` source，因此 staging path 与 cleanup error 可通过 typed source 诊断；
- native requirement failure 映射为 `RequirementNotMet`；
- native indeterminate 映射为 `Indeterminate`；
- `effect_state()` 独立映射已知的 `FsEffectState`，不能覆盖错误分类；
- adapter 自身产生不可能状态时使用 `ProviderContractViolation`，不伪装成 I/O。

门面会补齐并规范化通用上下文，adapter 不伪造其他 provider identity。

Cleanup error 描述本次调用的效果。若 cleanup 已移除 Owned 源资源，随后释放私有 sandbox
失败，错误会报告 `PartiallyApplied` 并保留 sandbox-pending 恢复状态。只释放 sandbox 的后续重试
会报告本次自身效果，不会再次声称移除了源。显式 cleanup error 保留资源句柄；源所有权明确时，
调用方可调整 cleanup control 后重试。

## 13. Registry 集成

`registry` feature 提供 `LocalFileSystemProvider`。它负责：

- 声明默认的 canonical `local-file` provider identity，并注册 `file` scheme alias；
- `rooted` 使用上述默认 descriptor；`rooted_with_descriptor` 原样保留调用方 descriptor
  及其 aliases，不自动添加 `file` alias；rooted authority 在 provider 构造阶段打开，打开
  失败时不会产生可注册或参与 fallback 的 provider；
- 从受控 `ConnectionUri` 配置边界读取原始输入；
- 对非 `file` scheme 直接返回 `ProviderFailureKind::Unsupported`，其错误 kind 为
  `FsErrorKind::UnsupportedOperation`；在 `FallbackPolicy::OnAbsence` 下，registry
  可以继续尝试后续 provider；
- 接受无 authority 或空 authority 的 `file:` URI；
- 拒绝 remote authority、未支持 query、options、非空 `FileSystemConfig` metadata 和 credential；
- 检查非 `file` scheme 并解析 URI 结构后，在解码 provider 专属 URI path 前拒绝 options、metadata 和 credential；
- provider-specific 解码 URI path；
- 将等价的绝对 `file:` 输入重新编码为唯一的 canonical URI（空 authority、规范化
  percent escape）；
- 根据配置选择 host 或 rooted filesystem；
- rooted provider 在构造阶段打开并保留 descriptor-backed authority，resolution 只 clone
  已打开的 `FileSystem`；
- 在凭据/敏感 query 已被移除后构造 canonical `Uri`；
- 返回具体 `FileSystemResolution`。

Provider 返回的是 `FileSystem` 门面，不是 `Arc<dyn FileSystem>` 或 operation SPI。

Host URI 解码会在创建 resolution 前检查路径能否由本机表示。Windows Host `file:` URI 必须
包含绝对盘符路径，例如 `file:///C:/reports/summary.csv`；`file:///tmp/data` 等无盘符路径非法。
Rooted URI 在注册 authority 内解码。Canonical URI 不包含 Rooted authority 或其 identity，重放时
必须同时保存 provider selection 和 filesystem identity。
Unix Host 的 `file:///reports/summary.csv` 解码为 `/reports/summary.csv`，通过 Host 重放时使用
`local-host` filesystem identity。Windows Host 的 `file:///C:/reports/summary.csv` 解码为
`/C:/reports/summary.csv`，重放时保留盘符。两种平台下，Rooted provider 都会把
`file:///reports/summary.csv` 解码到已注册 authority 内；canonical URI 不携带 authority 或
Rooted identity。

非 `file` 请求属于 provider 不适用的情况，返回 `Unsupported`，因此可以在
`OnAbsence` fallback chain 中交给其他 provider。已经识别为 `file` 的请求如果包含
remote authority、query、options、credentials 或非法路径，则返回
`InvalidConfiguration`（或对应的 `InitializationFailed`），不能借助 `OnAbsence`
跳过；rooted authority 无法打开也会终止解析。
配置中的非空 metadata 与 options、credentials 一样会在 provider-specific path 解码前拒绝。

Fallback 只由显式的 `chain`、`Auto` 或 registry 默认 selection 提供。`FileSystemConfig` 未
设置 selection 时，registry 会从 URI scheme 派生 `Named` selection；该 selection 只调用一个
provider，不会自动 fallback。

Rooted provider 的 native authority 不写入 canonical URI。比如两个 provider 分别保留
`/srv/tenant-a` 和 `/srv/tenant-b`，都将 URI `file:///reports/summary.csv` 解码为逻辑
路径 `/reports/summary.csv`，并返回相同的 canonical URI；它们的 provider descriptor 和
`FileSystemId` 仍然不同。canonical URI 只表示 provider 解码后的路径，不能单独恢复
rooted authority 或 filesystem identity。

因此，持久化或 replay rooted resolution 时必须同时保存 provider selection/descriptor
和 filesystem identity；只 replay canonical URI 会按当时选择的 provider 重新解析。若
使用默认 host provider replay，它会得到相同 URI 和逻辑路径，但得到的是 `local-host`
identity，不能回到原来的 rooted filesystem。

Registry feature 只增加配置/解析适配，不把 registry 依赖带入默认 native 使用路径。
它还会向同步文件系统 inventory 提交一个进程 host provider，工厂使用有限的
`LocalResourcePolicy::standard()` 上限。rooted provider 持有应用提供的 authority，仍须显式
注册。应用必须链接本 crate，才能在最终二进制中包含其 inventory 提交。

## 14. 平台边界

生产 adapter 源码不应包含 copy、walk、root containment、symlink、publication 或
durability 的 `cfg(unix)` / `cfg(windows)` 分支。Linux 与 Windows 是 adapter 常规行为测试平台；
atomicity 和 durability 仍取决于原生操作及文件系统。原生 crate 暂时不支持 FreeBSD 上重要的
copy、rename、暂存写入和临时发布路径。只有验证安全的 Host/Rooted no-replace 原语、记录 metadata
失败时的文件系统与挂载信息、解决 descriptor 耗尽后的 cleanup，并在声明的 FreeBSD 文件系统上
通过相关 native 测试和 doctest 后，才能重新考虑支持。详见[原生 FreeBSD 兼容性说明](https://github.com/qubit-ltd/rs-local-files/blob/main/doc/freebsd-compatibility.zh_CN.md)。

允许的少量平台差异仅限 representation adapter，例如选择已由
`qubit-local-files` 提供的 path codec。只要出现操作系统业务判断，就应下沉到
`qubit-local-files`。

## 15. 模块组织

```text
src/
├── constants.rs
├── local_copy_resource_limits.rs
├── local_delete_resource_limits.rs
├── local_directory_reopen_policy.rs
├── local_file_systems.rs
├── local_list_resource_limits.rs
├── local_resource_policy.rs
├── local_temp_cleanup_control.rs
├── local_temp_cleanup_resource_limits.rs
├── spi/
│   ├── local_file_system_spi.rs
│   ├── local_options_mapper.rs
│   ├── local_outcome_mapper.rs
│   ├── local_file_writer_spi.rs
│   ├── local_directory_stream_spi.rs
│   ├── local_range_reader.rs
│   ├── local_temp_resource_spi.rs
│   ├── local_temp_path_projection.rs
│   └── error_mapper.rs
├── path/
│   └── local_path_mapper.rs
└── registry/
    ├── local_file_system_provider.rs
    └── local_file_uri_path.rs
```

当前实现只有一个 `LocalFileSystemSpi`；Host/rooted 由其持有的 native scope 区分，
没有 `rooted_local_file_system_spi.rs`。共享转换逻辑进入实际的私有 mapper/session 模块，
不能合并回一个包含平台算法的巨大 adapter 文件。

## 16. 验证策略

测试分三层：

1. Mapping tests

   使用 fake native outcome/error 验证 request、metadata、outcome 和 failure state
   一一映射。

2. Adapter integration tests

   验证 host/rooted factory 返回 `FileSystem`，opened/temp handle 保留正确
   filesystem identity，properties 快照包含正确的 provider、identity、capability、limit
   和 path constraint，registry 返回 concrete resolution。

   另外覆盖全部输入路径转换发生在 I/O 前、不可表达 copy 的零副作用终止失败、native copy
   failure 不 fallback、copy/rename typed state 与 partial stats 无损映射，以及
   rooted temp 在 root 诊断路径变化后仍使用原 authority。

3. Provider contract tests

   使用 `qubit-fs-testkit::FileSystemContractSuite` 通过公开门面运行完整适用契约。

平台安全算法不在本 crate 重复测试；它们由 `qubit-local-files` 测试。本 crate 只验证
没有因转换丢失其语义。`fuzz/fuzz_targets/registry_uri_resolution.rs` 将输入限制为
4096 字节，在不修改文件系统的条件下验证 URI resolution。

## 标准预算与显式覆盖

`LocalResourcePolicy::standard()` 不执行 I/O，并为每次操作设置下表中的有限上限。
它是显式构造方法，不提供隐式 `Default` 实现。

| 操作 | 深度 | 条目数 | 字节预算 | 打开的目录数 | 期限 |
| --- | --- | --- | --- | --- | --- |
| list | 64 | 100,000 | 16 MiB 路径／名称文本 | 32 | 30 秒 |
| copy | 64 | 100,000 | 1 GiB payload | 32 | 30 秒 |
| delete | 64 | 100,000 | 16 MiB 待处理路径文本 | 不单独配置 | 30 秒 |

用 `with_list_limits(Some(...))`、`with_copy_limits(Some(...))` 或
`with_delete_limits(Some(...))` 覆盖对应领域；传入 `None` 表示显式取消该领域的上限，
不改变其他操作预算。期限采用协作式检查，不能打断阻塞的原生调用；预算不等于进程 RSS
上限，也不是并发请求的累计配额。临时资源的生命周期清理仍独立于普通删除预算。

writer 和临时会话的打开遵循 `qubit-fs` 0.4 的 `OpenFailure` 契约。应保留恢复会话与显式清理
错误，具体见[核心恢复指南](https://github.com/qubit-ltd/rs-fs/blob/main/doc/user_guide.zh_CN.md)。

本地 provider 为原生普通文件窗口声明 Conditional `RangeRead`。适配层在同一个已打开
句柄上的 `LocalFileReader` 外层包装 `LimitInput`，不会重新打开路径。它在同一 native
句柄上 seek 和读取，metadata 仍描述完整资源。资源打开后，零长度窗口不执行 seek，直接
返回空；不存在的路径仍报错。EOF 或超出 EOF 的读取通常返回空，但原生 seek/read 错误仍会
传播。超出有符号原生位置范围的偏移，只有在同一已打开句柄的 metadata 证明其位于 EOF
或之后时才按空窗口处理。metadata 是打开时的观察，并发修改时不构成内容快照。自动前缀
范围优化要求 Guaranteed 能力，因此本地 `read_prefix` 仍使用有界顺序消费。

## 元数据契约

公开策略矩阵见[用户指南](user_guide.zh_CN.md#元数据保留)。Adapter 将 copy 的 `None`
映射为 native `None`，将 `Portable` 映射为 native `Permissions`；`UserMetadata`、
`ProviderNative` 和 `All` 在原生复制前返回 `RequirementNotMet`。权限是当前明确支持的唯一
copy 元数据类别；本 crate 的 portable copy 回归断言 Unix mode bits。

| 策略 | Copy adapter | Persist adapter／原生行为 |
| --- | --- | --- |
| `None` | 接受；native `None`。 | 接受；不清除属性。 |
| `Portable` | 对能通过原生权限操作保留权限（Unix mode bits 和 Windows 文件 readonly 标志）的已发布项予以接受。单链接复制确实需要发布但无法满足请求时，会在写入目标前失败；确认 `Skip` 后不发布并成功。这不表示所有包含链接的递归复制都会被拒绝。 | 接受；同一对象 rename 携带源权限（Unix mode bits 和 Windows 文件 readonly 标志）。 |
| `UserMetadata` | 原生复制前返回 `RequirementNotMet`。 | 接受；没有用户元数据 setter 或验收。 |
| `ProviderNative` | 原生复制前返回 `RequirementNotMet`。 | 接受；没有 provider 专属元数据操作。 |
| `All` | 原生复制前返回 `RequirementNotMet`。 | 接受；不代表保留所有字段。 |

Persist 的 `local_temp_resource_spi::persist_options` 只映射 overwrite 和 parent 创建选项，
native persist API 没有元数据策略 setter。Facade 接受五种策略值，行为测试覆盖每种策略下的
Host／Rooted × 文件／目录。成功发布移动同一临时对象：Host 文件使用
`move_file_without_replacing` 或 `replace_file`；Rooted 文件使用原生 rename 或
rename-without-replacement；目录使用原生 rename，不存在复制降级。overwrite 替换旧目标项，
旧目标属性不会成为发布源的属性。测试核验 payload、源路径消失、目标回报，以及文件和目录的
Unix 源 mode；overwrite 测试证明不同目标 mode 会由源 mode 替代。

因此 persist 策略值可接受，但不改变原生发布。成功 rename 因移动同一对象而携带源权限；
`None` 不请求清除属性。Adapter 不承诺时间戳、owner、ACL、扩展属性或用户元数据保持不变，
outcome 也没有逐字段验收回执。native move 失败继续保留现有发布失败与恢复状态；不能仅因
adapter 没有对应 setter 就拒绝某个类别。元数据行为不代表 durability。权限操作具有平台差异，
当前测试断言 Unix mode，并在 Windows 断言文件 readonly 标志。Windows 目录用例检查子文件
readonly 标志，不把目录 readonly 当作 ACL 代理；不能从 `Portable` 推断其他字段也会保留。
