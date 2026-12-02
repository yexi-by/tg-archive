# tg-archive

`tg-archive` 是一款基于 Rust（Edition 2024）、Tauri v2、React 19、TypeScript 与 Tailwind CSS v4 构建的跨客户端、多账号 Telegram Desktop 本地归档与批量导出桌面工具。

> 预编译的 Windows x64 独立可执行文件可直接前往 [GitHub Releases](https://github.com/yexi-by/tg-archive/releases) 下载（附 `SHA256SUMS.txt` 校验文件）。

## 核心特性

- **多客户端发现与进程守护**：自动识别本机默认目录（`%APPDATA%\Telegram Desktop\tdata`）、便携版目录、Windows `.lnk` 快捷方式（基于 `lnk` crate 解析）及运行中的客户端实例；按 `tdata` 目录隔离互斥，支持优雅关闭（`WM_CLOSE` → `WM_ENDSESSION`）并在任务结束或取消后留出连接排空缓冲自动重启原客户端，任务占用期间顶部自动警示避免手动双开。
- **纯 Rust MTProto 核心与内存解锁**：直接读取本地 `tdata` 账号槽位并桥接为内存会话，支持本地密码（Local Passcode）内存解锁（密码仅存内存、不落盘）。
- **网络与代理支持**：支持直连 / TUN、自动读取 Windows 系统代理（注册表 `ProxyServer` 与环境变量回退），以及按客户端配置自定义 `SOCKS5` 或 `HTTP CONNECT` 代理（内置轻量本地回环中继转发 HTTP 代理）。
- **活跃会话同步与离线筛选**：支持日期预设（本月、上月、近 7 天、近 30 天、自定义区间、全部时间）、会话类型（私有群组、超级群组、普通群组、频道、私聊）、Telegram 分组文件夹与防抖关键词检索；列表日期仅筛选该时段内活跃的会话，不限制导出消息范围；依托 `%LOCALAPPDATA%\tg-archive\app.db` SQLite 缓存实现毫秒级本地筛选。
- **批量导出与单会话独立策略**：优先尝试只读 `account.initTakeoutSession`，不可用时平滑降级为 `GetHistory`；导出消息默认覆盖全部时间，支持全局默认日期范围、媒体策略、单文件体积上限与增量水位线，并可针对单个已选会话单独覆写日期范围、媒体策略、体积上限与增量模式；输出 `summary.json`、`manifest.json`、`chat.md`、`messages.jsonl` 与 `media/`。
- **双主题桌面工作台**：三栏式中文界面，支持浅色、深色与跟随系统主题、偏好持久化及完整键盘无障碍交互。

## 只读原则

- 仅调用只读 MTProto 查询接口（`GetDialogs`、`GetDialogFilters`、`GetHistory`、`upload.getFile` 与只读 `InitTakeoutSession`），不发送消息、不修改会话状态、不改写原始 `tdata` 目录。
- 独占同一 `tdata` 目录前仅优雅关闭匹配的客户端实例并在结束后自动恢复，不干扰其他独立客户端。

## 项目结构

```text
tg-archive/
├── src/                           # React 19 + TypeScript 桌面端前端
│   ├── components/                # 侧边栏、虚拟化会话列表、导出配置、导出历史与弹窗组件
│   ├── stores/appStore.ts         # Zustand 全局状态、请求防竞态与进度调度
│   ├── lib/                       # IPC 封装、本地偏好持久化、弹窗无障碍 Hook 与格式化工具
│   └── __tests__/                 # Vitest 前端状态与组件单元测试
└── src-tauri/                     # Tauri v2 + Rust 后端核心
    ├── src/commands.rs            # Tauri IPC 命令入口与路由契约测试
    ├── src/db/store.rs            # SQLite 离线缓存、导出水位线与运行历史存储
    ├── src/discovery/             # 多来源客户端扫描、.lnk 解析与 RAII 进程守护
    ├── src/telegram/              # tdata 桥接、代理中继、活跃会话筛选与模块化导出器（exporter/）
    ├── src/formatter/             # 归档包生成（summary/manifest/chat.md/messages.jsonl）
    └── patches/hermes-tdata/      # 对齐 grammers-crypto 0.12 的本地编译补丁
```

## 输出包结构

```text
<output_dir>/
└── tg-export_<range>_<timestamp>/
    ├── summary.json                  # 本次导出汇总（运行状态、会话计数、错误列表）
    └── <account>_<user_id>/
        └── <chat_title>_<peer_id>/
            ├── manifest.json         # 会话元数据、增量水位线与文件索引
            ├── chat.md               # 按时间正序、带发言人与回复引用的可读文档
            ├── messages.jsonl        # 结构化逐行消息记录
            └── media/                # 按策略下载的媒体附件
```

## 本地开发与构建

### 环境要求

- [mise](https://mise.jdx.dev/)（`mise.toml` 声明 `node = "26"`、`pnpm = "12"`）
- Rust `stable` 工具链（支持 Edition 2024）与 Windows MSVC / SDK 构建环境

### 常用命令

```powershell
# 安装前端依赖
pnpm install

# 前端类型检查、单元测试与构建
pnpm typecheck
pnpm test
pnpm build

# 启动桌面端开发模式
pnpm tauri dev

# 后端静态检查与单元测试（请先执行 pnpm build 生成 dist/）
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml

# 构建发布版独立可执行文件（输出至 src-tauri/target/release/tg-archive.exe）
pnpm tauri build --no-bundle

# 构建调试版桌面二进制（输出至 src-tauri/target/debug/tg-archive.exe）
pnpm tauri build --debug --no-bundle
```

## 开源协议与说明

- 本项目基于 [MIT License](./LICENSE) 开源；内置上游补丁 `src-tauri/patches/hermes-tdata` 保留其原有 MIT / Apache-2.0 双许可声明。
- 本工具仅面向个人备份与归档本人有权访问的 Telegram 会话数据，请遵守当地法律法规及 Telegram 服务条款。
