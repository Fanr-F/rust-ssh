# rust-ssh 重写方案（从 ssh-cli 到 Rust）

> 本文档是把 `D:\Code\ssh-cli`（Bun + TypeScript + OpenTUI）重写为 Rust 项目 **`rust-ssh`**（当前仓库 `D:\Code\rust-ssh`）的实施规范与开发指南。
> 目标不是逐行翻译 TypeScript，而是在保留全部用户可见行为与数据兼容性的前提下，用 Rust 技术栈重新实现一个单文件、无运行时依赖的 TUI SSH/SFTP 客户端。

---

## 0. 一句话目标

把 `ssh-cli` 的全部功能（连接管理、密钥/密码认证、TOFU 主机密钥校验、多标签终端、VT 终端模拟、双栏 SFTP 文件管理器、鼠标支持、帮助系统、日志与密钥链存储）以 **Rust + ratatui/crossterm + russh** 重写为 Windows 优先的 `rust-ssh.exe`，并保留与旧版 `~/.ssh-cli` 配置/known_hosts 的兼容。

### 参考源（唯一行为参照）

- 原项目：`D:\Code\ssh-cli`
  - 行为文档：`README.md` / `README.zh.md`
  - 开发约定：`AGENTS.md`
  - SFTP PRD：`prd/prd.md`（注意：PRD 是早期设想，部分快捷键与最终实现不同，**以 `src/keymap/bindings.ts`、`README.md`、`AGENTS.md` 为准**）
  - 测试：`tests/`（30 个测试文件，重写时作为行为用例的主要来源）

### 非目标（v1 不做）

- 不做跨平台安装器 / 自动更新。
- 不引入 Electron / WebView / 外部 DLL；单个 `rust-ssh.exe` 即可运行。
- 不照搬 OpenTUI 的 `Proxy`/`resolveNode`、32 行 chunk 渲染、嵌入 DLL 解压等 JS/OpenTUI 历史包袱。
- 不破坏原有安全性（明文密码落盘、跳过主机密钥校验等一律不允许）。

---

## 1. 技术栈选型

| 领域 | 推荐 crate | 用途 / 说明 |
|---|---|---|
| TUI | `ratatui` + `crossterm` | 布局、组件绘制、鼠标、键盘、bracketed paste、raw mode 管理 |
| 异步运行时 | `tokio`（full/rt-multi-thread） | SSH/SFTP 后台任务、事件循环、取消 |
| SSH 协议 | `russh` + `russh-keys`（或新版 `russh::keys`） | 纯 Rust 客户端：密码/密钥认证、PTY shell、agent、主机密钥回调 |
| SFTP | `russh-sftp` | SFTP 会话、目录读取、上传/下载、重命名/删除 |
| 密钥链 | `keyring`（启用 Windows native feature） | Windows Credential Manager，保存 password / passphrase |
| 序列化 | `serde` + `serde_json` | `config.json`、`known_hosts.json` 兼容读写 |
| CLI | `clap` | `--log-level` 等参数解析 |
| 日志 | `tracing` + 自定义文件 writer（或 `tracing-appender`） | 写文件、2 MB 轮转、I/O 脱敏，绝不污染 TUI |
| 时间 | `chrono`（或 `time`） | RFC3339 `createdAt` / `lastConnectedAt` / `firstSeen` / `lastSeen` |
| UUID | `uuid`（v4） | 连接 ID |
| 错误 | `thiserror` + `anyhow` | 库内强类型错误、顶层上下文 |
| 终端模拟 | `alacritty_terminal`（首选）或 `vt100`（面积小、易集成） | VT 解析、备用屏、scrollback、字符网格、选择；与 ratatui 自绘结合 |
| 终端渲染 | 自写 ratatui widget（可参考 `tui-term`） | 把 VT 网格画到 ratatui Buffer |
| 路径 | `dirs`（home 目录）+ `std::path` / 自写 POSIX 路径工具 | 本地 Windows 路径与远端 POSIX 路径严格区分 |
| 剪贴板 | `arboard` + OSC52 序列 | 系统剪贴板；终端拖选中自动复制、右键粘贴 |
| Unicode | `unicode-width` | CJK / emoji 宽字符光标与截断 |
| 测试 | `cargo test` + `ratatui::backend::TestBackend` + `tempfile` | 纯逻辑单测 + TUI 渲染测试 + 真实 SSH 手工矩阵 |

### 为什么选 `russh` 而不是 `ssh2`

- 原版 `ssh2-no-cpu-features` 是 Node 原生绑定（C/libssh2），在 Windows 上需要构建工具和 DLL；`russh` 是纯 Rust、单可执行文件，静态编译友好。
- `russh` 天然 async，与 tokio 事件循环契合（注意每个 tab 拥有独立连接任务）。
- **风险**：`russh` 的算法协商、agent、RSA 公钥格式与 OpenSSH 服务端兼容性需实测；若某个服务端认证失败，优先调整 `Preferred` 算法或密钥加载逻辑，而不是退回 C 依赖（除非用户明确同意）。

### 版本策略

文档不锁定 crate 具体版本；初始化时选择当前最新稳定版，并在 `Cargo.toml` 提交 `Cargo.lock`。升级 `russh` 前先跑通集成冒烟测试（连接、shell、sftp、主机密钥）。

---

## 2. 工程结构

Cargo 包名：`rust-ssh`，二进制名：`rust-ssh`（产出 `rust-ssh.exe`）。Rust 导入路径为 `rust_ssh`。

```text
rust-ssh/
├── Cargo.toml
├── Cargo.lock
├── docs/
│   └── rewrite-plan.md
├── src/
│   ├── main.rs                 # CLI 参数、日志初始化、tokio runtime、终端 Guard、启动 App
│   ├── lib.rs                  # 对外导出模块，便于集成测试
│   ├── app.rs                  # 应用状态机：focus、tabs、模态、事件→Action 分发、渲染入口
│   ├── app/
│   │   ├── tab_manager.rs      # Tab 集合、创建/关闭/切换（对应 tab-manager.ts）
│   │   ├── tab_navigation.rs   # 纯函数：上一/下一/第 N 个 tab（对应 tab-navigation.ts）
│   │   ├── session.rs          # 由 ConnectionConfig 构造 SSH 连接/终端会话（对应 session.ts）
│   │   └── clipboard.rs        # 选区复制、粘贴目标路由
│   ├── keymap/
│   │   ├── mod.rs              # KeyContext、ActionId、路由入口
│   │   ├── bindings.rs         # 唯一快捷键事实来源（数据表）
│   │   ├── matcher.rs          # 规范化 + 匹配（含终端 Alt 方向键序列）
│   │   └── docs.rs             # 由 bindings 生成帮助/README 表格
│   ├── ssh/
│   │   ├── mod.rs
│   │   ├── types.rs            # SshConnectionState、错误类型
│   │   ├── auth.rs             # 私钥读取/缓存/默认 key 发现/agent 回退
│   │   ├── connection.rs       # 连接生命周期、shell channel、resize、断开超时
│   │   ├── known_hosts.rs      # TOFU 固定与校验
│   │   └── alt_screen.rs       # 备用屏跟踪（或从 VT 模拟器读取）
│   ├── terminal/
│   │   ├── emulator.rs         # 封装 alacritty_terminal / vt100 + scrollback + 选择
│   │   ├── render.rs           # ratatui Widget 渲染终端网格
│   │   └── input.rs            # 键盘→PTY 字节编码、bracketed paste
│   ├── sftp/
│   │   ├── mod.rs
│   │   ├── types.rs            # FileItem、PanelSide、TransferProgress
│   │   ├── client.rs           # SftpClient 封装（russh-sftp）
│   │   ├── paths.rs            # 远端 POSIX 路径工具
│   │   ├── command.rs          # 命令词法解析、路径解析、补全（对应 command-parser.ts）
│   │   ├── file_list.rs        # 本地/远端目录读取、排序、格式化、Windows 系统文件隐藏
│   │   └── tab.rs              # 双栏浏览状态机、命令模式、传输进度/取消
│   ├── storage/
│   │   ├── mod.rs
│   │   ├── paths.rs            # 数据目录、config/known_hosts/log 路径
│   │   ├── config.rs           # 私有权限、原子写入
│   │   ├── schema.rs           # JSON 校验、strip secrets、序列化
│   │   ├── connections.rs      # ConnectionStore CRUD、旧明文凭据迁移
│   │   └── credentials.rs      # CredentialStore trait + keyring 实现
│   ├── ui/
│   │   ├── mod.rs
│   │   ├── theme.rs            # Tokyo Night 颜色 token（唯一硬编码颜色处）
│   │   ├── sidebar.rs
│   │   ├── connection_form.rs
│   │   ├── form_model.rs       # 纯表单状态与验证（validateForm/buildConnectionConfig）
│   │   ├── password_field.rs   # 掩码输入编辑缓冲（纯逻辑可测）
│   │   ├── confirm_dialog.rs
│   │   ├── help_popup.rs
│   │   ├── status_bar.rs
│   │   ├── tab_bar.rs
│   │   ├── toolbar.rs
│   │   ├── divider.rs
│   │   └── terminal_panel.rs   # 终端容器与 idle/connecting/connected/error/disconnected 覆盖状态
│   ├── logging.rs
│   └── types.rs                # ConnectionConfig、AuthType 等共享类型
└── tests/                      # 与 src 对应的集成/行为测试
```

### 模块依赖方向

```text
ui / app / keymap  ──►  storage / ssh / sftp / terminal
         │                      │
         └──────────► types / logging / ui::theme
```

- `storage`、`ssh`、`sftp` 的纯逻辑（schema、路径、命令解析、known_hosts、格式化）不得依赖 UI，方便移植原测试。
- `app` 不直接做网络/磁盘阻塞操作：向后台 tokio 任务发命令，通过 `mpsc` 接收事件。

---

## 3. 运行模型与架构

### 3.1 事件循环

1. `main`：解析 `--log-level` → 初始化日志 → 构造 tokio runtime → 检查是否为交互式终端 → 进入 raw mode / alternate screen / mouse capture。
2. 使用 **TerminalGuard（Drop）** 保证任何退出路径（含 panic hook）恢复光标、关闭鼠标捕获、退出备用屏；TUI 期间 **禁止 println!/eprintln!/tracing 控制台输出**。
3. 主循环使用 `tokio::select!` 汇聚：
   - crossterm 输入事件（建议独立阻塞线程读取后发 mpsc，避免阻塞 runtime；含按键、鼠标、resize、paste）；
   - 各 SSH/SFTP 后台任务事件（连接就绪/失败/关闭、PTY 输出块、SFTP 操作结果、传输进度）；
   - tick 定时器（用于传输进度节流刷新、状态栏自动行为等）。
4. 事件先转为内部的 `Event` / `Action`，由 `App::handle_*` 修改状态，再 `terminal.draw(...)`。**事件驱动重绘**即可，不必 60fps 空转。
5. 后台任务按 `TabId` 关联；关闭 tab 时通过 `CancellationToken` / `JoinHandle::abort` 取消读取与传输任务、关闭 channel 与 SSH 连接。过期的回调必须用 tab id + 连接 generation 丢弃（对应原版 `this.client !== client` 防护）。

### 3.2 应用状态与焦点

```rust
enum FocusZone { Sidebar, Terminal, Sftp }
enum Modal { ConnectionForm(..), Confirm(..), Help(..) }
```

键盘路由优先级（必须与 TS 版一致）：

1. `system` 作用域（`Ctrl+Q` 退出、`F1` 开关帮助）——模态打开时仍生效；
2. 当前模态作用域（Help / ConnectionForm / Confirm）——打开时只允许该模态 + system，其他键不落到后台；
3. `global` 作用域（标签切换、打开 SFTP、焦点切换）；
4. 当前焦点作用域（sidebar / terminal / sftp）；
5. **未匹配的键**：`terminal` 焦点下必须原样编码发给远端 shell；`form` 下交给当前输入控件；不得被全局快捷键吞掉。

`Alt+←/→` 在 sidebar 与 terminal 间切换焦点（SFTP tab 由自己的 `Tab` 切换面板）。每个终端 tab 有独立的 VT 状态、scrollback、alt-screen 标记、PTY channel；只有活动 tab 接收键盘与鼠标操作。

### 3.3 Tabs

- Tab 数据结构：

```rust
struct TerminalTab {
    id: TabId,
    title: String,              // "SSH: user@host"
    config: ConnectionConfig,
    ssh: SshHandle,
    term: TerminalEmulator,
    alt_screen: AltScreenTracker,
    state: SshConnectionState,
}

struct SftpTab {
    id: TabId,
    title: String,              // "⇄ SFTP: user@host"
    config: ConnectionConfig,
    ssh: SshHandle,             // 独立 SSH 连接（不复用终端连接）
    sftp: SftpHandle,
    local: PanelState,
    remote: PanelState,
    active_side: PanelSide,
    cmd_mode: CmdMode,          // 输入缓冲、光标、历史(最多100条)、补全候选
    transfer: Option<TransferState>,
    hidden_system_files: bool,  // 默认隐藏 Windows 系统文件
    last_load: ...              // 加载 generation token + 2 秒 TTL 缓存
}
```

- 终端 tab 标题格式：`SSH: {username}@{host}`；SFTP tab：`⇄ SFTP: {username}@{host}`。
- 切换：`Alt+↑/↓` 循环、`F2–F12` 跳到第 1–11 个 tab（裸按 F 键，带修饰键不算）。
- 关闭：
  - **终端 tab**：远端 shell 退出 / 连接断开时自动关闭该 tab（不要影响其他 tab）；鼠标双击 tab 也可关闭。
  - **SFTP tab**：键盘目前无关闭快捷键（原版已知问题，鼠标双击关闭）；实现时可保留 `tab.close` 动作但不绑定，**或**经用户确认后新增键位（如 `Alt+W`）。不要重新绑定 `Ctrl+Shift+C`（Windows Terminal / VS Code 会吞掉 Shift 或当作复制）。
- 关闭一个 tab 必须完整清理连接、任务、终端注册与 UI 节点；全部 tab 关闭后回到空闲显示（Idle），不退出应用。
- 终端区域尺寸变化时（窗口 resize）向活动连接发送 `window_change`，并重绘各 VT（至少活动 tab 必须立即同步 PTY 尺寸）。

---

## 4. 功能规格（Parity Checklist）

### 4.1 启动与 CLI

- 二进制：`rust-ssh.exe`。
- 参数：
  - `--log-level <trace|debug|info|warning|error|fatal>`，缺省 `info`；未知值回退 `info` 并给出非侵入式告警（写入日志，不能打印到 TUI 屏幕）。`DEBUG` 环境变量存在时默认 `debug`（仅当未显式传 `--log-level`）。
  - 日志 I/O 预览开关：旧版为 `SSH_CLI_LOG_IO=1`。新版建议支持 `RUST_SSH_LOG_IO=1`，同时兼容读取 `SSH_CLI_LOG_IO=1`。
- 启动失败（终端初始化失败等）可以在 raw mode 之前向 stderr 输出错误并以非零退出；进入 TUI 后的错误只进状态栏与日志。

### 4.2 连接管理（Sidebar + Form）

- 侧边栏显示连接列表：
  - 数据来自 `config.json`，加载失败（JSON 损坏 / 字段无效 / 重复 id）**必须报错并且不得用空列表覆盖文件**（fail closed）。
  - 支持 `↑/↓` 选择、`Enter` 连接、`A` 新增、`E` 编辑、`Delete` 删除（先弹确认框）。
  - 鼠标单击选中、双击连接；工具栏按钮可点击（new / edit / connect / delete / quit / help）。
- 新增/编辑表单字段（默认值见括号）：
  - Name（必填）
  - Host（必填）
  - Port（`22`，严格校验：纯数字、整数、1–65535；不接受 `22abc`、`true`、数组）
  - Username（必填）
  - Auth Type（`key` / `password`，默认 `key`；在 Auth 行按 `←/→` 切换）
  - Key Path（仅 key 认证显示，默认 `~/.ssh/id_ed25519`，支持 `~` 展开）
  - Passphrase（仅 key 认证显示，可空）
  - Password（仅 password 认证显示，必填；掩码显示 `•`）
- 表单校验错误文案（可保持英文原样或本地化，但语义一致）：`Name is required`、`Host is required`、`Port must be a number between 1 and 65535`、`Username is required`、`Password is required when auth type is Password`。
- 编辑保存：
  - 切换认证方式时清除不再适用的字段并删除对应旧密钥链条目（见 §6.2 凭据同步）。
  - 新增生成 UUID v4 与 `createdAt`（RFC3339 / ISO8601）；编辑保留原 `id` 与 `createdAt`。
  - 成功后更新侧边栏、状态栏提示；失败（配置写失败/密钥链失败）要回滚密钥链并提示错误。
  - 编辑表单里已有 Password/Passphrase 时，从密钥链读取回填（读失败不阻止打开表单，仅 password 必填校验时由用户重新输入）。
- 连接成功时更新 `lastConnectedAt` 并持久化（持久化失败仅记日志，不影响连接）。
- 表单中的文本输入行为：
  - 键盘切字段（Tab/↑/↓/Shift+Tab）自动全选当前字段值，使「直接输入即替换」成立；鼠标点击字段只定位光标。
  - `Ctrl+A` 全选、`Shift+←/→` 选择、`←/→` 光标移动、粘贴支持右键与 bracketed paste（密码字段剔除换行）。
  - 掩码密码字段自行维护编辑缓冲（见原 `form-model.ts` 的 `applyPasswordKey` / `applyPasswordPaste` 单测用例）；按住眼睛图标临时明文显示。
- 删除确认框：默认焦点在 Cancel；`←/→`、`Tab/Shift+Tab` 切按钮，`Enter` 激活当前按钮，`Esc` 取消。删除成功同时删除配置与密钥链条目。

### 4.3 SSH 连接层

- 状态机：`Disconnected → Connecting → Connected → Closing → Disconnected`；失败回到 `Disconnected` 并记录 `lastError`。
- 认证方式：
  1. **key**：`privateKeyPath`（支持 `~`）；若为空/无配置，按顺序发现 `~/.ssh/` 下默认私钥：`id_ed25519`, `id_ecdsa`, `id_rsa`, `id_dsa`, `id_ecdsa_sk`, `id_ed25519_sk`；文件不存在时若存在 `SSH_AUTH_SOCK`（Unix）/ Windows OpenSSH agent，使用 agent；否则给出明确错误 `No SSH private key found...`。
  2. 私钥读取失败必须抛出明确错误（包含路径与原因），不要继续走匿名/误导性的认证失败。支持带 passphrase 的加密私钥（从密钥链取 passphrase）。
  3. **password**：从密钥链读取密码；缺失时报错 `No password is stored for "<name>"` 或 `Could not read the password from the OS keychain: ...`。
- 连接超时：10 秒（`readyTimeout`）。断开清理超时：5 秒，超时强制终止底层连接，避免卡在 Closing。
- 主机密钥校验（见 §6.3），校验失败归为 `HostKeyError`；认证失败归为 `AuthenticationError`；超时归为 `ConnectionTimeoutError`。
- Shell：
  - 打开 PTY，默认 `cols=80, rows=24, term="xterm-256color"`。
  - 支持 resize（`window_change`）。
  - 写入键盘/paste 字节，读取输出字节到 VT 模拟器。
- 每个 SFTP tab 建立**独立** SSH 连接并打开 SFTP 子系统（失败则不创建 tab，状态栏/弹窗给出错误）；关闭 SFTP tab 不影响终端 tab。
- 重连/断开时防过期事件污染：所有异步结果必须校验所属连接/任务 id。

### 4.4 终端模拟与渲染

- 每个终端 tab 维护独立 VT 状态：ANSI/VT 解析、256 色/真彩色、光标、字符宽字符、备用屏、最大 scrollback（建议 ≥ 10,000 行，可配置）、选区。
- 渲染：用 ratatui 自绘终端网格到当前 tab 区域。空格/默认色需保持终端默认背景；主题为 Tokyo Night。
- 输入编码：普通字符、Ctrl 组合、方向键/Home/End/PageUp/PageDown 等按 xterm 语义发往远端。`Ctrl+C` 不退出应用，直接作为 `SIGINT` 字节发给远端 shell；`Ctrl+V` 同样交给远端程序。鼠标滚轮滚动本地 scrollback。
- PageUp/PageDown 路由（必须保持）：
  - 远端处于备用屏（`ESC[?1049h` 等，见下）时，`PageUp/PageDown` 转发给远端全屏程序（vim/less/htop/mc/tmux），并把视口贴到底部；
  - 否则滚动本地 scrollback（步长约为终端可视行数 − 1）；
  - `Shift+PageUp/PageDown` 始终滚动本地。
  - 备用屏判定：跟踪 `ESC[?<params>(h|l)`，参数包含 `47`、`1047` 或 `1049` 即生效（**故意忽略 `1048`**），组合参数如 `ESC[?1049;25h` 需支持；数据块边界可能切碎序列（保留上一块尾部 ≥ 32 字节重叠扫描）；按出现顺序处理，同一块里最后一个 h/l 决定终态。若 VT 模拟器已暴露 alt-screen 状态可直接用，但行为必须通过原 `alt-screen.ts` 的测试用例。
- 终端显示状态覆盖：Idle / Connecting… / Connected / Error / Disconnected，连接错误文本展示在终端面板并写入 status bar。
- 复制/粘贴：
  - 鼠标拖选文本自动写入系统剪贴板（同时可尝试 OSC52 写宿主终端），选择隐藏 tab 时不得把后台 tab 文本混入；
  - 终端内右键粘贴系统剪贴板；
  - 不做键盘复制/粘贴绑定（`Ctrl+C`/`Ctrl+V` 属于远端）。
- 隐藏 tab 的终端不得接收输入/鼠标事件，也不参与选区文本收集。

### 4.5 SFTP 文件管理器

#### 布局

- 双栏：左 Local、右 Remote；顶部显示路径（`Local: ...` / `Remote: ...`），底部状态/命令行/帮助提示。
- 使用 `Tab` 切换活动面板；`↑/↓` 选择；`Enter` 进入目录（文件不执行任何操作）；`Backspace` 返回父目录；`PageUp/PageDown` 翻页。
- 以 `:` 进入命令模式（仅非命令模式且非选中输入时）。
- `Ctrl+U` 预填 `upload <本地选中文件>`（仅本地选中项），`Ctrl+D` 预填 `download <远端选中文件>`（仅远端选中项）；不直接执行，只填到命令行。
- 目录条目：
  - 合并展示 `FileItem { name, is_directory, is_file, is_symlink, size, mode, mtime, longname }`；
  - 过滤 `.`、`..`；先目录后文件，名称不区分大小写排序（对应 `localeCompare`，Rust 用大小写折叠 + 原文次序）；
  - 符号链接：本地用 `stat` 跟随目标（失败回退 `lstat` 仍显示）；远端 `readdir` 返回的 symlink 用 `stat` 解析目标以判断是否目录/大小；
  - 本地读取并发 stat 限制（如 32）避免大目录卡顿；
  - 行格式：` /目录名` 或 `  文件名   <size右对齐> MM-DD HH:mm`；大小格式化 `B` / 一位小数 `K` / `M` / `G`（1024 进制）；
  - 本地 Windows 系统文件（`FILE_ATTRIBUTE_SYSTEM`）默认隐藏，`hidden [on|off]` 切换；非 Windows 或查询失败时优雅降级为全部显示。
- 加载并发控制：本地/远端加载各带 generation token，过期响应丢弃；切回 tab 时 2 秒内复用已有列表；加载中显示/保持旧列表并允许新导航。**不要**在 `await` 期间阻塞 UI 线程。
- 终端区域尺寸变化后重绘，选中项保持可见（列表滚动/视口偏移）。

#### 命令模式

- 进入：`:`
- 按键：`Enter` 执行并**保持**命令模式；`Esc` 退出命令模式（若正在传输且焦点条件满足，Esc 优先取消传输）；`↑/↓` 历史（最多 100 条）；`←/→/Home/End/Backspace` 行编辑；`Tab` 补全当前 token；其他可打印字符输入；支持粘贴。
- 词法解析（对应 `command-parser.ts`，逐条迁移其单测）：
  - 支持单引号原样、双引号内仅 `\"` 与 `\\` 转义；
  - 引号外 `\` 仅转义空白、引号、反斜杠；其他情况保留字面 `\`，确保 Windows 路径 `C:\tmp\a.txt` 不被破坏；
  - 引号与转义产生的空 token 需正确保留（例如 `""` 作为空参数）。
- 命令集合：`upload`, `download`, `mkdir`, `rm`, `mv`, `cd`, `refresh`, `hidden`；未知命令在命令行下方/状态栏提示错误。
  - `upload <src> [dest]`：`src` 本地路径（支持 `~` 展开）；`dest` 省略/`.`/`./` 时上传到远端当前目录+文件名；`dest` 以分隔符结尾且解析后为目录时放入该目录；否则作为目标文件路径。远端路径相对当前远端目录解析为 POSIX 路径。
  - `download <src> [dest]`：`src` 远端路径；`dest` 省略/`.`/`./`/`.\` 时下载到本地当前目录+文件名；`dest` 以分隔符结尾则放入该目录；本地路径相对当前本地目录解析（Windows 盘符/UNC 识别）。
  - `mkdir <name>`：在活动面板当前目录创建目录（本地 `create_dir`，远端 `mkdir`）。
  - `rm [path]`：省略时删除活动面板选中项；存在目标时按活动面板侧解析。目录 vs 文件分别用 rmdir/unlink（或 `remove_dir`/`remove_file`）；需先有确认或错误提示，避免误删（可保留原实现的确认/状态提示行为）。
  - `mv <src> <dst>`：活动面板内移动/重命名；若 `dst` 是已存在目录可将 `src` 移入其中；拒绝 `dst` 为 `src` 自身或其子路径（`isSameOrDescendantPath` 防护），拒绝把目录移入自身。
  - `cd <path>`：改变对应面板当前目录并刷新；`cd` 省略时行为与实现保持一致（例如输出当前路径或刷新）。注意 PRD 写「切换目录并刷新两侧面板」；**以最终 TS 实现和测试为准**（重写前检查 `tests/sftp/command-parser.test.ts` 与 `sftp-tab.ts` 对应逻辑）。
  - `refresh`：强制刷新两侧面板（绕过 2 秒 TTL）。
  - `hidden [on|off]`：切换或设置 Windows 系统文件显示，并刷新本地面板。
- 补全：
  - 第一个 token 补全命令名；
  - 路径参数按活动面板侧（`upload` 源用本地侧、`download` 源用远端侧，目标同理）结合当前目录解析目录/前缀，返回候选；唯一候选直接补全（目录加分隔符），多候选给出列表或公共前缀补全并保留当前 UI 状态；
  - 本地支持 `/` 与 `\`、盘符、UNC、`~`；远端只支持 POSIX `/`。

#### 传输进度与取消

- 同一时间只允许一个传输任务（上传或下载）；进行中说明等细节保持原版：进度行显示百分比 / 已传字节 / 速度，重绘节流约 10 次/秒；底部帮助提示 `Esc 取消传输 · Esc cancels the running transfer`。
- `Esc` 在传输中优先取消传输（在命令模式中也应先取消传输，而不是退出命令模式）。
- 取消必须中止读写循环并清理半成品文件（上传取消删除远端半文件，下载取消删除本地半文件）；关闭 SFTP tab 也要中止传输并清理。传输失败显示错误且清理部分文件（按实现保持）。
- 传输完成后刷新对应面板列表并更新状态栏（成功/失败/取消）。

### 4.6 快捷键总表（唯一事实来源实现依据）

> 重写时把所有绑定集中到 `src/keymap/bindings.rs` 的静态表；帮助弹窗、README 表格从该表生成/测试校验，禁止多处手写。F 键需显式排除 Ctrl/Shift/Alt；`Alt` 在 crossterm 对应 `KeyModifiers::ALT`，并兼容终端发送的 ESC 前缀序列。

#### system（模态下仍生效）

| 键 | 动作 ID | 说明 |
|---|---|---|
| `Ctrl+Q` | `app.quit` | 退出应用（迁移/清理资源） |
| `F1` | `help.toggle` | 打开/关闭帮助 |

#### global

| 键 | 动作 ID | 说明 |
|---|---|---|
| `Alt+↑` | `tab.prev` | 上一个标签页 |
| `Alt+↓` | `tab.next` | 下一个标签页 |
| `F2`–`F12`（裸按） | `tab.goto` | 跳到第 1–11 个标签页 |
| `Ctrl+E` | `sftp.open` | 为当前活动连接打开 SFTP 标签页 |
| `Alt+←` | `focus.sidebar` | 焦点切到侧边栏 |
| `Alt+→` | `focus.terminal` | 焦点切到终端 |

#### sidebar

| 键 | 动作 ID | 说明 |
|---|---|---|
| `↑` / `↓` | `sidebar.up` / `sidebar.down` | 上一/下一连接 |
| `Enter` / `Return` | `sidebar.connect` | 连接选中项 |
| `A`（无修饰） | `sidebar.add` | 新增连接 |
| `E`（无修饰） | `sidebar.edit` | 编辑连接 |
| `Delete` | `sidebar.delete` | 删除连接（弹确认框） |

#### terminal

| 键 | 动作 ID | 说明 |
|---|---|---|
| `PageUp` | `terminal.pageUp` | 本地向上翻页；备用屏激活时转发远端 |
| `PageDown` | `terminal.pageDown` | 本地向下翻页；备用屏激活时转发远端 |
| `Shift+PageUp/PageDown` | 同上但带 shift 分支 | 始终滚动本地 scrollback |
| 其他未匹配键 | — | 原样编码发往远端 shell |

#### sftp（`when` 条件按顺序优先匹配）

| 键 | 条件 | 动作 ID | 说明 |
|---|---|---|---|
| `Esc` | `sftpTransferring` | `sftp.cancelTransfer` | 取消正在进行的传输（优先级最高） |
| `Enter` | `sftpCmdMode` | `sftp.cmd.execute` | 执行命令（保持命令模式） |
| `Esc` | `sftpCmdMode` | `sftp.cmd.cancel` | 退出命令模式 |
| `↑` / `↓` | `sftpCmdMode` | `sftp.cmd.historyPrev` / `historyNext` | 历史命令 |
| `Backspace` | `sftpCmdMode` | `sftp.cmd.backspace` | 删除光标前字符 |
| `←` / `→` | `sftpCmdMode` | `sftp.cmd.left` / `right` | 移动光标 |
| `Home` / `End` | `sftpCmdMode` | `sftp.cmd.home` / `end` | 行首/行尾 |
| `Tab` | `sftpCmdMode` | `sftp.cmd.complete` | 补全命令或路径 |
| `PageUp` / `PageDown` | `!cmdMode` | `sftp.pageUp` / `pageDown` | 活动面板翻页 |
| `Tab` | `!cmdMode` | `sftp.switchPanel` | 本地 ↔ 远端 |
| `↑` / `↓` | `!cmdMode` | `sftp.up` / `down` | 选择上一/下一项 |
| `Enter` | `!cmdMode` | `sftp.enter` | 进入目录 |
| `Backspace` | `!cmdMode` | `sftp.parent` | 返回上级目录 |
| `:`（无修饰） | `!cmdMode` | `sftp.commandMode` | 进入命令模式 |
| `Ctrl+U` | `!cmdMode` | `sftp.prefillUpload` | 为选中本地文件预填 upload |
| `Ctrl+D` | `!cmdMode` | `sftp.prefillDownload` | 为选中远端文件预填 download |

#### form

| 键 | 条件 | 动作 ID | 说明 |
|---|---|---|---|
| `Esc` | — | `form.cancel` | 取消并关闭表单 |
| `Enter` | — | `form.submit` | 保存连接或激活当前聚焦按钮 |
| `Delete` | field==8（Delete 按钮） | `form.delete` | 删除连接 |
| `Tab`（无 Shift） | — | `form.nextField` | 下一字段 |
| `Shift+Tab` | — | `form.prevField` | 上一字段 |
| `↓` | — | `form.focusNext` | 下一字段（同 Tab） |
| `↑` | — | `form.focusPrev` | 上一字段（同 Shift+Tab） |
| `←` | field==4（Auth 行） | `form.authKey` | 切换为 Key |
| `→` | field==4（Auth 行） | `form.authPassword` | 切换为 Password |

#### confirm

| 键 | 动作 ID | 说明 |
|---|---|---|
| `Esc` | `confirm.cancel` | 取消待确认操作 |
| `Enter` | `confirm.confirm` | 激活当前聚焦按钮（默认 Cancel） |
| `Tab` / `→` | `confirm.confirm.next`（`confirm.next`） | 下一按钮 |
| `Shift+Tab` / `←` | `confirm.prev` | 上一按钮 |

#### help

| 键 | 动作 ID | 说明 |
|---|---|---|
| `↑` / `PageUp` | `help.scrollUp` / `help.pageUp` | 向上滚动/翻页 |
| `↓` / `PageDown` | `help.scrollDown` / `help.pageDown` | 向下滚动/翻页 |
| 其他任意键 | `help.close` | 关闭帮助；F1 由 system 处理 toggle |

#### 鼠标

| 操作 | 行为 |
|---|---|
| 侧边栏单击 / 双击 | 选中连接 / 连接选中项 |
| 任意文本拖动选择 | 复制选区到剪贴板（终端选择需可见区域；表单输入支持拖选） |
| 右键（终端 / SFTP 命令行 / 表单字段） | 粘贴系统剪贴板到对应焦点，不当键发送 |
| 工具栏按钮单击 | new / edit / connect / delete / quit / help |
| tab 单击 / 双击 | 切换 / 关闭 tab |
| 拖动分隔线 | 调整侧边栏宽度（限制最小/最大宽度） |
| 拖动帮助弹窗 | 移动帮助弹窗位置（限制在屏幕内） |
| 表单字段单击 | 聚焦并将光标放到点击位置（不自动全选） |
| 按住眼睛图标 | 临时明文显示密码 |

#### SFTP 命令文档（帮助/README 用）

| 命令 | 说明 |
|---|---|
| `upload <src> [dest]` | 上传本地文件到远端 |
| `download <src> [dest]` | 下载远端文件到本地 |
| `mkdir <name>` | 在活动面板创建目录 |
| `rm [path]` | 删除选中项或指定路径 |
| `mv <src> <dst>` | 在活动面板移动/重命名 |
| `cd <path>` | 切换目录并刷新 |
| `refresh` | 刷新两侧面板 |
| `hidden [on\|off]` | 显示/隐藏 Windows 系统文件 |

> 原 README 的快捷键区块由 `bun run docs` 从 `bindings.ts` 生成。Rust 版建议实现 `cargo run --bin gen-docs` 或 build script 生成同样区块，并用测试保证帮助渲染与实际 `BINDINGS` 不漂移。

### 4.7 帮助、状态栏、工具栏、主题

- 帮助弹窗：F1 打开/关闭，内容由 `BINDINGS` + `MANUAL_ENTRIES` 自动生成；可滚动；可鼠标拖动；打开时拦截大部分键（除 system 绑定）。
- 状态栏：单行，语义色：info=cyan、success=green、warning=yellow、error=red；消息至少覆盖连接状态、错误、复制/粘贴、保存/删除、SFTP 传输进度等。原用户可见文案保持英文或统一中英双语（建议与旧版一致便于对照测试）。
- 工具栏：顶部显示可点击按钮（new / edit / connect / delete / quit / help），配色使用语义 token。
- 分隔线：可拖动调整侧边栏宽度，边界受限，最小宽度保证侧栏可读。
- 主题（Tokyo Night，所有颜色只能在 `ui/theme.rs` 定义）：

```rust
pub const BG:            &str = "#16161e"; // 应用/rail 背景
pub const SURFACE:       &str = "#1a1b26"; // 面板、终端、输入框
pub const SURFACE_ACTIVE:&str = "#1f2335"; // 选中/悬停行、活动 tab
pub const SURFACE_HOVER: &str = "#292e42"; // 交互行悬停
pub const BORDER:        &str = "#3b4261";
pub const BORDER_ACTIVE: &str = "#7aa2f7"; // 焦点边框/主强调
pub const TEXT:          &str = "#c0caf5";
pub const TEXT_NORMAL:   &str = "#a9b1d6";
pub const TEXT_DIM:      &str = "#565f89";
pub const TEXT_MUTED:    &str = "#414868";
pub const BLUE:          &str = "#7aa2f7";
pub const CYAN:          &str = "#7dcfff";
pub const GREEN:         &str = "#9ece6a";
pub const YELLOW:        &str = "#e0af68";
pub const RED:           &str = "#f7768e";
pub const MAGENTA:       &str = "#bb9af7";
pub const SELECTION:     &str = "#33467c"; // 选中列表行背景
pub const STATUS_BG:     &str = "#24283b";
pub const OVERLAY:       &str = "#000000"; // 弹窗 scrim 80% 黑（ratatui 可用 Clear + 深色）
```

> 注：PRD 中的绿色/黄色十六进制是旧值，以 `src/theme.ts` 的 Tokyo Night token 为准。

---

## 5. 原版行为中容易踩坑的硬约束

重写时逐条对照，并尽量为每条写回归测试：

1. **`Ctrl+C` 不退出应用**，在 terminal 焦点下必须发给远端（SIGINT）。退出只能用 `Ctrl+Q`。
2. **无键盘复制/粘贴绑定**；拖动选择自动复制，右键粘贴。`Ctrl+V` 属于远端。
3. **模态优先级**：帮助/表单/确认框打开时，除 `Ctrl+Q`、`F1` 和模态自身作用域外，其他键不得穿透到后台（终端/侧栏/SFTP 都不能动）。
4. **terminal 未匹配键不吞**：包括普通字符、Ctrl 组合、功能键（非 F2–F12 全局已用）、Alt 组合等都要编码给远端。
5. **F2–F12 只有裸按才切 tab**；带修饰键不算。
6. **Alt+↑/↓** 切 tab；某些终端发送 `ESC[1;3A` 等序列，需规范化；Windows Terminal/VS Code 的按键编码差异要用手工矩阵覆盖。
7. **PageUp/PageDown 在备用屏下转发给远端**，`Shift+PageUp/PageDown` 强制本地滚动；不能无条件本地滚动。
8. **备用屏跟踪忽略 1048**，支持组合参数与跨 chunk 边界。
9. **SFTP 传输中 Esc 优先取消传输**，高于退出命令模式；命令模式下 Enter 执行后**保持**命令模式。
10. **每个 SFTP tab 独立 SSH 连接**，关闭/失败不影响其他 tab。
11. **`config.json` 损坏 fail closed**：不可静默覆盖为空列表；写入必须原子（临时文件 + fsync + rename）且不包含 password/passphrase。
12. **旧版明文凭据一次性迁移到密钥链**，迁移失败保留原文件下次重试；迁移成功重写配置去除明文，并从内存对象删除秘密字段。
13. **密钥链操作与配置写入要尽量一致**：更新/新增配置失败时回滚或清理刚写入的密钥链条目；删除连接时同时删密钥链条目（删除凭据失败只记警告，不回滚已提交配置）。
14. **known_hosts TOFU 失败关闭**：文件损坏 → 拒绝连接并报告，不能当作空文件覆盖；指纹不匹配 → 拒绝并给出期望值/实际值；lastSeen 每小时最多更新一次，写入失败仅警告不影响已信任连接。
15. **日志绝不写 stdout/stderr**；先创建私有目录/文件再打开 sink；轮转保留一个备份 `.1`；I/O 预览需 debug 级别与 `LOG_IO=1` 同时满足，且做脱敏（password/passwd/passphrase/token/secret/api_key、`sshpass -p`、`Bearer`），去除 ANSI 与非可打印字符并截断（500 字符）。
16. **SFTP 路径解析**：Windows 本地路径（盘符、UNC、反斜杠、`~`）与远端 POSIX 路径不能混用 `PathBuf`；远端解析/拼接/父目录必须是 POSIX 语义。
17. **排序与过滤**：先目录后文件、名称不区分大小写；隐藏 `.` / `..`；默认隐藏 Windows 系统文件且可切换。
18. **取消传输必须删除半成品文件**；关闭 tab 必须取消进行中的传输。
19. **终端/窗口退出必须恢复终端模式**（raw mode 关闭、鼠标捕获关闭、退出 alternate screen、光标显示），包括 panic 路径。
20. **`lastConnectedAt`** 连接成功时更新并尽力持久化，失败只记日志。
21. **连接失败/断开自动关闭对应终端 tab**，全部关闭后显示 Idle 而非退出应用。
22. **列表选中与滚动**：上下移动必须保证选中项可见；切换 tab 或 panel 不丢失各自选中/路径状态。

---

## 6. 持久化与兼容格式

### 6.1 路径（建议保持旧版目录以无缝迁移）

- 数据目录：`~/.ssh-cli/`（Windows `%USERPROFILE%\.ssh-cli\`）。定义为常量便于以后改名；**v1 沿用旧路径**，让旧用户的连接配置、known_hosts、密钥链条目直接可用。
- 配置文件：`~/.ssh-cli/config.json`
- 主机密钥：`~/.ssh-cli/known_hosts.json`
- 日志：`~/.ssh-cli/rust-ssh.log`（轮转 `rust-ssh.log.1`）。也可以继续写 `ssh-cli.log`，但新名字更清晰；日志不是兼容契约。
- 私有权限：目录 `0700`、文件 `0600`（Windows 上尽力而为，Unix 上强制设置）。

### 6.2 `config.json`

JSON 数组，每项字段（camelCase 必须保持一致）：

```json
[
  {
    "id": "uuid-v4",
    "name": "My Server",
    "host": "192.168.1.100",
    "port": 22,
    "username": "root",
    "authType": "key",
    "privateKeyPath": "~/.ssh/id_ed25519",
    "passphrase": "（绝不能落盘，仅内存/密钥链）",
    "password": "（绝不能落盘，仅内存/密钥链）",
    "createdAt": "2027-01-01T00:00:00.000Z",
    "lastConnectedAt": "2027-01-02T03:04:05.000Z"
  }
]
```

校验规则（对应 `schema.ts` 单测）：

- 顶层必须是数组；JSON 解析失败 / 非数组 → 报错。
- 每项必须对象；`id`、`name`、`host`、`username` 非空字符串。
- `port`：JSON 整数 1–65535，或 trimming 后纯数字字符串且范围合法（`"22"` 可接受；`"22abc"`、`true`、`[22]` 拒绝）。
- `authType` 只能是 `"key"` 或 `"password"`。
- `privateKeyPath` 可选字符串；`passphrase` / `password` 可选，空字符串视为 `None`（旧版 optionalSecret）。
- `createdAt` 缺省 `1970-01-01T00:00:00.000Z`；`lastConnectedAt` 可选字符串。
- `id` 重复 → 报错。
- 写入永远 `stripSecrets`：输出不包含 `password` / `passphrase` 键；`serde_json::to_string_pretty` 2 空格缩进（与旧版格式大体一致即可，但键必须省略而不是写 null）。
- 原子写：同目录临时文件写入 → `sync_all`（fsync）→ rename 覆盖 → 设权限；失败清理临时文件且不破坏旧文件。写操作用队列/互斥串行化。

### 6.3 密钥链（OS Credential Storage）

- 旧版调用 `Bun.secrets`：`service = "ssh-cli"`，`name = "<connectionId>:password"` 或 `"<connectionId>:passphrase"`。空值/`None` 表示删除。
- Rust 使用 `keyring` crate 时，**必须先在真实 Windows 上验证 Bun.secrets 写入的 Credential Manager target 命名规则与 keyring 是否一致**；若不一致：
  - 记录旧条目读取适配器（一次性迁移到新的 keyring 命名，并删除或保留旧条目）；
  - 绝不能出现「旧版保存的密码升级后读不出来且不提示」的情况；至少给出明确错误并允许在编辑表单重新输入保存。
- 抽象 `CredentialStore` trait（get/set/delete/delete_all）便于单测注入 mock，并把 keychain 失败包装为可读错误：
  - `OS keychain read failed: ...` / `write failed: ...` / `delete failed: ...`
  - `Could not read the password from the OS keychain: ...`
- 迁移：加载时若发现条目带明文 `password` 或 `passphrase`，逐个写入密钥链后原子重写 config（去除明文）；任一写入失败则整体不修改配置文件（下次启动重试）并记警告；成功从内存中清除字段。

### 6.4 `known_hosts.json`

对象：键为 `host:port`（IPv6 用 `[addr]:port`），值为：

```json
{
  "192.168.1.100:22": {
    "fingerprint": "SHA256:<base64 无 = padding>",
    "firstSeen": "2027-01-01T00:00:00.000Z",
    "lastSeen": "2027-01-01T00:00:00.000Z"
  }
}
```

- 指纹：服务端公钥原始 blob 的 SHA-256（base64 去 `=` 填充），前缀 `SHA256:`（OpenSSH 风格）。`russh` 提供的 `PublicKey::fingerprint(HashAlg::Sha256)` 需确认输出格式一致（无 padding、`SHA256:` 前缀），否则自行对公钥字节做 `sha2` + `base64::STANDARD_NO_PAD` 拼接。
- 行为：
  - 新主机：自动信任并写入（status=new），记录 `firstSeen`/`lastSeen`，日志 warn 记录已固定指纹；
  - 已存在且指纹相同：status=trusted；若 `lastSeen` 超过 1 小时（或不可解析）则刷新并原子写入；写失败只 warn 不影响连接；
  - 指纹不同：拒绝连接，错误信息包含 host:port、期望指纹、实际指纹、文件路径与处理建议；
  - 文件不可读/损坏：拒绝连接（fail closed）并报告文件路径与原因。
  - 文件写入需串行锁（多 tab 同时连接可能并发写）。
- Windows 特殊：主机密钥回调在 `russh::client::Handler::check_server_key` 中同步返回成功/失败。TOFU 校验需要读写文件：可以在回调中使用阻塞文件 I/O（单次极小 JSON），或预加载后由阻塞任务完成；确保同一连接不会因异步回调死锁。

### 6.5 日志

- 文件：`~/.ssh-cli/rust-ssh.log`，权限 `0600`。
- 格式：
  ```text
  [2027-01-01T01:02:03.456Z] [INFO   ] [rust-ssh.ssh] Connecting to SSH server host=... port=22 username=...
  ```
  （级别左对齐 7 字符，模块前缀 `rust-ssh.<module>`；消息模板稳定可读。）
- 级别：`trace | debug | info | warning | error | fatal`，默认 `info`。
- 轮转：文件 > 2 MiB 时删除旧 `.1`，把当前文件重命名为 `.1`，继续写新文件；启动时及运行时写入前检查。
- I/O 预览：仅 `debug` 启用且 `RUST_SSH_LOG_IO=1`（兼容 `SSH_CLI_LOG_IO=1`）；格式 `[IN|OUT] (NB): preview`；脱敏正则参考 §5 第 15 条；去掉 ANSI 转义；非可打印字符替换为 `·`；最多 500 字符。
- 日志异步或同步需保证不阻塞 TUI 帧；不得因日志失败导致 TUI 崩溃（静默忽略写失败）。
- 不在日志中记录密码/口令/私钥内容/完整密钥链值；`ConnectionConfig` 的 Debug 实现必须手动脱敏 secret 字段。

---

## 7. TypeScript → Rust 对照映射

| ssh-cli (TS/Bun) | rust-ssh (Rust) | 关键差异 |
|---|---|---|
| `index.ts` 入口 | `main.rs` + `logging.rs` | clap 参数、tokio runtime、TerminalGuard |
| `app.ts` App 类 | `app.rs` 状态机 | `Event`/`Action` 枚举 + `tokio::select!` 主循环 |
| `OpenTUI Box/Text/ScrollBox` | ratatui `Layout`/`Paragraph`/`List`/`Block`/自定义 Widget | 无 Proxy/节点解析，状态与绘制分离 |
| `EmbeddedTerminalRenderable`（Ghostty VT） | `alacritty_terminal`/`vt100` + 自绘 widget | 见 §9 风险；行为对齐 PageUp/备用屏/选区 |
| `ssh2-no-cpu-features` | `russh` | 纯 Rust，async，独立连接任务 |
| `SftpClient`（ssh2 SFTP） | `sftp/client.rs`（russh-sftp） | 大文件流式 copy + CancellationToken |
| `Bun.secrets` | `keyring` | 需验证 target 命名兼容性 |
| `LogTape` | `tracing` + 自定义 writer | 相同格式/轮转/脱敏 |
| `keymap/bindings.ts` | `keymap/bindings.rs` 静态 `&[Binding]` | 使用 `ActionId` 枚举 + 谓词 `fn(&KeyContext)->bool` |
| `form-model.ts` 纯函数 | `ui/form_model.rs` | 直接移植单测用例 |
| `password-field.ts` 纯逻辑 | `ui/password_field.rs` | 输入事件抽象成 `KeyInput` 便于单测 |
| `alt-screen.ts` | `ssh/alt_screen.rs` | 直接移植正则/状态机与测试 |
| `command-parser.ts` / `paths.ts` | `sftp/command.rs` / `sftp/paths.rs` | POSIX 与 Windows 路径分支明确 |
| `file-list.ts` | `sftp/file_list.rs` | Windows 属性用 `MetadataExt::file_attributes`；无需 `attrib` 子进程（测试仍覆盖回退语义） |
| `settings` config 存取 | `storage/*.rs` | 原子写 + 队列；serde 自定义校验保留「严格」行为 |

---

## 8. 实施里程碑

> 每个里程碑都必须 `cargo fmt --check`、`cargo clippy -- -D warnings`、`cargo test` 通过；Windows 上手动冒烟通过再进入下一阶段。建议按以下顺序提交，不引入未测试的大块代码。

### M0 — 工程骨架与基础（0.5–1 天）

- `cargo init --name rust-ssh`，配置依赖、`rust-toolchain.toml`（稳定版）、`.gitignore`（`/target`）。
- `main.rs`：clap `--log-level`，日志初始化（目录创建/权限/轮转），TerminalGuard，ratatui 最小界面（空布局）可启动 `Ctrl+Q` 退出。
- `ui/theme.rs` 颜色 token、模块目录骨架、CI（fmt/clippy/test/build Windows）。
- 验收：`cargo run` 进入全屏 TUI，退出后终端恢复正常；错误路径不残留 raw mode。

### M1 — 数据层、侧边栏、表单与密钥链（1–2 天）

- `types.rs`、`storage/schema.rs`（全部校验/strip/secrets 测试，移植 `tests/storage/*`）。
- `storage/config.rs` 原子写 + 权限；`credentials.rs` trait + keyring + mock；`connections.rs` CRUD、队列、回滚、旧明文迁移（用 `tempfile` 与 mock 凭据存储测试，移植 `connections.test.ts` 语义）。
- 侧边栏渲染与键鼠交互；连接表单（含密码掩码、输入编辑、验证、错误显示）；确认框；工具栏按钮；状态栏。
- 验收：能新增/编辑/删除连接并落盘 `config.json`（不含明文秘密）；重启数据保留；损坏 JSON 报错且不被覆盖；key 切换 password 时旧条目清理与失败回滚生效。

### M2 — SSH 连接、终端模拟与单 tab 会话（2–3 天）

- `ssh/auth.rs`（私钥读取/缓存/默认 key 发现/agent 回退，移植 `auth.test.ts`）。
- `ssh/known_hosts.rs`（格式/TOFU/失败关闭/每小时刷新，移植 `known-hosts.test.ts`）。
- `ssh/connection.rs`（russh 连接、主机密钥回调、密码/密钥认证、10s 超时、断开 5s 强制、状态事件）。
- 终端模拟器封装、渲染 widget、键盘编码、resize、scrollback、alt-screen 跟踪（移植 `alt-screen.test.ts`）。
- 从侧栏 Enter 建立终端 tab，标题 `SSH: user@host`，连接状态覆盖显示；shell 退出自动关闭 tab。
- 验收：对真实 Linux OpenSSH 服务端完成密码与 ed25519 密钥（含 passphrase）登录；TOFU 首次固定、改 key 拒绝；运行 `vim`/`htop`/`less` 备用屏 PageUp/PageDown 正确；窗口缩放无花屏。

### M3 — 多标签、键位系统、帮助与鼠标（1.5–2 天）

- `keymap` 数据表/匹配器/上下文与动作分发表（移植 `matcher.test.ts` 语义 + 新增 full table 完整性测试）。
- Tab 管理（`tab_manager.rs`、`tab_navigation.rs`，移植对应测试）：F2–F12、Alt+↑↓、双击关闭、关闭全部回 Idle、多终端并存隔离。
- 帮助弹窗（自动从 bindings 生成、滚动、可拖动）；焦点切换 Alt+←/→；可拖分隔线；鼠标选择/复制/右键粘贴/工具栏/密码眼睛。
- 验收：§4.6 快捷键表逐项人工核对通过；模态屏蔽后台；拖选只复制可见 tab；`Ctrl+C` 进远端、`Ctrl+Q` 退出。

### M4 — SFTP 双栏浏览与命令系统（2–3 天）

- `sftp/paths.rs`、`command.rs`（解析/引号/反斜杠/补全/目标解析/防自嵌套，移植 `command-parser.test.ts`、`paths.test.ts`）。
- `sftp/file_list.rs`（本地读取并发 stat/排序/格式化/隐藏系统文件；`file-list.test.ts`）。
- `sftp/client.rs`（russh-sftp：readdir、symlink 解析、stat/mkdir/rmdir/unlink/rename/realpath）。
- `sftp/tab.rs` 双栏状态机：浏览导航、面板切换、命令模式（持久、历史 100、补全）、TTL/世代、`Ctrl+E` 独立连接打开 SFTP tab、`Ctrl+U/D` 预填。
- 验收：连接真实服务端浏览本地/远端目录；所有 8 个命令与补全工作；`Esc`/路径/排序/隐藏行为符合 §4.5；关闭 SFTP tab 不影响其他 tab；连接失败不创建 tab 并显示错误。

### M5 — 传输进度、取消与收尾（1–2 天）

- `upload`/`download` 流式实现：进度（百分比/字节/速度，约 100ms 节流）、取消（Esc 优先、清理半成品）、关闭 tab 中止、失败提示、列表刷新。
- 大文件与目录边界（空文件、0 字节、无权限、目标已存在），命令模式与传输中 Esc 行为矩阵。
- 日志脱敏与 I/O 预览、`--log-level`、轮转测试（移植 `logger.test.ts` 语义）。
- 帮助/README 快捷键生成脚本（若保留 README）与文档验收。
- 验收：Windows 上构造大文件（如 200 MB）上传/下传中按 Esc 取消无残留；传输中关闭 tab 同样清理；日志不泄露密码。

### M6 — 兼容性加固与发布（1 天）

- 用旧版 `~/.ssh-cli/config.json` / `known_hosts.json` 实机升级测试：旧连接自动可用、旧明文秘密迁移、旧密钥链读取（含 §6.3 适配确认）。
- 手工测试矩阵（Windows Terminal、VS Code terminal、至少一个 Linux 服务端 + 一个 Windows OpenSSH 服务端）：认证/主机密钥/shell/vim/htop/中文宽字符/paste/鼠标/多 tab/SFTP 全命令/取消。
- `cargo build --release` 产出单文件 `rust-ssh.exe`；确认无运行时 DLL 依赖（除系统库）；体积与启动时间记录。
- 清理 TODO，决定是否在 README 记录已知限制（例如键盘关闭 tab 是否新增绑定）。

---

## 9. 测试策略

### 9.1 纯逻辑单测（优先移植原测试）

对照原 `tests/` 目录，至少覆盖：

- `storage/schema`：合法/非法 port、authType、重复 id、stripSecrets 序列化。
- `storage/connections`：CRUD、损坏文件 fail closed、密钥链增删改回滚、旧明文迁移成功/失败保留。
- `ssh/known_hosts`：IPv6 键、指纹格式、新主机固定、不匹配拒绝、lastSeen 刷新节流、损坏 fail closed、串行写。
- `ssh/auth`：`~` 解析、默认 key 顺序、无 key 回退 agent、读取失败明确报错、缓存（mtime/size）。
- `ssh/alt_screen`：单模式、组合参数、跨 chunk 切分、1048 忽略、同块 h→l 顺序。
- `keymap/matcher`：键规范化（Alt 方向键序列）、修饰键约束、scope 优先级与 when 条件（尤其 SFTP Esc 两个分支顺序）。
- `ui/form_model` 与 `password_field`：验证文案、默认值、构建 config 裁剪无关字段、掩码编辑（替换模式/光标/粘贴去换行）。
- `sftp/command-parser` & `paths`：引号、转义、Windows 路径保留、upload/download 目标解析、拖尾分隔符、自嵌套检查、补全 scope、`~` 展开、UNC。
- `sftp/file-list`：排序、隐藏过滤、大小/时间格式化、行格式、symlink 分类（本地回退 lstat）、attrib 解析若保留。
- `tab_navigation`：空列表、单 tab、首尾循环、跳转越界保护。

### 9.2 TUI 渲染测试

- 使用 `ratatui::backend::TestBackend` 对每个组件做快照式断言（关键文本、选中高亮、边框焦点、弹窗遮挡、状态栏色意）。
- 使用纯状态机测试覆盖 `App` 的键位路由：给定模态/焦点/上下文，断言产生的 `Action` 或状态变化；未匹配键在 terminal 下产生「发送字节」而非丢弃。

### 9.3 手工/集成测试矩阵（发布前必跑）

- 认证：密码、ed25519 无口令、ed25519 带口令、RSA（如服务端允许）、默认 key 自动发现、无 key + agent。
- 主机密钥：首次连接固定、同 key 复用、服务端换 key 被拒绝、known_hosts 损坏拒绝连接。
- Shell：bash/powershell（Windows OpenSSH）、`vim`/`less`/`htop` 备用屏翻页与退出、`tmux`、窗口 resize、长输出 scrollback、中文/emoji 宽字符、bracketed paste 多行粘贴。
- 键位：`Alt+↑/↓/←/→`、`F2–F12`（Windows Terminal 与 VS Code terminal 各跑一次）、`Ctrl+C`、`Ctrl+V`、`Shift+PageUp/PageDown`。
- SFTP：双栏导航、Tab 切换、8 个命令、引号/空格/中文文件名、路径补全、Windows 盘符/UNC、隐藏系统文件切换、上传/下载/大文件/取消/关闭 tab 清理、symlink 目录进入。
- 异常：断网/服务端关闭连接、SFTP 连接失败、密钥链不可用/拒绝、只读配置目录、日志不可写。
- 数据兼容：用旧版生成的 config/known_hosts/凭据启动新版，确认连接成功且无明文回写。

### 9.4 CI 建议

- Windows runner：`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`、`cargo build --release`。
- `cargo deny` 或至少检查依赖许可证（原项目 MIT，保持 MIT LICENSE；新仓库补 `LICENSE`）。
- 缓存 cargo registry 与 target 以缩短构建。

---

## 10. 风险与待确认事项

| 风险/问题 | 影响 | 建议处理 |
|---|---|---|
| `russh` 与部分 OpenSSH 服务端的算法/密钥兼容性（旧 RSA、ssh-rsa、agent named pipe） | 登录失败 | M2 尽早用真实服务端矩阵验证；配置 `Preferred` 算法；文档记录最低要求；必要时为 agent 增加 Windows named pipe (`\\.\pipe\openssh-ssh-agent`) 支持 |
| `keyring` 与 `Bun.secrets` 在 Windows Credential Manager 的 target 命名不一致 | 老用户密码读不到 | 在 Windows 上用 `cmdkey /list` / Credential Manager 核对；实现兼容读取或一次性重新输入；写专项迁移测试 |
| VT 模拟器（`alacritty_terminal`/`vt100`）功能与 Ghostty 有差异（鼠标协议、字符渲染、备用屏、scrollback 选区） | 终端显示/操作差异 | M2 尽早纵向切片验证 vim/htop/tmux/less、宽字符、滚动与选择；把原 `alt-screen` 测试搬过来；必要时自写 widget |
| Windows 控制台下 `Alt+方向键`、F 键、Ctrl+Shift 编码差异 | 快捷键失效 | 使用 crossterm 事件并跑 Windows Terminal + VS Code 矩阵；匹配器兼容 ESC 前缀序列 |
| 终端选择复制（拖选 + 自动复制 + OSC52/系统剪贴板）实现复杂度 | 复制粘贴体验下降 | M3 单独评估；优先确保终端右键粘贴、表单粘贴、文本拖选可用；选择范围限制在可见活动 tab |
| 中文/CJK 宽字符与输入法（IME） | 布局错位/输入丢失 | 使用 unicode-width；crossterm Windows 支持 IME 需 `EnableVirtualTerminalInput` / `crossterm::event::EnableBracketedPaste` 等验证，手工测试中文输入 |
| 旧版配置路径沿用 vs 改名（`~/.ssh-cli` vs `~/.rust-ssh`） | 兼容性 | v1 默认沿用 `~/.ssh-cli`（数据兼容优先），路径常量集中；是否迁移到 `~/.rust-ssh` 由用户确认 |
| 是否给 tab 关闭增加键盘快捷键 | 原版已知问题 | 默认保持鼠标双击；若用户需要可从候选 `Alt+W`/`Ctrl+W`/`Shift+F4` 中确认一个（避开宿主终端复制冲突） |
| 原 `cd` 命令与 `rm` 确认等细节 PRD 与实现不一致 | 行为偏差 | 以 `src/sftp/sftp-tab.ts` + `tests/sftp/` 为准，重写前逐条核对并在本文档补充最终决策 |
| 大文件传输性能/内存占用 | 卡顿/占内存 | 使用固定缓冲（如 32–64 KiB）流式读写，不整文件读入；进度事件节流；tokio task 独立阻塞 I/O 用 `spawn_blocking` 或异步文件 |

### 需要向用户确认的开放问题

1. 数据目录：沿用 `~/.ssh-cli`（推荐，无缝兼容旧数据）还是改为 `~/.rust-ssh`？
2. 是否为关闭 tab 新增键盘快捷键？若需要选哪个键位？
3. 版本号/许可证：保持 MIT 与原仓库一致？
4. 最低支持的 SSH 服务端/算法范围（是否必须兼容老旧 `ssh-rsa`、RSA 私钥格式 PEM？）以及是否需要非 Windows 平台编译通过（Linux/macOS 可后置）。

---

## 11. 完成定义（Definition of Done）

- [ ] `rust-ssh.exe` 单文件可运行，不依赖 Bun/Node/OpenTUI/外部 DLL。
- [ ] §4.6 全部键盘/鼠标行为通过手工矩阵测试，与原版 `bindings.ts` 一致。
- [ ] 连接 CRUD、key/password 认证、默认 key 发现、agent 回退、TOFU 主机密钥校验全部工作。
- [ ] 多标签终端：VT 渲染、PTY resize、scrollback、备用屏翻页路由、复制粘贴、中文宽字符正常。
- [ ] SFTP 双栏：浏览、Tab 切换、8 个命令、命令补全、历史、隐藏切换、传输进度/取消/清理全部工作。
- [ ] 数据兼容：原 `config.json` / `known_hosts.json` / 密钥链可读取或平滑迁移，配置文件绝无明文密码/口令落盘。
- [ ] 日志：文件格式、级别、2 MB 轮转、I/O 脱敏与开关符合 §6.5，TUI 期间无 console 输出。
- [ ] 测试：§9.1 纯逻辑测试全部移植并通过；关键 UI 状态/键位路由有自动化测试；CI（fmt/clippy/test/release build）在 Windows 上通过。
- [ ] 终端退出（正常/异常/panic）后 raw mode、鼠标、备用屏、光标状态均正确恢复。
- [ ] 文档：`README`（用法/快捷键/已知限制）与本文档保持同步；快捷键表由 `bindings.rs` 生成或测试校验。
```
