# OpenGMod Tools

面向 OpenGMod / Garry's Mod 生态的跨平台启动器与配套工具集，基于 Rust + Tauri 2 + React 构建，优先适配 Windows ARM64，同时兼容 Windows x64 与 Linux，并为核心与 Steam 服务预留 Android 接入边界。

## 架构概览

工作区采用分层设计，桌面壳与平台无关逻辑解耦：

- `crates/opengmod-core` — 纯 Rust 平台无关核心库（无 Tauri / GUI 依赖，支持 Android 目标）：配置原子持久化、游戏目录探测与启动参数构造、`VDF` / `KeyValues` 读写、零解压 `GMAD` 解析、插件与挂载管理、冲突检测、日志与 Lua 错误聚合、DXVK 摘要与崩溃转储扫描，以及面向不同平台的 trait 抽象（`FileLinkOps`、`CredentialStore`、`BrowserOpener`、`ProcessLauncher`、`TrashOps`）。
- `crates/opengmod-steam` — 自建、账号门控的 Steam 配套服务（纯 Rust，使用 `rustls`，支持 Android）：账号登录状态机（密码、二维码、Steam Guard、刷新令牌）、`hl2sb_steam_profile.vdf` 与头像兼容同步、创意工坊元数据与合集查询、下载队列框架、社区服务器查询与认证票据接口，以及仅绑定回环地址 `127.0.0.1` 的可选 Bearer 鉴权 IPC 服务。
- `crates/opengmod-android-ffi` — 面向 Android 启动器（如 `srceng-launcher_cn`）的 C ABI / JNI 接入层及集成文档。
- `src-tauri` — Tauri 2 桌面壳，负责 Windows NTFS Junction 实现、进程检测与控制、凭证存储、IPC 生命周期管理及命令桥接。
- `src` — React + TypeScript + Vite + Tailwind CSS v4 简体中文桌面前端。

## 登录门控与 VAC 边界说明

- **账号登录门控**：所有在线 Steam 功能（创意工坊元数据与下载、在线玩家资料与好友、服务器查询、认证票据请求）均强制要求已登录的 Steam 账号。未登录时服务端明确返回 `LoginRequired`，前端显示锁定状态并引导至登录页，不伪造任何在线数据。
- **凭证安全**：刷新令牌等敏感数据仅通过平台凭证存储接口持久化，不以明文形式保存用户密码。
- **诚实的 VAC 边界**：官方 VAC 保护服务器需要 Valve 签名的 Steam 运行时及受信任的游戏模块。当前 OpenGMod 运行环境使用未签名模块（例如 `client.dll`），无法接入 VAC 保护服务器。所有相关状态与票据接口均显式暴露 `vac_supported: false`，本工具不提供任何绕过 VAC 的机制。
- **本地 IPC 安全**：可选本地 IPC 服务仅监听 `127.0.0.1` 临时端口，且除健康检查端点外所有请求均校验每会话随机生成的 Bearer 令牌，禁止绑定到 `0.0.0.0`。

## 桌面构建与开发

前置依赖：

- Rust toolchain（1.80+，Windows ARM64 主目标为 `aarch64-pc-windows-msvc`）
- Node.js 20+ 与 pnpm

常用命令：

```powershell
# 安装前端依赖
pnpm install

# 前端开发构建检查
pnpm run build

# 检查 Rust 工作区
cargo check --workspace

# 运行单元测试
cargo test --workspace

# 启动 Tauri 桌面开发模式
pnpm tauri dev

# 构建发布包
pnpm tauri build
```

## Android 集成边界

核心库 `opengmod-core` 与 `opengmod-steam` 不依赖 Tauri 或仅限 Windows 的强绑定，Android 侧可通过两种方式接入：

1. 通过 `crates/opengmod-android-ffi` 提供的 C ABI（`libopengmod_android_ffi.so`）与 Kotlin JNI 桥接层调用。
2. 通过本地回环 HTTP/JSON IPC 服务（`127.0.0.1` + 随机 Bearer 令牌）与正在运行的伴随服务通信。

具体 ABI 契约、回调结构体、跨平台交叉编译命令与接入点说明见 `crates/opengmod-android-ffi/docs/ANDROID_INTEGRATION.md`。
