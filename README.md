# tg-archive

`tg-archive` 是一款基于 Rust（Edition 2024）、Tauri v2、React 19、TypeScript 与 Tailwind CSS v4 构建的跨客户端、多账号 Telegram Desktop 本地归档与批量导出桌面工具。

## 核心特性

- **多客户端发现与进程守护**：自动识别本机默认安装目录（`%APPDATA%\Telegram Desktop\tdata`）、便携版目录、快捷方式及运行中的客户端实例；通过独立互斥锁与优雅关闭/自动重启机制避免会话冲突。
- **纯 Rust MTProto 核心与内存解锁**：直接解析本地 `tdata` 账号槽位并桥接至内存会话，支持本地密码（Local Passcode）内存解锁，不在磁盘或日志中持久化明文密钥或密码。
- **网络与代理自适应**：支持直连 / TUN、自动读取 Windows 系统代理，以及针对单个客户端配置自定义 `SOCKS5` 或 `HTTP CONNECT` 代理。
- **通用活跃会话筛选与离线缓存**：支持按日期预设（本月、上月、近 7 天、近 30 天、自定义日期区间、全部时间）、会话类型（私有群组、超级群组、普通群组、频道、私聊）、Telegram 分组文件夹及关键词筛选，并依托 `%LOCALAPPDATA%\tg-archive\app.db` SQLite 缓存实现快速本地检索。
- **批量导出与结构化归档**：支持增量水位线、媒体策略预设（全部媒体、图片与文档、仅图片、仅文档、仅文本元数据）、文件体积上限、实时进度反馈与即时取消，输出结构化的 `summary.json`、`manifest.json`、`chat.md`、`messages.jsonl` 与 `media/` 目录。
- **双主题桌面界面**：采用三栏式工作台布局（客户端与账号栏、虚拟化会话列表、导出配置与历史面板），内置简体中文中性文案，支持浅色、深色与跟随系统主题。

## 只读与隐私安全设计

- **严格只读操作**：仅使用只读 MTProto 接口（如 `GetDialogs`、`GetDialogFilters`、`GetHistory`、`upload.getFile`）拉取历史记录与附件，不发送消息、不修改会话状态、不改写原始 `tdata` 文件。
- **零敏感落盘**：认证密钥（`auth_key`）与本地密码仅在内存中短暂存在；本地数据库与错误提示中均不包含明文密钥、密码或代理凭据。
- **进程隔离与自动恢复**：同步或导出需要独占同一 `tdata` 目录时，仅优雅关闭匹配该目录的客户端进程并在结束后按原可执行文件路径与启动参数自动恢复，不干扰其他独立客户端。

## 使用流程与输出包结构

### 基本使用流程

1. **发现与解锁**：启动应用后在左侧栏查看自动发现的客户端与账号槽位；若目标客户端启用了本地密码，点击“解锁”在内存中解密。
2. **同步与筛选**：点击客户端“同步”拉取指定时间范围的活跃会话，随后在中间栏按关键词、日期预设、会话类型与分组文件夹快速检索并勾选目标会话。
3. **配置与导出**：在右侧栏选择媒体策略、体积上限、导出格式及输出目录后点击“开始导出”；任务执行期间可随时点击“取消导出”即时中断并恢复原客户端，并在“导出历史”视图查看归档记录与快捷打开目录。

### 输出包结构

```text
<output_dir>/
├── summary.json                  # 本次导出汇总（运行状态、会话计数、错误列表）
└── <account>_<user_id>/
    └── <chat_title>_<peer_id>/
        ├── manifest.json         # 会话元数据、增量水位线与文件索引
        ├── chat.md               # 按时间排序、带发言人与回复引用的可读文档
        ├── messages.jsonl        # 结构化逐行消息记录
        └── media/                # 按策略筛选并经过路径安全处理的媒体附件
```

## 本地开发与构建

### 环境要求

- [mise](https://mise.jdx.dev/)（已通过 `mise.toml` 声明 `node = "26"` 与 `pnpm = "12"`）
- Rust 工具链（`stable`，支持 Edition 2024）与 MSVC / Windows SDK 构建环境

### 常用命令

```powershell
# 安装前端依赖
pnpm install

# 前端类型检查与构建
pnpm tsc --noEmit
pnpm build

# 启动桌面端开发模式
pnpm tauri dev

# 后端单元测试与代码检查（请先执行 pnpm build 生成 dist/）
cd src-tauri
cargo test
cargo clippy --all-targets -- -D warnings

# 构建调试版桌面二进制
cd ..
pnpm tauri build --debug --no-bundle
```
