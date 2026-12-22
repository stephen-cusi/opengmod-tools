# Android 集成指南（opengmod-android-ffi）

本文档说明如何通过 `crates/opengmod-android-ffi` 提供的 C11 ABI / JSON-RPC 接口或本地回环 IPC，在不重构现有启动器的前提下将 `opengmod-core` 与 `opengmod-steam` 能力接入 `D:\dev\srceng-launcher_cn`。

当前 crate 采用纯 Rust 实现（`crate-type = ["cdylib", "rlib"]`），零 Tauri 依赖，零 Windows 强依赖，支持独立交叉编译到 `aarch64-linux-android` 与 `armv7-linux-androideabi`。

## 1. C ABI 契约

头文件：[opengmod_tools.h](../include/opengmod_tools.h)，当前 ABI 版本：`OGM_ABI_VERSION = 1`。

### 导出函数

| 函数 | 说明 |
| --- | --- |
| `ogm_handle_t* ogm_init(const char* config_json)` | 创建运行上下文；`config_json` 可为 `NULL` 或空串（使用默认配置），非空时必须为 UTF-8 JSON 对象。 |
| `ogm_handle_t* ogm_init_with_callbacks(const char* config_json, const ogm_platform_callbacks_t* callbacks)` | 创建上下文并注册宿主平台回调（按值复制结构体）。 |
| `void ogm_set_callbacks(ogm_handle_t* handle, const ogm_platform_callbacks_t* callbacks)` | 动态替换或清空（传 `NULL`）平台回调。 |
| `void ogm_free(ogm_handle_t* handle)` | 释放上下文，传 `NULL` 安全；调用期间不得有其他线程正在使用该句柄。 |
| `char* ogm_call_json(ogm_handle_t* handle, const char* method, const char* params_json)` | 执行 JSON-RPC 方法并返回堆分配 UTF-8 JSON 信封，调用方必须使用 `ogm_string_free` 释放。 |
| `void ogm_string_free(char* ptr)` | 释放 `ogm_call_json` 返回的字符串，传 `NULL` 安全。 |
| `const char* ogm_version(void)` | 返回静态生命周期的版本字符串（如 `"0.1.0"`），禁止传给 `ogm_string_free`。 |

### 统一 JSON 信封

成功：

```json
{ "ok": true, "data": { ... } }
```

失败：

```json
{ "ok": false, "error": { "code": "METHOD_NOT_FOUND", "message": "..." } }
```

常见错误码：`NULL_HANDLE`、`INVALID_METHOD`、`INVALID_UTF8`、`INVALID_PARAMS`、`METHOD_NOT_FOUND`、`LOCK_POISONED`、`PANIC`、`INTERNAL_ERROR`。

### 已暴露方法

| 方法名 | 说明 |
| --- | --- |
| `version` | 返回 `version`、`abi_version`、`crate_name`、`target_arch`、`target_os`。 |
| `ping` | 连通性测试，原样回显可选字段 `echo`。 |
| `capabilities.get` | 返回平台能力（`ntfs_junctions`、`symlinks`、`gma_conflict_model: "per_path"`、`steam_login_gate: true`、`vac_supported: false`、`min_android_sdk: 24`、`supported_android_abis`、`platform_callbacks` 注册状态）。 |
| `game.build_launch_args` | 按 `opengmod-core` 与 `ValveActivity2` 规则构造启动参数数组及 `command_line`（未显式传空 `branch` 时默认携带 `-branch dev`）。 |
| `workshop.parse_input` | 解析工坊 ID、物品 URL、合集 URL 及批量文本，去重并返回 `{ ids, count, invalid_tokens }`。 |
| `steam.status` | 诚实返回登录门控状态：未登录时固定为 `logged_in: false`、`state: "login_required"`、`vac_supported: false`。仅回显 `127.0.0.1` / `localhost` / `[::1]` 回环 IPC 地址。 |

### 平台回调结构体 `ogm_platform_callbacks_t`

所有回调均可选（可为 `NULL`），未注册时诚实报告不可用，不伪造成功：

- `open_browser(user_data, url)`：打开系统浏览器完成登录或说明页跳转。
- `store_secret(user_data, key, data, len)`：将 refresh token 等密钥字节存入 Android Keystore（禁止传明文密码）。
- `load_secret(user_data, key, out_data, out_len)`：读取密钥字节；若同时提供 `free_secret_buffer`，Rust 复制完字节后会立即调用其释放缓冲。
- `delete_secret(user_data, key)`：删除已保存密钥。
- `move_to_trash(user_data, path)`：移至回收站；Android 外部存储无通用回收站时返回非零。
- `log_callback(user_data, level, tag, message)`：转发 `OGM_LOG_*` 日志至 `android.util.Log`。

### 安全性与 Panic 说明

- 所有 `extern "C"` 入口均包含空指针校验、UTF-8 校验及 `std::panic::catch_unwind`。
- 注意工作区 `Cargo.toml` 的 `[profile.release]` 配置了 `panic = "abort"`；Release 产物中若发生 panic 会直接中止进程，因此 FFI 层所有解析与派发路径均避免使用会 panic 的调用。
- `OgmHandle` 内部使用 `Mutex` 保护可变状态，支持多线程并发调用 `ogm_call_json`。

## 2. `srceng-launcher_cn` 集成点

参考实现见 [OpenGModToolsBridge.kt](../kotlin/OpenGModToolsBridge.kt)（仅作为接口规范放在本仓库，不直接修改 `D:\dev\srceng-launcher_cn`）。

### 包结构与运行边界

- `applicationId` / `namespace`：`com.valvesoftware.source`，`minSdk = 24`，`targetSdk = 29`，`compileSdk = 35`。
- 启动器、设置、更新、主题及 `ValveActivity2` 保持 Kotlin（推荐桥梁包名 `me.nillerusr.opengmod`）；`src/org/libsdl/` 下的 SDL 2.0.17 兼容层保持 Java。
- `ValveActivity2.initNatives` 必须保留 `APP_LIB_PATH = applicationInfo.nativeLibraryDir`；所有原生引擎模块（`libSDL2.so`、`liblauncher.so`、`libfilesystem_stdio.so`）与未来的 `libopengmod_android_ffi.so` 均属于 APK 库，不得从外部游戏数据目录加载。

### 原生库打包与 ABI

- 保留 `build.gradle.kts` 中的 `jniLibs.useLegacyPackaging = true`，确保系统将 `.so` 解压到 `nativeLibraryDir`，否则 `APP_LIB_PATH` 可能无效。
- 必须同时提供 `lib/arm64-v8a/` 与 `lib/armeabi-v7a/` 两个 ABI 的完整匹配 `.so` 集合。
- 打包后使用 `aapt dump badging` 检查双 ABI 声明，并确认 APK 内同时包含 `libSDL2.so`、`liblauncher.so`、`libfilesystem_stdio.so`（以及启用 FFI 后的 `libopengmod_android_ffi.so`）。

### SharedPreferences、文件系统与 GMA 冲突模型

- 非敏感设置（如 `gamepath`、默认分支 `ogm_branch`）继续使用 `"mod"` `SharedPreferences`。
- 密钥（如 Steam refresh token）不得写入 `"mod"` 明文偏好，必须经由 Keystore 封装的 `store_secret` / `load_secret` / `delete_secret` 管理。
- Android 无 NTFS Junction，调用方应通过 `capabilities.get` 检查 `ntfs_junctions: false`，不要在 Android 上创建 Windows 重解析点。
- GMA 解压继续保留 `GmaArchive.extract(destination, selectedPaths, overwritePaths, skippedPaths, progress)` 的逐路径冲突决策模型，禁止退化为单一全局覆盖开关。

### Md3Theme 与窗口/返回行为

- `srceng-launcher_cn` 使用手写单例主题引擎 `Md3Theme`，不存在 `themes.xml`。所有 Activity 遵循 `Md3Theme.applyBeforeOnCreate(this)` -> `super.onCreate` -> `setContentView` -> `Md3Theme.applyAfterSetContentView(this)`。
- 所有 `AlertDialog` 必须经过 `Md3Theme.applyDialog`；在 `SDLActivity`（`@android:style/Theme.NoTitleBar.Fullscreen`）下弹出对话框时，必须使用 `MaterialAlertDialogBuilder(ContextThemeWrapper(activity, R.style.SrcEng_MD3))` 并对自建子视图使用同一个 themed context。
- `minSdk = 24` 下禁止向基础 `values` 样式添加 `android:windowLightNavigationBar`（需 API 27+），继续使用 `Md3Theme` 的运行时版本判断。
- 集成新页面时调用 `PredictiveBackController.sync()` 与 `release()`，兼容 API 33+ 预测性返回和低版本返回键行为。

### 多语言、Lint 与签名

- 向 `res/values/strings.xml` 新增任何字符串资源时，必须同步翻译全部 9 个语言目录：`values-zh-rCN`、`values-zh-rTW`、`values-en`（默认）、`values-ru`、`values-ja`、`values-ko`、`values-fr`、`values-de`、`values-es`，否则 `MissingTranslation` lint 错误会导致 Release 构建失败。
- 新代码不得引入新的 lint 错误；Release APK 必须使用仓库专用 `release.keystore` 签名并校验指纹，严禁使用 Debug 证书。

## 3. 登录门控、回环 IPC 与非 VAC 边界

- **登录门控**：未登录 Steam 账号时，所有在线能力（工坊下载、在线资料、服务器查询、票据请求）必须返回 `login_required`；禁止伪造在线数据或静默降级。
- **本地回环 IPC**：若通过 `OpenGModIpcClient` 连接 `opengmod-steam` 的 HTTP/JSON 服务，服务端仅允许绑定 `127.0.0.1:0` 随机端口并启用每启动随机 Bearer Token（严禁绑定 `0.0.0.0`）。客户端构造时强制校验 `InetAddress.isLoopbackAddress`，防止 token 外泄。
- **VAC 诚实边界**：非 Valve 签名的客户端模块无法进入官方 VAC 保护服。`steam.status` 与票据接口均诚实返回 `vac_supported: false` 及原因说明，不得试图绕过 VAC。

## 4. Android 交叉编译命令

当前开发机已安装 Rust target `aarch64-linux-android`（可通过 `rustup target list --installed` 确认），但尚未安装 Android NDK（`%LOCALAPPDATA%\Android\Sdk\ndk` 不存在）。

### 仅做类型与平台依赖检查（无需 NDK）

```powershell
cargo check -p opengmod-android-ffi --target aarch64-linux-android
```

### 安装 NDK 后编译 `.so`（推荐 `cargo-ndk`）

```powershell
rustup target add aarch64-linux-android armv7-linux-androideabi
cargo install cargo-ndk

# 假设 ANDROID_NDK_HOME 指向 NDK r26+/r27+ 目录
cargo ndk -t arm64-v8a -t armeabi-v7a --platform 24 build -p opengmod-android-ffi --release
```

生成产物位于：

- `target/aarch64-linux-android/release/libopengmod_android_ffi.so` -> 放入 `lib/arm64-v8a/`
- `target/armv7-linux-androideabi/release/libopengmod_android_ffi.so` -> 放入 `lib/armeabi-v7a/`

若不使用 `cargo-ndk`，也可直接指定 NDK clang 链接器（Windows PowerShell 示例）：

```powershell
$env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = "$env:ANDROID_NDK_HOME\toolchains\llvm\prebuilt\windows-x86_64\bin\aarch64-linux-android24-clang.cmd"
cargo build -p opengmod-android-ffi --target aarch64-linux-android --release
```

如需将 C ABI 桥接到 `OpenGModToolsBridge.kt` 的 `external fun`，建议在 `srceng-launcher_cn` 的独立 JNI 构建步骤中新增一个极薄 C 文件调用 `include/opengmod_tools.h` 导出的函数，并随 `libopengmod_android_ffi.so` 一起打包进双 ABI 目录。
