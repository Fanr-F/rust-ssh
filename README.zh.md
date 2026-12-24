<p align="center">
  <img src="assets/icon.svg" width="120" height="120" alt="rust-ssh 图标">
</p>

# rust-ssh

用 Rust 重写的单文件、键盘驱动的 TUI SSH/SFTP 客户端，行为对齐原 Bun/TypeScript 项目
`ssh-cli`。Windows 优先，Tokyo Night 主题，支持多标签终端、内置 VT 终端模拟、双栏 SFTP
文件管理器、TOFU 主机密钥固定与系统密钥链凭据存储。

`rust-ssh` 的数据目录为 `~/.rust-ssh`。首次启动会自动从旧版 `~/.ssh-cli` 目录导入
`config.json` 和 `known_hosts.json`；Windows 凭据管理器中的密码/口令可直接沿用。

## 功能

- **连接管理**：侧边栏 + 模态表单（新增/编辑/删除确认），严格校验，秘密绝不落盘。
- **SSH**：`russh`（纯 Rust），支持密码、私钥（ed25519 / ECDSA / RSA，加密私钥需口令）、
  默认密钥发现与 ssh-agent 回退；连接超时 10 秒，断开清理 5 秒。
- **主机密钥**：TOFU 固定在 `~/.rust-ssh/known_hosts.json`（SHA-256 指纹，
  `host:port` / `[ipv6]:port`，文件损坏或密钥变化时拒绝连接，`lastSeen` 每小时最多刷新一次）。
- **终端**：多标签 PTY（`SSH: user@host`），每个标签独立 VT 状态与 10,000 行回滚，256 色/
  真彩色，CJK 宽字符，bracketed paste，鼠标拖选自动复制，右键粘贴，备用屏
  PageUp/PageDown 路由。
- **SFTP**：每个 SFTP 标签使用独立 SSH 连接；Local/Remote 双栏；常驻 `:` 命令模式，历史
  100 条，Tab 补全命令/路径；`upload`、`download`、`mkdir`、`rm`（确认）、`mv`（防自嵌套）、
  `cd`、`refresh`、`hidden [on|off]`；流式传输带进度、速度、Esc 取消并清理半成品。
- **剪贴板**：拖选自动复制；右键粘贴到终端、SFTP 命令行或当前表单字段。**不提供**键盘复制/
  粘贴绑定（`Ctrl+C`/`Ctrl+V` 属于远端）。
- **帮助 / 键位**：全部快捷键集中在 `src/keymap/bindings.rs`；F1 帮助弹窗由该表自动生成，
  可滚动、可拖动；下方快捷键章节由 `cargo run --bin gen-docs` 生成并由测试校验。
- **日志**：仅写文件（绝不写 stdout/stderr），`~/.rust-ssh/rust-ssh.log`（0600 尽力而为），
  超过 2 MiB 轮转保留 `.1`，可选 I/O 预览脱敏。
- **终端恢复**：正常退出、错误与 panic 均恢复 raw mode、备用屏、鼠标捕获与光标。

## 界面预览

| 终端会话 | SFTP 双栏 |
|:---:|:---:|
| [![终端会话](docs/screenshots/terminal.png)](docs/screenshots/terminal.png) | [![SFTP 双栏](docs/screenshots/sftp.png)](docs/screenshots/sftp.png) |
| **连接表单** | **帮助弹窗** |
| [![连接表单](docs/screenshots/connection-form.png)](docs/screenshots/connection-form.png) | [![帮助弹窗](docs/screenshots/help.png)](docs/screenshots/help.png) |

## 使用

```powershell
cargo build --release
.\target\release\rust-ssh.exe
```

参数与环境变量：

- `--log-level <trace|debug|info|warning|error|fatal>`：缺省 `info`；未知值回退 `info` 并仅在
  日志中记录警告；未显式传参且存在 `DEBUG` 环境变量时默认 `debug`。
- I/O 预览需同时满足 debug 级别与 `RUST_SSH_LOG_IO=1`（兼容旧版 `SSH_CLI_LOG_IO=1`）；
  预览会去 ANSI、替换不可打印字符、截断 500 字符并脱敏 password/token/Bearer/sshpass 等。
- `RUST_SSH_DATA_DIR` 可覆盖 `~/.rust-ssh` 数据目录（也会禁用旧目录迁移）；
  `RUST_SSH_LOG_PATH` 可覆盖日志路径。

常用流程：按 `A`（或点击 **new**）新增连接，`Enter` 连接，`Alt+←/→` 在侧边栏与当前标签内容
间切换焦点，`Ctrl+E` 为当前连接打开 SFTP 标签，`F1` 打开帮助，`Ctrl+Q` 退出。终端聚焦时
`Ctrl+C`/`Ctrl+V` 发送给远端 shell。

### 数据兼容与安全

- 配置：`~/.rust-ssh/config.json`，严格校验；JSON 损坏时 fail closed，绝不用空列表覆盖。
  写入采用原子替换（临时文件 + fsync + rename），不序列化任何秘密。
- 迁移：启动时若 `~/.rust-ssh` 中缺少 `config.json` / `known_hosts.json`，自动从旧版
  `~/.ssh-cli` 复制；不覆盖新目录中已存在的文件，旧目录保持原样。
- 旧版明文 `password`/`passphrase` 在首次加载时迁移进密钥链，成功后原子重写去掉明文的配置；
  密钥链不可用时保持原文件不变，下次启动重试。
- 凭据：`service = "ssh-cli"`，`name = "<connectionId>:password"` 或 `"<connectionId>:passphrase"`。
  Windows 上使用 `keyring-core` + `windows-native-keyring-store`，目标名精确匹配
  `ssh-cli/<id>:<kind>`，CredentialBlob 为原始 UTF-8 字节（与 `Bun.secrets` 一致）；已在
  Windows 上与 Bun 双向读写验证通过。密钥链更新先于配置写入，配置写失败会回滚。
- 主机密钥：OpenSSH 风格无 padding 的 SHA-256 Base64 指纹；新主机自动固定并记录日志；
  指纹变化或文件损坏拒绝连接；`known_hosts` 写入串行化。
- `known_hosts` 刷新写入失败、`lastConnectedAt` 持久化失败只记日志，不影响已建立的连接。

## 构建与测试

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

- `rust-toolchain.toml` 固定 `stable-x86_64-pc-windows-gnu`（纯 Rust `ring` 后端，无需
  CMake/NASM；GNU 工具链无需 Visual Studio `link.exe`）。如已安装 MSVC 构建工具可改用默认
  stable；非 Windows 平台请移除/调整该文件。
- Windows 构建通过 `build.rs`（`winresource`）把 `assets/icon.ico` 与文件版本信息嵌入
  `rust-ssh.exe`；GNU 工具链需要 `windres` 与 `ar` 在 `PATH` 中。非 Windows 构建会跳过资源步骤。
- `cargo run --bin gen-docs` 重新生成本 README 与 `README.md` 的快捷键章节。
- `cargo test --test keyring_compat_test -- --ignored` 会访问真实 Windows 凭据管理器并与
  `Bun.secrets` 交叉验证（测试结束会清理自己创建的条目）。
- 真实 SSH/SFTP 集成测试使用进程内 `russh` / `russh-sftp` 服务端：
  - `ssh_connection_test.rs` 覆盖密码/公钥（普通与带口令加密）认证、TOFU 固定/复用/变更拒绝、
    损坏 known_hosts、错误分类、PTY 回显、窗口 resize 与远端退出。
  - `sftp_russh_integration_test.rs` 对真实 `RusshSftpBackend` 端到端覆盖 `realpath`、
    `readdir`/`stat`、`mkdir`、150 KiB 流式上传/下载（含进度）、`rename`、`unlink`、`rmdir`、
    错误状态与关闭。

## 快捷键

<!-- shortcuts:begin -->
### 通用

| 按键 | 操作 |
|---|---|
| `Ctrl+Q` | 退出应用 |
| `F1` | 打开 / 关闭帮助 |
| `Alt+↑` | 切换到上一个标签页 |
| `Alt+↓` | 切换到下一个标签页 |
| `F2-F12` | 切换到第 1-11 个标签页 |
| `Ctrl+E` | 为当前连接打开 SFTP 标签页 |
| `Alt+←` | 焦点切到侧边栏 |
| `Alt+→` | 焦点切到终端 |

### 侧边栏

| 按键 | 操作 |
|---|---|
| `↑` | 上一个连接 |
| `↓` | 下一个连接 |
| `Enter` | 连接选中的服务器 |
| `A` | 新建连接 |
| `E` | 编辑选中的连接 |
| `Delete` | 删除选中的连接（会先确认） |

### 终端

| 按键 | 操作 |
|---|---|
| `PageUp` | 向上翻页（全屏程序在运行时转发给远端） |
| `PageDown` | 向下翻页（全屏程序在运行时转发给远端） |

### SFTP

| 按键 | 操作 |
|---|---|
| `Esc` | 取消正在进行的上传 / 下载 |
| `PageUp` | 活动面板向上翻页 |
| `PageDown` | 活动面板向下翻页 |
| `Tab` | 切换面板（本地 ↔ 远端） |
| `↑` | 选择上一项 |
| `↓` | 选择下一项 |
| `Enter` | 进入目录 |
| `Backspace` | 返回上级目录 |
| `:` | 进入命令模式 |
| `Ctrl+U` | 为选中的本地文件预填 upload 命令 |
| `Ctrl+D` | 为选中的远端文件预填 download 命令 |

### SFTP 命令行编辑

仅在按 `:` 进入命令模式后有效。

| 按键 | 操作 |
|---|---|
| `Enter` | 执行命令（保持命令模式） |
| `Esc` | 退出命令模式 |
| `↑` | 上一条历史命令 |
| `↓` | 下一条历史命令 |
| `Backspace` | 删除光标前一个字符 |
| `←` | 光标左移 |
| `→` | 光标右移 |
| `Home` | 光标移到行首 |
| `End` | 光标移到行尾 |
| `Tab` | 补全命令或文件路径 |

### SFTP 命令

命令模式常驻：Enter 执行后留在命令行，Esc 退出。路径可加引号并支持反斜杠转义。

| 按键 | 操作 |
|---|---|
| `upload <src> [dest]` | 上传本地文件到远端 |
| `download <src> [dest]` | 下载远端文件到本地 |
| `mkdir <name>` | 在活动面板新建目录 |
| `rm [path]` | 删除选中项或指定路径 |
| `mv <src> <dst>` | 在活动面板移动 / 重命名 |
| `cd <path>` | 切换目录并刷新两侧面板 |
| `refresh` | 刷新两侧面板 |
| `hidden [on\|off]` | 显示 / 隐藏 Windows 系统文件 |

### 表单

| 按键 | 操作 |
|---|---|
| `Esc` | 取消并关闭表单 |
| `Enter` | 保存连接（或执行当前聚焦的按钮） |
| `Delete` | 删除连接（聚焦 Delete 按钮时） |
| `Tab` | 下一个字段 |
| `Shift+Tab` | 上一个字段 |
| `↓` | 下一个字段（同 Tab） |
| `↑` | 上一个字段（同 Shift+Tab） |
| `←` | 切换认证方式为 Key（在认证行） |
| `→` | 切换认证方式为 Password（在认证行） |

### 确认对话框

| 按键 | 操作 |
|---|---|
| `Esc` | 取消待确认的操作 |
| `Enter` | 执行当前聚焦的按钮（默认聚焦 Cancel） |
| `Tab / →` | 下一个按钮 |
| `Shift+Tab / ←` | 上一个按钮 |

### 鼠标

| 按键 | 操作 |
|---|---|
| `单击（侧边栏）` | 选择连接 |
| `双击（侧边栏）` | 连接选中的服务器 |
| `拖动选择文本` | 将选中的文本复制到剪贴板 |
| `右键（终端 / SFTP 命令行 / 表单字段）` | 粘贴剪贴板内容 |
| `工具栏按钮` | 新建 / 编辑 / 连接 / 删除 / 退出 / 帮助 |
| `单击（标签页）` | 切换到该标签页 |
| `双击（标签页）` | 关闭标签页 |
| `拖动分隔线` | 调整侧边栏宽度 |
| `拖动帮助窗口` | 移动帮助弹窗 |
| `点击表单字段` | 聚焦该字段（点击处放置光标） |
| `按住眼睛图标` | 按住显示密码 |
<!-- shortcuts:end -->

## SFTP 命令说明

- `upload <src> [dest]`：`src` 为本地路径（支持 `~`）；`dest` 省略/`.`/`./` 上传到远端当前
  目录，目标以分隔符结尾或已是远端目录时放入该目录。
- `download <src> [dest]`：`src` 为远端路径（`~/` 按远端 home 展开）；`dest` 省略/`.`/`./`/`.\`
  下载到本地当前目录，目标以分隔符结尾或已是本地目录时放入该目录。
- `mkdir`、`rm`、`mv` 作用于活动面板；`rm` 弹确认框，默认焦点 Cancel；`mv` 拒绝相同路径及
  移入自身/子路径。
- `cd <path>` 切换活动面板目录并刷新两侧；`refresh` 强制刷新两侧（绕过 2 秒切换缓存）；
  `hidden [on|off]` 切换 Windows 系统文件显示。
- 传输进行中 Esc 优先取消传输并删除半成品；命令模式下 Enter 执行后保持命令模式；关闭
  SFTP 标签会取消传输并关闭其独立 SSH 连接，不影响其他标签。

## 已知限制

- 关闭标签仅支持鼠标双击，不绑定键盘快捷键（保留 `tab.close` 动作，与原版一致，避免与
  Windows Terminal / VS Code 的复制快捷键冲突）。
- 有意不提供键盘复制/粘贴；拖选复制与右键粘贴是支持路径。
- 默认密钥发现顺序包含 `id_dsa`，但 `russh` 未启用 DSA 特性，仅存在 DSA 密钥时会给出明确
  解析错误；支持 OpenSSH 与 PKCS#8 格式，旧式 PEM RSA 未单独验证。
- 终端渲染基于 `vt100`：不支持 sixel/图片与远端鼠标协议转发（滚轮滚动本地历史；备用屏下
  Shift+PageUp 通过主屏回滚覆盖查看历史）；对真实 OpenSSH/vim/htop/tmux 的手工矩阵仍需按
  发布清单执行。
- Windows 上 ssh-agent 使用 OpenSSH 命名管道 `\\.\pipe\openssh-ssh-agent`；Unix socket
  agent 代码已编译但未在当前 Windows 环境实测。
- SFTP `rm` 只删除文件或空目录（与原版一致，不递归删除）。
- 文件名按 UTF-8 处理，非 UTF-8 名称会有损转换。

## 手工验收矩阵

发布前需在真实终端/服务端验证：

1. Windows Terminal 与 VS Code terminal：`Alt+↑/↓/←/→`、裸按 `F2–F12`、`Ctrl+C`、
   `Ctrl+V`、`Shift+PageUp/PageDown`、`Ctrl+Q`、`F1`。
2. Linux OpenSSH 服务端：密码、ed25519（无口令/带口令）、RSA、默认密钥发现、agent；首次
   TOFU 固定、再次连接受信、服务端换 key 被拒绝。
3. Shell：bash 与 Windows OpenSSH PowerShell，`vim`/`less`/`htop`/`tmux` 备用屏翻页、
   resize、长回滚、中文/emoji 宽字符、多行 bracketed paste。
4. SFTP：双栏导航、面板切换、8 个命令、引号/Windows 路径/UNC、补全与历史、`hidden` 切换、
   上传/下载/200 MB 取消无残留、关闭标签清理、symlink 目录进入。
5. 异常：断网、SFTP 失败不创建标签、密钥链拒绝、只读配置目录、日志不可写；随后确认终端
   状态恢复及应以非零退出的场景。
6. 迁移：用旧版 `~/.ssh-cli/config.json`（含明文秘密）、`known_hosts.json` 和旧凭据条目启动验证，
   确认数据自动导入 `~/.rust-ssh`。
