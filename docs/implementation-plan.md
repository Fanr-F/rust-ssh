# rust-ssh 实施计划（TDD 执行版）

> 本文档是 `docs/rewrite-plan.md` 的落地计划，记录实施顺序、已确认的设计决策、测试清单与验收命令。
> 行为唯一参照仍是 `D:\Code\ssh-cli` 的 `src/` 与 `tests/`。

## 0. 已确认的决策

| 开放问题 | 决策 | 依据 |
|---|---|---|
| 数据目录 | 沿用 `~/.ssh-cli`（Windows `%USERPROFILE%\.ssh-cli`） | 与旧版 `config.json` / `known_hosts.json` / Credential Manager 无缝兼容；路径集中在 `storage::paths` |
| 关闭 tab 键盘快捷键 | v1 不新增；保留 `tab.close` 动作但不在 `BINDINGS` 里绑定，鼠标双击关闭 | 避免与 Windows Terminal / VS Code 的复制键冲突；与原版 README 的 Known Issues 一致 |
| 许可证 | MIT | 与原仓库一致 |
| 平台优先级 | Windows 优先；核心逻辑不依赖平台专有 API，非 Windows 可编译 | Linux/macOS 手工验收后置到后续版本 |
| SSH 加密后端 | `russh` 使用 `ring` feature（禁用默认 `aws-lc-rs`） | 当前环境无 CMake/NASM；`ring` 为纯 Rust/汇编友好构建，不引入 C 工具链 |
| 旧版 `ssh-rsa` / PEM | 启用 `russh` 的 `key-rsa`、`key-ecdsa`、`key-encryption`、`hash-sha1`；`id_dsa` 仅在发现顺序中保留（未启用 DSA 时给出明确读取错误） | 覆盖 ed25519 / ECDSA / RSA（含加密）与 OpenSSH 新格式 |

### Windows 凭据兼容实测结论

在 Windows 上用 `bun -e "Bun.secrets.set({service:'rust-ssh-probe-svc', name:'conn123:password', ...})"` 配合 `cmdkey /list` 实测：

- Bun 写入的 target 为 `LegacyGeneric:target=<service>/<name>`，即 `ssh-cli/<connectionId>:<kind>`；
- Windows 用户名（user）为 `<name>`，即 `<connectionId>:<kind>`；
- 现有旧版条目示例：`LegacyGeneric:target=ssh-cli/82188100-...:password`。

`keyring` v4 默认 Windows target 是 `<user>.<service>`，与旧版不兼容。因此：

- Credential 适配层抽象为 `CredentialStore` trait；
- Windows 实现使用 `keyring-core` + `windows-native-keyring-store`，通过 `target` modifier 精确写入 `ssh-cli/<id>:<kind>`，username 写入 `<id>:<kind>`，与 Bun 100% 一致；
- 读取时若精确 target 不存在，再尝试 `keyring` 默认规则候选（`<id>:<kind>.ssh-cli`），保证任何历史变体都能被提示或读取；
- 非 Windows 使用 `keyring` v1（system keychain / Secret Service），service=`ssh-cli`、user=`<id>:<kind>`。

## 0.1 总体架构与数据流

```text
┌──────────────────────────── crossterm 事件线程 ────────────────────────────┐
│ Key / Paste / Mouse / Resize ──► mpsc<AppEvent::Terminal>                  │
└───────────────────────────────────┬────────────────────────────────────────┘
                                    ▼
┌──────────────────────────── App（单线程状态机）────────────────────────────┐
│ handle_key / handle_paste / handle_mouse / handle_resize / handle_app_event │
│   ├─ keymap::resolve：system → 模态 → global → 当前焦点                     │
│   ├─ 表单/确认框/帮助/侧栏/终端/SFTP 状态转换                               │
│   ├─ 生成 AppEffect（连接、加载目录、执行 SFTP 命令、断开…）                 │
│   └─ draw(frame) → ratatui Buffer                                          │
└───────────────┬───────────────────────────────────────▲────────────────────┘
                │ AppEffect（由 main 消费并 spawn）       │ AppEvent（mpsc）
                ▼                                       │
┌──────────────────────────── tokio 后台任务 ─────────────────────────────────┐
│ ssh::connection::spawn_terminal_session → SshHandle(tx, closed) + SshEvent  │
│ sftp::client::SftpClient.invoke → SFTP 目录操作/命令执行/流式传输            │
│ sftp::tab::execute_plan → CommandOutcome + 进度事件 + 确认请求（oneshot）    │
└─────────────────────────────────────────────────────────────────────────────┘
```

设计原则：

1. **App 不 `.await` 网络或大文件 I/O**。目录加载、SFTP 命令和传输均为后台任务，结果通过 `AppEvent` 回到主循环；每个事件携带 `tab_id`（目录加载还带 generation token），过期事件直接丢弃。
2. **纯逻辑与 TUI 解耦**。`storage`、`ssh::auth`、`ssh::known_hosts`、`ssh::alt_screen`、`keymap`、`sftp::paths/command/file_list`、`ui::form_model/password_field` 不依赖 ratatui/crossterm，可直接移植原 TS 单测。
3. **渲染只读状态**。所有跨帧 UI 元数据（工具栏/tab/按钮命中矩形、终端区域、SFTP 面板视口高度）在 `draw` 时写回 `App`，供鼠标命中与翻页步长使用。
4. **单一清理路径**。关闭 tab = 取消 CancellationToken → 从 `tabs` 移除 → 选择相邻 tab → 触发 `Effect::Disconnect/CloseSftp`；`Session` 事件晚到因 tab 不存在或 generation 不匹配被忽略。

### 事件协议

| 方向 | 类型 | 关键字段 |
|---|---|---|
| UI → App | `handle_key(RawKey)` | name/sequence/ctrl/shift/meta |
| App → main | `AppEffect::Connect` | tab_id、已解析凭据的 config、cols/rows |
| App → main | `AppEffect::OpenSftp` | tab_id、origin_tab_id、config |
| App → main | `AppEffect::LoadLocal/LoadRemote` | tab_id、token、path、hide_system/home |
| App → main | `AppEffect::CompletePath` | tab_id、`CompletionRequest` |
| App → main | `AppEffect::ExecuteSftpPlan` | tab_id、`SftpPlan`、`ExecContext`、CancelToken |
| App → main | `AppEffect::Disconnect / CloseSftp / Quit` | 句柄或客户端 |
| 后台 → App | `SshEvent` | Connected / ShellReady / Data / Error{kind,message} / ShellClosed / Closed |
| 后台 → App | `SftpLocalLoaded/RemoteLoaded` | token、path、`Result<Vec<FileItem>, String>` |
| 后台 → App | `SftpCommandProgress/Finished` | transfer_id、transferred/total/label、`CommandOutcome` |
| 后台 → App | `SftpCompletionFinished` | request_id、`Vec<CompletionCandidate>` |
| 后台 → App | `ConfirmRequested` | `ConfirmRequest` + `oneshot::Sender<bool>` |

### App 状态结构

```rust
pub struct App {
    store: Option<Arc<ConnectionStore>>,
    connections: Vec<ConnectionConfig>,
    selected_connection: usize,
    live_connections: HashSet<String>,
    focus: FocusZone,                  // Sidebar | Terminal | Sftp
    sidebar_width: u16,
    tabs: Vec<Tab>,                    // 保序，F2–F12 按此顺序
    active_tab: Option<String>,
    form: Option<FormModal>,
    confirm: Option<ConfirmModal>,
    help: Option<HelpModal>,
    status: StatusMessage,
    status_set_at: Instant,
    idle_error: Option<String>,
    effects: Vec<AppEffect>,
    should_quit: bool,
    // 渲染命中区域
    last_terminal_area: Rect,
    last_sftp_local_area: Rect, last_sftp_remote_area: Rect,
    toolbar_hits: Vec<(ToolbarAction, Rect)>,
    tab_hits: Vec<(String, Rect)>,
    help_drag: Option<DragState>,
    divider_drag: bool,
    terminal_drag: Option<(u16, u16)>,
}
```

### 键位路由（单一路径）

```text
resolve(raw_key, ctx):
  scopes = if help_open      { [System, Help] }
           else if confirm   { [System, Confirm] }
           else if form      { [System, Form] }
           else              { [System, Global, focus_scope] }
  依次在每个 scope 中 find_binding(scope, normalized_key, ctx)（按表内顺序，先检查 when）
  命中：
    - System: app.quit / help.toggle（任何模态下都生效）
    - owner=component：转交当前模态 / SFTP tab
    - 其余：执行 App action
  未命中：
    - Confirm：吞掉
    - Help：命中 any → help.close
    - Form：交给当前输入控件（文本框 / 掩码密码 / Passphrase）
    - SFTP：无操作（命令模式可打印字符由 SFTP 状态机插入）
    - Terminal：编码为 xterm 字节发给远端 shell（绝不吞键、不 preventDefault）
```

### 终端模拟与渲染

- `TerminalEmulator` 封装 `vt100::Parser`（`rows/cols` 非零、scrollback 10,000 行）：
  - `feed(&[u8])`、`resize(rows, cols)`、`scroll_up/down(lines)`、`scroll_to_bottom()`；
  - `screen()` 提供 cell/cursor/alt-screen/bracketed-paste/application-cursor/mouse 模式；
  - 选区以当前视口 `(row, col)` 坐标表示，文本抽取逐行 trim 尾部空格；只在活动 tab 上收集。
- `TerminalWidget` 自绘：遍历 cell，按 `contents()`/宽字符/颜色/粗体斜体下划线反色写入 ratatui `Buffer`；默认色映射 Tokyo Night 文本/面板背景；光标在活动 tab 且 `focus==Terminal`、`!hide_cursor` 时调用 `Frame::set_cursor_position`。
- `alt_screen.rs` 独立于 vt100，保留原 TS 状态机与全部单测，作为 PageUp/PageDown 路由依据。
- 输入编码 `terminal::input::encode_key(key, app_cursor)`：可打印字符、Ctrl 组合、Alt 前缀、方向键/Home/End/PageUp/PageDown/Insert/Delete、F1–F12、Shift/Ctrl 修饰方向键。`encode_paste(text, bracketed)` 仅在远端开启 bracketed paste 时包裹 `ESC[200~…ESC[201~`。

### SSH 会话任务

```text
spawn_terminal_session(plan, known_hosts, cols, rows, event_tx, tab_id) -> SshHandle
  task:
    timeout(10s, tcp/russh connect + check_server_key + authenticate)
      ├─ 失败 → emit Error{class, message} → closed.cancel()
      └─ 成功 → emit Connected
    open channel → request_pty(xterm-256color, cols, rows) → request_shell
      ├─ 失败 → emit Error → closed.cancel()
      └─ 成功 → emit ShellReady
    loop select! {
      cmd = cmd_rx.recv():
        Input(bytes)  → channel.data_bytes(bytes)
        Resize(c,r)   → channel.window_change(c, r, 0, 0)
        Close         → break
      msg = channel.wait():
        Data/ExtendedData → emit Data
        Eof/Close/None    → emit ShellClosed → break
    }
    timeout(5s, handle.disconnect(...)) ; emit Closed ; closed.cancel()
```

Host key 校验在 `client::Handler::check_server_key` 内调用 `KnownHostsStore::verify`；错误文本保存在共享槽，连接失败时优先归类为 `HostKeyError`。认证失败归类 `AuthenticationError`，总超时归类 `ConnectionTimeoutError`。

### SFTP 状态机（同步状态 + 异步执行器）

- `SftpState`（纯同步、可单测）：
  - 双面板 `PanelState { current_path, items, selected_index, viewport_height, scroll_offset }`；
  - `active_side`（默认 Remote）、`cmd_mode / cmd_buffer / cmd_cursor / history(≤100) / history_idx`；
  - `transfer: Option<TransferState { id, cancel, label, file_name, direction, transferred, total }>`；
  - `local_token / remote_token`（generation）、`last_refresh`（2s TTL）、`refresh_inflight`；
  - `show_system_files`（默认 false）、`remote_home`、`pending_completion`、`last_status`、`destroyed`。
- `SftpState` 同步方法：`handle_browse_key`、`handle_command_edit_key`、`begin_load_local/remote`、`apply_local_load/remote_load`、`apply_completion`、`begin_transfer/finish_transfer/cancel_transfer`、`prepare_command`（→ `SftpPlan`）、`build_completion_request`。
- `plan_command(state, input, local_home)` 纯函数生成 `SftpPlan`：
  `Upload / Download / Mkdir / Delete / Move / ChangeDir / Refresh / Hidden / Status`；
  用法错误、未选中、未知命令在计划阶段直接变成 `Status`。
- `execute_plan(plan, client, ExecContext) -> CommandOutcome` 异步执行器：
  - 需要 stat 的逻辑（目标是否为目录、rm 目标是目录还是文件）在异步上下文中完成；
  - `rm` 通过 `confirm` 回调请求确认；App 侧把回调实现为发送 `ConfirmRequested` 并等待 `oneshot`；
  - 上传/下载使用 64 KiB 缓冲、`tokio::select!` 响应 CancellationToken，取消或失败删除半成品（远端 `unlink` / 本地 `remove_file`）；
  - `CommandOutcome { ok, status, reloads: Vec<ReloadTarget>, finished_transfer }` 回到 App 后统一刷新面板与更新状态栏。
- 补全：
  - 第一 token 同步补全命令名；
  - 路径 token 生成 `CompletionRequest { id, side, directory, prefix, token_prefix, before_parts, after }`，后台列举目录后回传候选；
  - 应用候选：唯一 → 补全并目录加分隔符/文件加空格；多个 → 公共前缀 + `Candidates: ...` 状态。

### SFTP 命令语义最终决策（以 TS 实现 + 测试为准）

| 命令 | 行为 | 关键文案 |
|---|---|---|
| `upload <src> [dest]` | src 展开 `~`，相对本地当前目录解析；dest 省略/`.`/`./` → 远端当前目录+文件名；dest 以分隔符结尾 → 放入目录；dest 无分隔符但 stat 为目录 → 也放入目录 | `Uploaded: name` / `Upload cancelled: name` / `Upload failed: msg` / `Another transfer is running — press Esc to cancel it` |
| `download <src> [dest]` | src 展开远端 `~` 并相对远端当前目录解析；dest 省略/`.`/`./`/`.\` → 本地当前目录+文件名；尾分隔符或已存在目录 → 放入该目录 | `Downloaded: name` / `Download cancelled: name` / `Download failed: msg` |
| `mkdir <name>` | 活动面板当前目录创建 | `Created: name` / `Mkdir failed: msg` |
| `rm [path]` | 无参数用活动面板选中项；目录用 rmdir/remove_dir，文件用 unlink/remove_file；弹确认框，默认 Cancel | 取消 `Delete cancelled`；成功 `Deleted: name`；失败 `rm failed: msg` |
| `mv <src> <dst>` | 活动面板内；dst 为目录（尾分隔符或已存在目录）则移入其中；拒绝相同路径与移入自身/子路径 | `Moved: src → dst` / `Source and destination are the same` / `Cannot move a directory into itself` |
| `cd <path>` | 必须有参数；改变活动面板当前目录并刷新；同时刷新另一侧（保留其路径） | `Changing directory: target...` → `Changed to: current` |
| `refresh` | 强制刷新两侧（绕过 TTL） | `Refreshing...` → `Refreshed` |
| `hidden [on\|off]` | 无参数或非 `off` 即 on；刷新本地面板 | `System files: shown` / `System files: hidden` |
| 其他 | 未知命令 | `Unknown command: <cmd>` |

## 1. 测试驱动流程

每个里程碑按同一循环执行：

1. **红**：先写测试（移植 TS 用例 + Rust 特有回归用例），运行 `cargo test` 确认失败（编译失败或断言失败）。
2. **绿**：写最小实现使测试通过。
3. **重构与验收**：`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`。
4. 记录到本文档验收清单；涉及 TUI 的再运行 `cargo build` 并做可自动化的 `TestBackend` 渲染/状态测试。

## 2. 模块实施与测试清单

### M0 工程骨架与基础

产物：
- `Cargo.toml`、`Cargo.lock`、`rust-toolchain.toml`、`.gitignore`、`LICENSE`
- `src/main.rs`、`src/lib.rs`
- `src/ui/theme.rs`（全部颜色 token 唯一来源）
- `src/logging.rs`

测试（`tests/logging_test.rs`）：
- 日志级别解析：默认 info、全部合法值、未知值/缺值回退并生成 warning。
- 脱敏：`password/passwd/passphrase/token/secret/api_key`、`sshpass -p`、`Bearer`。
- ANSI 去除、不可打印字符替换、500 字符截断、I/O 预览开关（`RUST_SSH_LOG_IO=1` 与兼容 `SSH_CLI_LOG_IO=1`）。
- 2 MiB 轮转只保留 `.1`；私有文件创建；日志不写 stdout/stderr（函数无输出）。
- `ConnectionConfig` 的 `Debug` 不泄露 password/passphrase。

### M1 数据层、表单模型、键位与 TUI 组件

产物：
- `src/types.rs`
- `src/storage/{paths,config,schema,credentials,connections}.rs`
- `src/keymap/{types,matcher,bindings,docs}.rs`
- `src/ui/{form_model,password_field,sidebar,connection_form,confirm_dialog,help_popup,status_bar,tab_bar,toolbar,divider,terminal_panel}.rs`
- `src/app/tab_navigation.rs`

测试：
- `tests/storage_schema_test.rs`：移植 `tests/storage/schema.test.ts` 全部用例（合法/非法 port、authType、重复 id、缺字段、stripSecrets、空秘密）。
- `tests/storage_config_test.rs`：缺失返回 None、原子替换无临时文件残留、失败不破坏旧文件。
- `tests/storage_connections_test.rs`：移植 `connections.test.ts`：失败回滚旧凭据、回滚新建凭据、切换 auth 清理旧凭据、旧明文迁移成功/失败保留、迁移后新增连接保留迁移结果、损坏 JSON fail closed、删除失败只告警不回滚配置、`with_credentials` 文案。
- `tests/keymap_test.rs`：移植 `matcher.test.ts`；新增：Alt 方向键 xterm 序列规范化、F2–F12 排除修饰键、模态 scope 优先级、SFTP Esc 两条 when 顺序、form field 条件、docs 与 BINDINGS 一致性。
- `tests/form_model_test.rs`：移植 `form-model.test.ts` 全部用例；`password_field` 掩码编辑用例。
- `tests/tab_navigation_test.rs`：空列表、单 tab、首尾循环、越界保护。
- `tests/ui_render_test.rs`（TestBackend）：侧边栏条目/选中、状态栏语义色、确认框默认焦点 Cancel、帮助弹窗由 BINDINGS 生成并可滚动、输入框/表单错误文案、Idle 提示、tab bar 标题。

### M2 SSH 基础逻辑、VT 终端模拟

产物：
- `src/ssh/{types,alt_screen,auth,known_hosts,connection}.rs`
- `src/terminal/{emulator,render,input}.rs`

测试：
- `tests/alt_screen_test.rs`：移植全部 6 条用例（常见序列、跨 chunk、组合参数、忽略 1048、同块最后一个 h/l 生效、reset 清 tail）。
- `tests/ssh_auth_test.rs`：移植全部 8 条用例（显式 key、`~` 展开、默认 key 顺序、mtime/size 缓存、agent 回退、无 key 无 agent 错误、读取失败含路径、密码）。
  - 额外：默认 key 顺序（同时存在 id_ed25519 与 id_rsa）；Windows agent 逻辑由 `AuthOptions::from_process()` 单独覆盖。
- `tests/known_hosts_test.rs`：IPv4/IPv6 key、指纹格式稳定且无 `=`、损坏文件拒绝、新主机 pin、同 key trusted、换 key mismatch 含 expected/actual、损坏 fail closed、lastSeen 超过 1 小时刷新且随后节流、写入失败新主机拒绝而 lastSeen 失败仅告警。
- `tests/terminal_test.rs`：VT 解析 ANSI 颜色/光标/宽字符、备用屏（组合 1049;25h）、scrollback 滚动、选区文本、PageUp 路由判定（alt-screen 无 Shift 转发、Shift 本地）、xterm 键编码（字符、Ctrl+C、方向键、PageUp）、paste 换行规范化。

### M3 SSH 真实连接层与 SFTP 纯逻辑

产物：
- `src/ssh/connection.rs`：russh 连接任务（10s ready 超时、5s 断开清理、主机密钥校验、密码/密钥/agent 认证、PTY shell、resize、取消）。
- `src/sftp/{types,paths,command,file_list,client,tab}.rs`

测试：
- `tests/sftp_paths_test.rs`：移植 `paths.test.ts` 全部用例（根父目录、顶层到根、嵌套、尾斜杠、相对/绝对、`..`、`..` 规范化、tilde 保留尾部分隔符、其他路径不变）。
- `tests/sftp_command_test.rs`：移植 `command-parser.test.ts` 全部用例（空白折叠、引号、空 token、反斜杠与 Windows 路径、未闭合引号、命令补全、upload/download 目标、尾分隔符、本地 tilde、mkdir、路径解析、basename、自嵌套、commonPrefix、completion scope 本地/远端/绝对/Windows 盘符/UNC）。
- `tests/sftp_file_list_test.rs`：移植 `file-list.test.ts`（size/time/排序/行格式/本地读取/symlink 悬空/attrib 解析）；新增：Windows `FILE_ATTRIBUTE_SYSTEM` 默认隐藏与 `hidden` 切换、大小写折叠排序稳定。
- `tests/sftp_client_test.rs`：用内存/临时后端移植 `sftp-client.test.ts`（readdir 符号链接解析与排序、点目录过滤、upload/download 内容与进度、取消删除半成品、已取消信号不启动、写错误原样上抛、0 字节/大文件分块）。
- `tests/ssh_connection_test.rs`：用本地 `russh` 测试服务端（或任务状态机）验证密码登录、公钥登录（ed25519 无口令/带口令）、TOFU 首次固定/换 key 拒绝、认证失败归类、超时配置、server 端关闭触发事件、PTY shell 回显与 resize。

### M4 多标签、帮助、鼠标、剪贴板与 App 状态机

产物：
- `src/app/{mod,tab_manager,session,clipboard}.rs` 或 `src/app.rs` + 子模块
- `src/app.rs` 事件/动作分发、键位路由、模态、tab 管理、SFTP 命令执行入口

测试：
- `tests/tab_manager_test.rs`：dispose 幂等、只 disconnect 一次、keep_panel 跳过 idle、clear 返回全部、所有 tab 关闭回 Idle 而非退出、关闭活动 tab 切到剩余 tab。
- `tests/clipboard_test.rs`：移植 `clipboard.test.ts`（可见性过滤、CRLF 规范化、复制成功/失败/空文本、终端/表单/SFTP/无目标粘贴、剪贴板读取失败文案）。
- `tests/app_key_routing_test.rs`：模态屏蔽后台、`Ctrl+C` 在 terminal 发远端不退出、`Ctrl+Q` 退出、F2–F12 裸按跳转、Alt+↑↓ 切 tab、Alt+←→ 焦点切换、help 任意键关闭（F1 system toggle）、confirm 默认 Cancel、SFTP 命令/传输 Esc 优先级、未匹配 terminal 键编码发送。
- `tests/app_lifecycle_test.rs`：连接成功更新 `lastConnectedAt` 并持久化失败只记日志、连接失败/断开自动关闭对应 tab 不影响其他 tab、后台 tab 错误不覆盖前台终端、关闭 SFTP tab 取消传输且不影响终端 tab、全部关闭回 Idle。

### M5 SFTP 双栏状态机、命令、传输

产物：
- SFTP tab 状态机与 UI 渲染；8 个命令；Tab 补全；历史 100；2 秒 TTL；加载 generation；传输进度节流、Esc 取消、关闭 tab 清理半成品。

测试：
- `tests/sftp_tab_test.rs`：移植 `sftp-tab.test.ts` 全部用例（大目录远端加载 + TTL 复用、`cd ~` 远端 home、Esc 取消上传并恢复帮助行、Tab 切换 Local/Remote 且两侧选中/路径独立、按 Enter 执行保持命令模式、历史上下与 100 条上限、Esc 先取消传输再退出命令模式、prefill upload/download、rm 确认、mv 自嵌套拒绝、hidden、未知命令、补全唯一候选/多候选公共前缀/候选列表）。
- `tests/sftp_commands_test.rs`：upload/download/mkdir/rm/mv/cd/refresh/hidden 的完整状态转换测试（使用 fake backend，断言调用、面板刷新、状态文案、取消半成品清理）。

### M6 兼容性、文档与发布验收

- `README.md` / `README.zh.md`：用法、已知限制；快捷键区块由 `src/bin/gen_docs.rs` 或 `cargo run --bin gen-docs` 从 `BINDINGS` 生成，测试校验 README 区块不漂移。
- 兼容性测试：读取旧版 `config.json`（含明文秘密）→ 迁移；`known_hosts.json` 读取；Credential Manager 真实 target 读写（Windows 手工/ignored by default 的集成测试）。
- 手工矩阵脚本/说明（真实 Linux OpenSSH、Windows OpenSSH、Windows Terminal / VS Code）。
- 最终验收：`cargo fmt --all -- --check`、`cargo clippy --all-targets -- -D warnings`、`cargo test`、`cargo build --release`。

## 3. 硬约束回归索引（对应 rewrite-plan §5）

| # | 约束 | 自动化测试 |
|---|---|---|
| 1 | `Ctrl+C` 发远端不退出，退出仅 `Ctrl+Q` | `app_key_routing_test` / `terminal_test` |
| 2 | 无键盘复制粘贴绑定；拖选复制、右键粘贴 | `keymap_test` / `clipboard_test` |
| 3 | 模态优先级，不穿透后台 | `app_key_routing_test` |
| 4 | terminal 未匹配键不吞 | `app_key_routing_test` / `terminal_test` |
| 5 | F2–F12 裸按才切 tab | `keymap_test` |
| 6 | Alt+↑↓ 切 tab、ESC 前缀方向键规范化 | `keymap_test` |
| 7 | 备用屏 PageUp/PageDown 转发，Shift 强制本地 | `terminal_test` / `app_key_routing_test` |
| 8 | 备用屏跟踪忽略 1048、组合参数、跨 chunk | `alt_screen_test` |
| 9 | SFTP 传输中 Esc 优先取消；Enter 执行保持命令模式 | `sftp_tab_test` / `keymap_test` |
| 10 | 每个 SFTP tab 独立 SSH 连接 | `app_lifecycle_test` |
| 11 | config 损坏 fail closed；原子写；无明文 | `storage_schema_test` / `storage_config_test` / `storage_connections_test` |
| 12 | 旧明文一次性迁移，失败保留重试 | `storage_connections_test` |
| 13 | 凭据与配置一致性、失败回滚、删除清理 | `storage_connections_test` |
| 14 | known_hosts TOFU fail closed、1 小时节流 | `known_hosts_test` |
| 15 | 日志不写控制台、轮转、脱敏、I/O 预览条件 | `logging_test` |
| 16 | 本地 Windows 路径与远端 POSIX 路径分离 | `sftp_paths_test` / `sftp_command_test` |
| 17 | 目录优先、大小写折叠、隐藏 `.`/`..` 与系统文件 | `sftp_file_list_test` |
| 18 | 取消/关闭 tab 清理半成品 | `sftp_client_test` / `sftp_tab_test` |
| 19 | TerminalGuard 正常/失败/panic 恢复终端 | `main` Drop + panic hook；构建/TUI 手工冒烟 |
| 20 | `lastConnectedAt` 尽力持久化 | `app_lifecycle_test` |
| 21 | 失败/断开自动关闭对应终端 tab；全部关闭回 Idle | `app_lifecycle_test` / `tab_manager_test` |
| 22 | 选中项保持可见；切 tab/panel 保留状态 | `sftp_tab_test` / `ui_render_test` |

## 4. 验收命令

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

手工矩阵（需要真实 SSH/SFTP 服务端与 Windows Terminal / VS Code）在 README 的「验收矩阵」中记录执行结果；本环境无法完成的外部服务端项标记为待手工验证，不伪造通过。

## 5. 实施结果与验收记录（2026-12-24）

### 5.1 已完成里程碑

| 里程碑 | 状态 | 证据 |
|---|---|---|
| M0 工程骨架/日志/主题 | 完成 | `Cargo.toml`/`Cargo.lock`、`src/main.rs`（TerminalGuard + panic hook + 输入线程 + tokio 事件循环）、`tests/logging_test.rs` 14 项、`src/ui/theme.rs` 唯一颜色来源 |
| M1 数据层/表单模型/键位 | 完成 | `tests/storage_schema_test.rs`(10)、`storage_config_test.rs`(4)、`storage_connections_test.rs`(17)、`keymap_test.rs`(22)、`form_model_test.rs`(21)、`tests/ui_render_test.rs`(21) |
| M2 SSH 连接层/TOFU/终端 | 完成 | 进程内 `russh` 服务端 `tests/ssh_connection_test.rs`(9)：密码、ed25519、带口令加密私钥、认证失败分类、TOFU、指纹不匹配、known_hosts 损坏、握手超时、shell 回显/resize/退出；`terminal_test.rs`(12)、`alt_screen_test.rs`(8)、`ssh_auth_test.rs`(11)、`known_hosts_test.rs`(12) |
| M3 多标签/键位路由/帮助/鼠标/剪贴板 | 完成 | `tab_navigation_test.rs`(3)、`tab_manager_test.rs`(7)、`clipboard_test.rs`(7)、`app_key_routing_test.rs`(14)、`app_lifecycle_test.rs`(23) |
| M4 SFTP 路径/命令/列表/状态机 | 完成 | `sftp_paths_test.rs`(3)、`sftp_command_test.rs`(22)、`sftp_file_list_test.rs`(10)、`sftp_client_test.rs`(13)、`sftp_tab_test.rs`(30)、`sftp_russh_integration_test.rs`(1，进程内真实 `russh` + `russh-sftp` 子系统：realpath/readdir/stat/mkdir/150KB 流式上传下载/rename/unlink/rmdir/错误) |
| M5 传输进度/取消/清理/日志脱敏 | 完成（外部真实服务端手工矩阵待验） | 内存后端与真实 SFTP 子系统流式上传/下载/取消清理/大文件分块/0 字节/写错误；App 级进度/取消/确认/刷新/`hidden` 状态测试；`FileLogger` 2 MiB 轮转/脱敏/I/O 开关测试 |
| M6 兼容性/文档/发布 | 部分完成 | README 双语 + `gen-docs` 生成快捷键并自动校验；`--ignored` 真实 Credential Manager 跨 Bun 测试通过；`cargo build --release` 产出单文件；真实 Linux/Windows OpenSSH 服务端与 Windows Terminal / VS Code 手工矩阵待人工执行（见 README） |

### 5.2 自动化验收结果

```text
cargo fmt --all -- --check     通过
cargo clippy --all-targets -- -D warnings   通过（0 warning）
cargo test                     321 passed, 0 failed, 2 ignored（ignored 为真实 Credential Manager 测试）
cargo test --test keyring_compat_test -- --ignored   2 passed（含 Bun.secrets 双向读写）
cargo build --release          通过，产出 target/release/rust-ssh.exe（约 19.5 MB，仅依赖 Windows 系统 DLL）
ConPTY 实机冒烟               通过：pywinpty 启动 release exe，确认渲染工具栏/Connections/Idle/Ready；
                               F1 打开帮助并显示绑定表；任意键关闭；Ctrl+Q 后进程干净退出；
                               注入工具栏 new 按钮 SGR 鼠标点击可打开 New Connection 表单
```

### 5.3 实施过程中确认/调整的细节

1. **Windows 凭据 Blob 编码**：实测 `Bun.secrets` 使用 `CredentialBlob = UTF-8 原始字节`。`keyring-core` 的 `set_password/get_password` 默认使用 UTF-16LE，直接使用会导致 Bun 读到 `w\0r\0i\0...`；因此 Windows 适配器改用 `Entry::set_secret/get_secret` 以匹配 Bun，并在读取时兼容历史 UTF-16LE Blob。
2. **工具链**：本机未安装 MSVC `link.exe` 与 CMake/NASM，`rust-toolchain.toml` 固定 `stable-x86_64-pc-windows-gnu`，`russh` 使用 `ring` 后端；CI 工作流显式将 `C:\msys64\ucrt64\bin` 加入 PATH。
3. **Passphrase 字段**：按方案新增 Key 认证的 Passphrase 行；为保持方案§4.6 中 `form.delete` 的 `field==8` 约定，Key Path / Passphrase / Password 在键位上下文中都映射为字段 `5`，按钮仍为 Save=6 / Cancel=7 / Delete=8，表单内部用独立焦点区分 Key Path/Passphrase/Password。
4. **模态叠加**：按方案§3.2/§5 约束，`F1` 属于 system 作用域，确认框/表单打开时仍可打开帮助；帮助弹窗位于最上层，关闭后回到下层模态。原 TS 实现在 confirm 打开时吞掉 F1，本重写按方案修正并加入测试。
5. **备用屏下本地滚动**：`vt100` 的备用屏网格没有 scrollback。`TerminalEmulator::scroll_up` 在备用屏下通过 `?1049l` 暂离（不清空备用屏）滚动主屏历史，`scroll_down` 回到底部 / 新输出 / resize 时用 `?47h` 重新进入仍保留的备用屏内容，从而实现 `Shift+PageUp/PageDown` 始终本地滚动。
6. **`hidden` 状态**：执行 `hidden on|off` 时 App 先在 `SftpState.show_system_files` 记录新策略，再生成带 `hide_system = !show_system_files` 的本地重载请求，确保系统文件过滤真正生效（已有 App 级回归测试）。
7. **真实 SFTP 子系统**：`RusshSftpBackend` 不仅通过编译，还由 `tests/sftp_russh_integration_test.rs` 用进程内 `russh` + `russh_sftp::server`（真实临时目录）完成端到端验证：`realpath`、`readdir`/`stat`、`mkdir`、150 KiB 流式 `upload`/`download`（含进度终值）、`rename`/`unlink`/`rmdir`、错误返回与 `close`。仍未验证的是外部真实 OpenSSH 服务端（权限/编码/特殊文件名等环境差异）与人工 TUI 交互。

### 5.4 测试遗漏审计补充（对照原版 30 个测试文件）

补齐的用例（+13，总数 296 → 309）：

- 确认框：`Tab` 两次回到 Cancel、`Shift+Tab` 到 Confirm、`Esc` 后只结算一次（App 层）。
- 表单：有效表单在 Cancel 按钮按 Enter 不保存；编辑删除确认取消后 `deleting` 复位并可再次请求确认；鼠标按住眼睛图标显示密码/松开恢复掩码；鼠标点击字段只定位光标不全选。
- 键鼠：侧边栏单击选中/双击连接；tab 单击切换/双击关闭；终端滚轮本地回滚；SFTP 面板双击进入目录；SFTP 右键粘贴到命令行；切换 tab 清除后台终端选区且输入只到活动 tab。
- 生命周期：编辑保存后保持选中连接 id、删除后回退到相邻连接；后台 shell 关闭不影响活动终端；同一终端 tab 关闭两次只断开一次并渲染 Idle；未连接终端粘贴提示 `Not connected`。
- SFTP 渲染：100 项目录下选中项保持可见且高亮。
- （此前额外发现并修复的真实缺陷）SFTP 渲染曾把 `last_terminal_area` 设为整个内容区，导致 SFTP 鼠标点击被终端分支截获；现已修复并由 SFTP 双击/右键测试覆盖。

后续补充（309 → 315）：

- 数据目录迁移：默认目录改为 `~/.rust-ssh`，首次启动导入旧版 `config.json` / `known_hosts.json`（5 项测试）。
- 鼠标 P0 修复：`App::handle_terminal_event` 接通 `Event::Mouse` / `Event::Paste` / `Event::Resize`（并记录输入 debug 日志）；原 23 处鼠标测试调用全部改为经 `AppEvent::Terminal(Event::Mouse(...))` 进入，新增 paste/resize 入口测试；release ConPTY 冒烟确认注入 SGR 工具栏点击可打开 New Connection 表单。

鼠标 P1/P2 补齐（315 → 321）：

- 表单：文本字段与 Password/Passphrase 支持鼠标拖选与选区替换；点击光标按 `rect.x+1`、横向滚动与 CJK 宽字符映射；右键粘贴仅作用于可编辑字段；Auth 行整行点击切换。
- 侧边栏/SFTP：两侧列表支持滚轮滚动且不改变选中项，选择变化/resize 时保持选中可见；SFTP 命令模式下整个 SFTP tab（含命令行/路径行）右键粘贴。
- 终端/分隔线：未连接终端右键提示 `Not connected`、左键不建立选区；分隔线拖动改为相对起始列/起始宽度计算；双击计时器在非目标点击时清空。
- 回归测试新增 6 项（`app_key_routing_test.rs` 30 项），覆盖表单拖选/CJK/横向滚动、Password 拖选、Auth 行与右键范围、侧边栏/SFTP 滚轮、SFTP 命令行右键、未连接终端；全量 321 passed, 2 ignored。剩余 P2-5 低优先级边角与远端鼠标转发限制见 `docs/mouse-audit.md`。

仍有意不移植/不适用：

- `tests/app/terminal-tab.test.ts` 的 `resolveForwardMouse`：对应远端鼠标协议转发，当前实现未做远端鼠标转发（终端鼠标用于选择/粘贴/滚轮，见已知限制）。
- 原 OpenTUI 节点级测试（组件复用、隐藏节点布局矩形、`ScrollBox` 原生滚动条几何、`attached to renderer` 等）不适用于 ratatui；由 `ui_render_test.rs` 的 Buffer 渲染、命中矩形与状态机测试替代。

### 5.5 仍需人工验收的项目（不伪造通过）

- 真实 Linux OpenSSH 与 Windows OpenSSH 服务端的密码/密钥/agent 登录、`vim`/`less`/`htop`/`tmux` 备用屏翻页、外部 SFTP 服务端（权限/特殊文件名/大文件取消残留）的手工复核（进程内真实 SSH/SFTP 子系统自动化已覆盖协议主路径）。
- Windows Terminal 与 VS Code 集成终端中的 `Alt+方向键`、裸 `F2–F12`、中文 IME 输入与鼠标行为。
- 真实 Windows Terminal / VS Code 窗口（含中文 IME、真实鼠标拖选）与 panic/强杀后的终端恢复人工检查；已通过 pywinpty ConPTY 的 release 启动/渲染/F1 帮助/Ctrl+Q 退出冒烟，但无法替代真实宿主终端与可视终端恢复检查。
- 旧版 `~/.ssh-cli` 实机升级全链路：ConPTY 冒烟已加载本机既有旧配置并正常渲染；配置/known_hosts 迁移由单测覆盖，真实旧凭据已通过 Credential Manager 兼容测试验证。

