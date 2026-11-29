# 删除文件改成进入系统回收站

## 问题描述 (Problem Description)

HiCodeer 的「移到回收站」在 OHOS 上没有真正实现：用户在工程面板删除文件后，文件不进系统文件管理器的回收站，也没有任何地方能找回。删除走的是 `trash` crate 的 freedesktop 后端，在这台设备上表现为把文件搬进应用 HOME 下的一处隐藏目录。

## 问题表现 (Symptoms)

- 删除后打开系统文件管理器，回收站里没有该项。
- 需要撤销时，`project_panel` 的撤销依赖 `Fs::restore`，但用户在系统侧找不到对应条目。
- 删除本身不报错，所以问题不会在界面上暴露，只是「删掉的东西找不回来」。

## 问题原因 (Root Cause)

`crates/fs/src/fs.rs:926` 的 `RealFs::trash` 调 `trash::delete_with_info`。这个 crate 按 `target_os` 选后端，OHOS 的 `target_os` 恰好是 `linux`，于是走 freedesktop 规范：写入 `$XDG_DATA_HOME/Trash` 或 `$HOME/.local/share/Trash`。这在本机等于写进应用数据区，和系统回收站毫无关系。

平台自己的回收站只有一条公开入口：`FileManagerServiceKit` 的 `fileManagerService.deleteToTrash(uri)`（API 17 起，`SystemCapability.FileManagement.FileManagerService.Core`，无需申请权限）。它只接受文档类 URI（`file://docs/...`）。

## 解决方案 (Solution)

### 一、新增能力插件

在 `openharmony-ability-hicodeer` 仓库新增一对：

- `crates/plugin-filetrash/src/lib.rs`：`FileTrashBridgePlugin`，ID `ohos.filetrash`，动作 `delete-to-trash`。请求只带绝对路径，响应带回回收站 URI。路径必须非空且为绝对路径，否则直接拒绝。
- `plugins/filetrash/`：ArkTS 侧把路径转成 `file://` URI，调用 `fileManagerService.deleteToTrash`。

URI 转换放在 ArkTS 而不是 Rust：平台只认文档类 URI，而 path→URI 的映射只有 ArkTS 侧有接口（`@ohos.file.fileuri`），桥接层因此只传路径。

### 二、kit 的实际模块名

`@kit.FileManagerServiceKit` 不是 NAPI 模块，它只是编译期聚合。真正的模块名写在 kit 定义里：

```
import fileManagerService from '@hms.filemanagement.fileManagerService';
```

所以 ArkTS 侧必须 `import { fileManagerService } from '@kit.FileManagerServiceKit'`（或直接导入 `@hms.filemanagement.fileManagerService`）。用 `@ohos.file.fileManagerService` 会在运行期加载失败——NMM 日志会显示它去找 `/system/lib64/module/file/libfilemanagerservice.z.so`，而正确路径在 `hms/filemanagement` 下。`@ohos.file.trash` 是另一套系统接口（`listFile`/`recover`/`completelyDelete`），仅文件管理器可用，不是这条链路。

本机 SDK 是 OpenHarmony 与 HMS 两套并置（`sdk/default/openharmony` 与 `sdk/default/hms`），HMS 那套自带 `@hms.filemanagement.fileManagerService.d.ts`，因此不需要手写类型声明。

### 三、fs 层分流

`crates/fs/src/fs.rs` 的 `trash` 增加 OHOS 分支：取进程级 `global_app()`，调 `FileTrashExt::move_to_trash`，再用返回值构造 `TrashedEntry`——`id` 存回收站 URI，`name` / `original_parent` 存删除前的路径，这样 `original_path_for_trash_id` 仍能给出原位。原 freedesktop 实现用 `#[cfg(not(target_env = "ohos"))]` 包住，既不改其它平台行为，也避免不可达代码警告。

## 修改文件 (Changed Files)

插件仓库：

- `crates/plugin-filetrash/Cargo.toml`：新增 crate 清单。
- `crates/plugin-filetrash/src/lib.rs`：桥接插件、请求/响应类型、路径校验、扩展 trait、契约单测。
- `plugins/filetrash/`：ArkTS 插件（`index.ets`、`FileTrashPlugin.ets`、`oh-package.json5`、`build-profile.json5`、`module.json5`、`hvigorfile.ts`、`BuildProfile.ets`、README、CHANGELOG）。
- `Cargo.toml` / `Cargo.lock`：登记新 crate。

HiCodeer 仓库：

- `crates/gpui_ohos/Cargo.toml`：新增 `openharmony-ability-plugin-filetrash` 依赖。
- `crates/gpui_ohos/src/ohos/platform.rs`：在 `register_plugins` 注册 `FileTrashBridgePlugin`。
- `crates/fs/Cargo.toml`：OHOS 专属依赖段，引入插件与 `openharmony-ability`。
- `crates/fs/src/fs.rs`：`trash` 的 OHOS 分支；freedesktop 分支加 `cfg(not(target_env = "ohos"))`。
- `hap/build-profile.json5`：登记 `plugin_filetrash` 模块（**本次未入库**，该文件里还有本机签名配置，需单独提交）。
- `hap/entry/oh-package.json5`、`hap/entry/oh-package-lock.json5`：entry 依赖新插件。
- `hap/entry/src/main/ets/entryability/EntryAbility.ets`：`LazyPlugin` 注册 `FileTrashPlugin`。

## 验证 (Verification)

- 插件单测：`cargo test -p openharmony-ability-plugin-filetrash --lib` → **3 passed**（NAPI 契约名、路径校验、响应透传）。
- 全量构建与烧机：插件先以本地副本接入时，`./script/bundle-ohos` 报 `=== HAP BUILD SUCCESSFUL ===`、`EXIT=0`；`./install-local.sh` 安装启动正常，启动日志里没有 `register_plugin(FileTrashBridgePlugin) failed`。
- 设备侧（用户实测确认）：在工程面板删除文件，文件出现在系统文件管理器的回收站里。
- **未验证**：插件已在远端 `158b938`，本仓库依赖改回 git 后，没有再跑过一次完整的 debug 构建（用户中止了 release 构建）。改动本身与验证过的版本一致，但「git 依赖 → 链接 → 打包」这一环没有实测。

## 遗留限制

- **恢复没有三方接口**：`@ohos.file.trash` 的 `recover` 是系统接口，需要 `ohos.permission.FILE_ACCESS_MANAGER`，仅文件管理器可用。因此 `project_panel` 对删除项的「撤销」在 OHOS 上不成立，`Fs::restore` 仍会失败。要支持撤销只能自建一份副本。
- 沙箱内路径（`file://com.hicodeer.edit/...`）不在文档类 URI 范围内，删除这类文件会被平台拒绝；工程都位于用户公共目录，实际不受影响。
- 未验证：一次选中多个文件批量删除时，系统回收站的接收顺序与失败回滚表现。
