# tg-archive

`tg-archive` 是一款基于 Rust（Edition 2024）、Tauri v2、React 19、TypeScript 与 Tailwind CSS v4 构建的跨客户端、多账号 Telegram Desktop 本地归档与批量导出桌面工具。

## 核心特性

- **多客户端发现与进程守护**：自动识别本机默认安装目录（`%APPDATA%\Telegram Desktop\tdata`）、便携版目录、Windows `.lnk` 快捷方式（纯 Rust `[MS-SHLLINK]` 解析）及运行中的客户端实例；通过按目录隔离的互斥锁、两阶段优雅退出（`WM_CLOSE` → `WM_QUERYENDSESSION`/`WM_ENDSESSION`）与 RAII 自动重启机制避免会话冲突。
- **纯 Rust MTProto 核心与内存解锁**：直接解析本地 `tdata` 账号槽位并桥接至内存会话，支持本地密码（Local Passcode）内存解锁，底层密钥缓冲与口令统一在释放时执行 `zeroize` 内存清零。
- **网络与代理自适应**：支持直连 / TUN、自动读取 Windows 系统代理（WinINet / WinHTTP / PAC / 环境变量），以及针对单个客户端配置自定义 `SOCKS5` 或 `HTTP CONNECT` 代理（内置仅监听 `127.0.0.1` 且强制随机凭据鉴权的本地 SOCKS5-to-HTTP-CONNECT 中继）。
- **通用活跃会话筛选与离线缓存**：支持按日期预设（本月、上月、近 7 天、近 30 天、自定义日期区间、全部时间）、会话类型（私有群组、超级群组、普通群组、频道、私聊）、Telegram 分组文件夹及防抖关键词筛选；同步阶段结合三阶段边界探测与非置顶安全早停减少无效翻页，并依托 `%LOCALAPPDATA%\tg-archive\app.db` SQLite 缓存实现快速本地检索。
- **批量导出与结构化归档**：支持增量水位线、媒体策略预设（全部媒体、图片与文档、仅图片、仅文档、仅文本元数据）、文件体积上限、并发流式下载与原子落盘、实时进度反馈及随时取消同步/导出，输出结构化的 `summary.json`、`manifest.json`、`chat.md`、`messages.jsonl` 与 `media/` 目录。
- **双主题桌面界面与无障碍体验**：采用三栏式工作台布局（客户端与账号栏、虚拟化会话列表、导出配置与历史面板），内置简体中文中性文案，支持浅色、深色与跟随系统主题（原生控件同步 `color-scheme`）、偏好持久化及完整键盘焦点管理。

## 只读与隐私安全设计

- **数据只读与 Takeout 降级**：仅使用只读查询接口（如 `GetDialogs`、`GetDialogFilters`、`GetHistory`、`upload.getFile`）拉取会话列表、历史消息与附件，不发送消息、不修改会话状态、不改写原始 `tdata` 文件；批量导出会优先尝试只读 `account.initTakeoutSession` 以放宽速率限制，受限或不可用时自动平滑降级为常规 `GetHistory` 分页拉取。
- **凭据加密与内存清零**：认证密钥（`auth_key`）与本地密码仅在内存中短暂存在，并在释放时通过 `zeroize` 擦除；带认证信息的自定义代理 URL 在写入本地 SQLite 前经由 Windows DPAPI（`CryptProtectData`）加密封装，且 IPC 返回至前端界面时仅显示脱敏占位串（`***@`），错误日志与前端均不暴露明文密钥、密码或代理凭据。
- **严格安全边界与进程隔离**：桌面端启用严格 CSP 策略；同步或导出需要独占同一 `tdata` 目录时，仅优雅关闭匹配该目录的客户端进程（不强制终止）并在结束或取消后按原可执行文件路径与启动参数自动恢复，不干扰其他独立客户端。

## 项目结构导览

```text
tg-archive/
├── src/                           # React 19 + TypeScript 桌面端前端
│   ├── components/                # 侧边栏、虚拟化会话列表、导出面板、导出历史与弹窗组件
│   ├── stores/appStore.ts         # Zustand 全局状态、请求防竞态与任务进度调度
│   ├── lib/                       # IPC 封装、本地偏好持久化、弹窗无障碍 Hook 与格式化工具
│   └── __tests__/                 # Vitest 前端状态与组件单元测试
├── src-tauri/                     # Tauri v2 + Rust 后端核心
│   ├── src/commands.rs            # Tauri IPC 命令入口与真实路由契约测试
│   ├── src/security.rs            # Windows DPAPI 代理凭据加解密与脱敏封装
│   ├── src/db/store.rs            # SQLite 离线缓存、导出水位线与运行历史存储
│   ├── src/discovery/             # 多来源客户端扫描、.lnk 解析与 RAII 进程守护
│   ├── src/telegram/              # tdata 桥接、代理中继、活跃会话筛选与模块化导出器（exporter/）
│   ├── src/formatter/             # 归档包结构生成、Windows MAX_PATH 处理与原子写盘
│   └── patches/hermes-tdata/      # 本地补丁版 tdata 解析库（含密钥内存清零增强）
└── tests/                         # Tier 1–4 端到端离线测试套与 Rust 探针工程
```

## 使用流程与输出包结构

### 基本使用流程

1. **发现与解锁**：启动应用后在左侧栏查看自动发现的客户端与账号槽位；若目标客户端启用了本地密码，点击“解锁”在内存中解密。
2. **同步与筛选**：点击客户端“同步”拉取指定时间范围的活跃会话（同步期间可随时点击“取消同步”中断并恢复原客户端），随后在中间栏按关键词、日期预设、会话类型与分组文件夹快速检索并勾选目标会话。
3. **配置与导出**：在右侧栏选择媒体策略、体积上限、导出格式及输出目录后点击“开始导出”；任务执行期间可随时点击“取消导出”即时中断并恢复原客户端，并在“导出历史”视图查看归档记录与快捷打开目录。

### 输出包结构

```text
<output_dir>/
└── tg-export_<range>_<timestamp>/
    ├── summary.json                  # 本次导出汇总（运行状态、会话计数、错误列表）
    └── <account>_<user_id>/
        └── <chat_title>_<peer_id>/
            ├── manifest.json         # 会话元数据、增量水位线与文件索引
            ├── chat.md               # 按时间排序、带发言人与回复引用的可读文档
            ├── messages.jsonl        # 结构化逐行消息记录
            └── media/                # 按策略筛选并经过 Windows MAX_PATH 安全处理的媒体附件
```

## 本地开发与构建

### 环境要求

- [mise](https://mise.jdx.dev/)（已通过 `mise.toml` 声明 `node = "26"` 与 `pnpm = "12"`）
- Rust 工具链（`stable`，支持 Edition 2024）与 MSVC / Windows SDK 构建环境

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

# 后端单元测试、真实 Tauri IPC 路由测试与代码检查（请先执行 pnpm build 生成 dist/）
cd src-tauri
cargo test
cargo clippy --all-targets -- -D warnings

# 运行端到端测试套（自检 + Tier 1–4 离线完整验证）
cd ..
node tests/run_e2e.mjs --self-check
node tests/run_e2e.mjs

# 构建发布版独立可执行文件（输出至 src-tauri/target/release/tg-archive.exe）
pnpm tauri build --no-bundle

# 构建完整 Windows 安装包（需本机具备 WiX / NSIS 工具链）
pnpm tauri build

# 构建调试版桌面二进制（输出至 src-tauri/target/debug/tg-archive.exe）
pnpm tauri build --debug --no-bundle
```
