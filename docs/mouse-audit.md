# 鼠标功能检查报告与修复计划

- 检查日期：2026-12-24
- 检查对象：`D:\Code\rust-ssh`
- 对照基准：`docs/rewrite-plan.md`、原版 `D:\Code\ssh-cli`、现有 Rust 源码与测试
- 报告性质：原始检查与方案（不包含代码修改）；P0 修复记录见下方“后续修复状态”

> **后续修复状态（2026-12-24，第二轮修复完成）**：本报告中 **P0-1/P0-2 与 P1-1~P1-4、P2-1~P2-4 均已修复**。
> - P0：`App::handle_app_event` 通过 `App::handle_terminal_event` 分发 `Event::Key`、`Event::Mouse`、`Event::Paste`、`Event::Resize`，并对输入事件记录 `debug` 日志。
> - P1-1/P1-2：表单文本字段（含 Password/Passphrase）支持鼠标拖选与选区替换；点击定位按渲染宽度、水平滚动和 CJK 宽字符映射。
> - P1-3/P1-4：SFTP 命令模式右键覆盖整个 SFTP tab（含命令行/路径行）；侧边栏与 SFTP 列表支持滚轮滚动且不改变选中项。
> - P2-1~P2-4：表单右键仅作用于可编辑字段；Auth 行整行点击切换；未连接终端右键提示 `Not connected` 且左键不建立选区；分隔线拖动改为相对拖动起点计算。
> - 全部鼠标测试经 `AppEvent::Terminal(Event::Mouse(...))` 进入，新增表单拖选/CJK/横向滚动、表单右键范围、密码拖选、侧边栏/SFTP 滚轮、SFTP 命令行右键、未连接终端等回归测试；全量测试 321 passed, 2 ignored。
> - 下文第 1-5 章保留为修复前审计记录；P2-5 中仅“双击计时器在非目标点击时清空”已一并修复，其余低优先级边界保持记录。

## 1. 结论摘要

**从实际运行效果看，鼠标功能目前等于“都没做”；从代码看不是完全没写，而是“事件入口没有接线，整个鼠标事件流被丢弃”。**

最关键的结论：

1. **P0 阻断**：真实程序的事件循环收到 `crossterm::event::Event` 后，`App::handle_app_event` 只用 `if let Event::Key(...)` 处理键盘，`Event::Mouse`、`Event::Paste`、`Event::Resize` 全部被直接丢弃。
   - 入口线程：`src/main.rs:443-461` 把 crossterm 的按键、鼠标、paste、resize 事件原样发送为 `AppEvent::Terminal(event)`。
   - 分发处：`src/app.rs:1563-1567` 只处理 `Event::Key`，鼠标事件从未到达已经写好的 `App::handle_mouse`（`src/app.rs:1922`）。
   - 因此：**实际可执行文件中，鼠标点击、双击、拖动选区、拖动分隔线、拖动帮助、滚轮、右键粘贴全部无效。**
2. **已有大量“看似完成”的代码和测试，但它们绕过了真实入口**：
   - 命中矩形、点击状态机和大部分鼠标逻辑确实存在（工具栏、侧边栏、tab、分隔线、帮助、确认框、表单、终端选择、SFTP 面板等）。
   - 现有 8 个含鼠标事件的测试全部直接调用 `app.handle_mouse(...)`，没有任何测试走 `handle_app_event(AppEvent::Terminal(Event::Mouse(...)))`，也没有对真实进程注入鼠标事件的冒烟测试。
3. **在真实 release 可执行文件上已复现**：
   - 键盘 `a` 能打开 “New Connection” 表单。
   - 向运行中的 release 进程注入工具栏 **new** 按钮位置的 SGR 鼠标按下/释放序列后，没有任何界面变化，也没有任何输出。
   - `Ctrl+Q` 仍能正常退出。
4. **除 P0 外还有真实缺口/偏差**：
   - 表单输入框不支持鼠标拖选文本（规格明确要求“表单输入支持拖选”）。
   - 表单字段点击定位光标存在偏移：`offset = col - rect.x`，但文字从 `rect.x + 1` 开始绘制；且未考虑内容横向滚动和 CJK 宽字符宽度。现有测试把错误的偏移值固化成了预期。
   - SFTP 右键粘贴只命中左右文件列表内部区域（`local_inner` / `remote_inner`），点击命令行、标题/路径行等 SFTP tab 其它区域不触发，规格要求“SFTP 命令行右键粘贴”。
   - 侧边栏和 SFTP 文件列表不支持鼠标滚轮滚动（原版使用 `ScrollBox`，列表可滚轮滚动；当前只有终端区域和帮助弹窗处理了滚轮）。
   - 表单右键粘贴范围过宽：在弹窗内任何位置（包括 Save/Cancel 按钮、空白处）都会读取剪贴板并往当前焦点字段粘贴，还可能错误提示 `Pasted to form`；原版只在字段上触发。
   - 分隔线拖动宽度计算存在 1 列偏差（`col + 1` vs 原版 `dragStartWidth + delta`）。
   - 终端未连接时右键粘贴静默无提示（原版会提示 `Not connected`）；未连接终端点击也会建立不可见选区。
5. **同根因连带问题**（不是鼠标本身，但由同一个分发缺口造成）：
   - `Event::Resize` 被丢弃，运行期间窗口大小变化不会调用 `App::on_resize`，远端 PTY 尺寸和各个终端模拟器尺寸不会同步（`on_resize` 只在启动时调用一次，`src/main.rs:436`）。
   - `Event::Paste` 被丢弃，bracketed paste 路径（`App::handle_paste`）从真实事件循环不可达。

> 一句话总结：**“鼠标 UI 状态机写了大部分，但真实输入入口只接了键盘，所以用户实际使用时所有鼠标功能都不可用；另有多项子功能缺失和边角偏差。”**

---

## 2. 检查方法与证据

### 2.1 检查范围

- 事件入口与终端模式：`src/main.rs`
- 应用事件分发与鼠标状态机：`src/app.rs`
- 渲染命中区域与组件：`src/ui/*.rs`、`src/ui/connection_form.rs`、`src/ui/help_popup.rs`、`src/ui/confirm_dialog.rs`、`src/ui/sidebar.rs`、`src/ui/tab_bar.rs`、`src/ui/toolbar.rs`、`src/ui/divider.rs`、`src/ui/sftp_view.rs`、`src/ui/terminal_panel.rs`
- 终端模拟与选区：`src/terminal/emulator.rs`、`src/terminal/render.rs`
- 现有测试：`tests/app_key_routing_test.rs`、`tests/ui_render_test.rs` 等
- 规格与原版：`docs/rewrite-plan.md` §3.1/§4.2/§4.4/§4.6/§5，原版 `D:\Code\ssh-cli\src` 对应组件
- 真实进程验证：release 版 `rust-ssh.exe` 的 ConPTY（pywinpty）冒烟与 SGR 鼠标序列注入

### 2.2 核心证据：事件链路在 App 分发处断掉

输入线程（`src/main.rs:443-461`）：

```rust
while !input_stop.load(Ordering::SeqCst) {
    match event::poll(Duration::from_millis(100)) {
        Ok(true) => match event::read() {
            Ok(ev) => {
                if event_tx.send(AppEvent::Terminal(ev)).is_err() {
                    break;
                }
            }
            Err(_) => break,
        },
        ...
    }
}
```

`App::handle_app_event`（`src/app.rs:1558-1567`）：

```rust
pub fn handle_app_event(&mut self, event: AppEvent) {
    match event {
        AppEvent::Tick => {
            self.tick(Instant::now());
        }
        AppEvent::Terminal(event) => {
            if let crossterm::event::Event::Key(key) = event {
                self.handle_key_event(&key);
            }
        }
        ...
    }
}
```

也就是说，`main.rs` 发送了 `Mouse` / `Paste` / `Resize`，但 `handle_app_event` 里只有 `Event::Key` 分支，其它枚举值被静默忽略。

鼠标捕获本身已经配置：

- `src/main.rs:114-119`：进入 alternate screen 后执行 `EnableMouseCapture` 和 `EnableBracketedPaste`。
- `src/main.rs:93-103` + `TerminalGuard::drop` + panic hook：恢复时执行 `DisableMouseCapture`。

所以问题不是“没有开启鼠标捕获”，而是**捕获到的事件没有路由给 `handle_mouse`**。

### 2.3 真实可执行文件复现

在 `D:\Code\rust-ssh` 下，用 pywinpty 启动 `target\release\rust-ssh.exe`（100×30），注入按键和 SGR 鼠标事件：

| 操作 | 观测结果 |
|---|---|
| 启动 | 正常渲染工具栏、Connections 侧边栏、Idle 文案 |
| 发送键盘 `a` | “New Connection” 表单出现（键盘链路正常） |
| 发送 `ESC` 关闭表单 | 表单关闭 |
| 向工具栏 **new** 按钮位置（1-based row=1, col=4）发送 SGR 左键按下/释放 `\x1b[<0;4;1M\x1b[<0;4;1m` | 无任何画面变化，未出现表单，输出为空 |
| 发送 `Ctrl+Q` | 进程正常退出（终端恢复路径正常） |

复现脚本的核心片段（临时文件，不在仓库内）：

```python
proc.write("a")                          # -> "New Connection" 出现
proc.write("\x1b")                       # 关闭表单
proc.write("\x1b[<0;4;1M\x1b[<0;4;1m")  # 点击工具栏 new 按钮（SGR 编码）
# 观测：界面无变化
```

注：此注入通过 ConPTY 输入 SGR 序列；源码检查已确认事件分发丢弃 `Event::Mouse`，两者互相印证。真实 Windows Terminal / VS Code 终端下的鼠标事件到达行为仍需接线后人工验证（见 §7）。

### 2.4 为什么现有测试全部通过（基线 309 个）

现有鼠标相关测试（8 个函数）全部是“单元级直接调用”：

- `tests/app_key_routing_test.rs`:
  - `help_scroll_keys_and_paste_routing`：直接调用 `app.handle_mouse(...)` 测终端右键粘贴。
  - `mouse_drag_selection_copies_only_active_tab_text`：直接调用 `handle_mouse` 测终端拖选复制。
  - `mouse_toolbar_and_divider_work`：直接调用 `handle_mouse` 测工具栏 new 与分隔线拖动。
  - `mouse_sidebar_click_selects_and_double_click_connects`：直接调用 `handle_mouse`。
  - `mouse_tab_single_click_switches_and_double_click_closes`：直接调用 `handle_mouse`。
  - `mouse_terminal_wheel_scrolls_local_history`：直接调用 `handle_mouse`。
  - `mouse_sftp_panel_double_click_enters_directory_and_right_click_pastes_command`：直接调用 `handle_mouse`。
  - `mouse_form_eye_reveals_while_held_and_field_click_places_caret`：直接调用 `handle_mouse`。
- `tests/ui_render_test.rs` 只验证了渲染出来的命中矩形存在/位置正确（工具栏、tab bar、confirm、form、help `drag_to` 等），没有验证 `Event::Mouse -> AppEvent::Terminal -> App::handle_mouse` 的路由。

因此：**测试覆盖了“鼠标处理器内部逻辑”，但没有覆盖“真实输入事件是否能进入处理器”这一最关键链路。** 之前的 ConPTY 冒烟只测了渲染、F1、Ctrl+Q，也没有测鼠标。

---

## 3. 鼠标功能对照矩阵

状态说明：

- **入口阻断**：状态机/命中区域已有，但因 P0 分发缺失，真实运行不可用。
- **未实现**：代码中没有对应处理。
- **有缺陷/偏差**：即使修好 P0，行为仍不完全符合规格或原版。
- **已知不移植**：原版有但计划/README 明确不做的部分。

| 功能 | 规格/原版要求 | 当前实现位置 | 实际运行 | 结论/缺口 |
|---|---|---|---|---|
| 鼠标捕获开启/恢复 | 进入 raw/alt screen 时开启，退出/panic 恢复 | `src/main.rs:93-124`、`TerminalGuard` | 配置存在 | 捕获有配置；事件被丢弃；真实宿主终端投递未验证 |
| 工具栏按钮点击 | new/edit/connect/delete/quit/help 可点击 | `src/ui/toolbar.rs:77-183` 生成命中矩形；`src/app.rs:2105-2113` 分派 | 入口阻断 | 逻辑在，仅 new 有直接测试；其余按钮点击未测 |
| 侧边栏单击选中 / 双击连接 | 单击选中，双击连接；需处理滚动后的列表 | `src/app.rs:2120-2138`；`src/ui/sidebar.rs` | 入口阻断 | 直接测试已覆盖基本点击；滚动偏移后的点击、第二行点击、滚轮未覆盖 |
| 侧边栏滚轮 | 原版侧边栏是 `ScrollBox(scrollY)`，支持滚轮滚动 | 无 | 不可用 | **未实现** |
| Tab 单击切换 / 双击关闭 | 单击切换，双击关闭 | `src/ui/tab_bar.rs` 命中矩形；`src/app.rs:2140-2152` | 入口阻断 | 直接测试覆盖；tab 很多时截断/重叠未测 |
| 拖动分隔线调整宽度 | 拖动改变侧边栏宽度并 clamp | `src/app.rs:2114-2117, 2206-2215`；`src/ui/divider.rs` | 入口阻断 | 逻辑在；宽度为 `col + 1`，比原版 `dragStartWidth + delta` 多 1 列；clamp 常量也不同（18..48 vs 原版 15..80，可视为设计选择） |
| 帮助弹窗拖动 | 拖动弹窗并限制在屏幕内 | `src/ui/help_popup.rs:94-107`；`src/app.rs:1928-1948` | 入口阻断 | `drag_to` 有单元测试；没有走 `handle_mouse` 的拖动测试 |
| 帮助弹窗滚轮 | 滚轮滚动帮助 | `src/app.rs:1950-1958` | 入口阻断 | 逻辑存在，无鼠标事件测试 |
| 确认框按钮点击 | 点击 Cancel / Confirm 生效，模态拦截背后鼠标 | `src/ui/confirm_dialog.rs` 命中矩形；`src/app.rs:1965-1976` | 入口阻断 | 逻辑存在；无鼠标点击按钮测试、无模态穿透测试 |
| 表单字段点击聚焦 + 光标定位 | 聚焦字段、光标放到点击位置、不自动全选 | `src/app.rs:2050-2060`；`src/ui/connection_form.rs:403-434` | 入口阻断 | 有直接测试但断言了错误偏移；字段绘制从 `rect.x + 1` 开始，点击偏移却用 `col - rect.x`；未处理横向滚动和宽字符 |
| 表单文本拖选 | 规格：任意文本拖动选择，表单输入支持拖选 | 无（`handle_form_mouse` 不处理 `Drag`；`TextInput::set_cursor` 清除 anchor） | 不可用 | **未实现** |
| 表单认证切换/保存/取消/删除按钮点击 | 点击切换认证、Save 提交、Cancel 关闭、Delete 弹确认 | `src/ui/connection_form.rs:835-889, 993-1044` 命中矩形；`src/app.rs:2022-2049` | 入口阻断 | 逻辑存在；没有鼠标点击这些按钮的测试；认证行非按钮区域点击与原版“整行点击切换”不一致 |
| 按住眼睛图标显示密码 | 按下显示、松开恢复掩码 | `src/ui/connection_form.rs:934-965`；`src/app.rs:2015-2020, 2063-2070` | 入口阻断 | 直接测试覆盖按下/松开；未测试拖出按钮后松开、右键等边缘 |
| 表单右键粘贴 | 规格：右键表单字段粘贴；原版只在字段上触发 | `src/app.rs:2071-2097` | 入口阻断 | **范围过宽**：弹窗内任意位置（含按钮/空白）都会读取剪贴板并粘贴到当前焦点字段；`paste_text` 在焦点为按钮时为空操作但仍提示 `Pasted to form`；无测试 |
| 终端拖拽选择自动复制 | 仅可见活动终端可拖选；自动写系统剪贴板；隐藏 tab 清除选区 | `src/app.rs:2154-2168, 2206-2255`；`src/terminal/emulator.rs:175-219`；`src/terminal/render.rs` | 入口阻断 | 直接测试覆盖基本选择/复制和隐藏 tab 清理；未测 CJK、反向拖选、滚出区域、滚动历史中选区；（OSC52 为“可尝试”，当前仅 arboard，不算硬缺陷） |
| 终端内右键粘贴 | 右键终端粘贴系统剪贴板（规范化换行，bracketed paste 编码） | `src/app.rs:2257-2269`；`1874-1893` | 入口阻断 | 直接测试覆盖已连接成功/剪贴板错误；**未连接时静默无提示**（原版粘贴目标会报 `Not connected`）；未连接终端点击还会建立选区，连接后可能残留高亮 |
| 终端滚轮滚动本地历史 | 滚轮滚动 scrollback（规格 §4.4） | `src/app.rs:1985-1997`；`src/terminal/emulator.rs:128-154` | 入口阻断 | 直接测试覆盖普通 scrollback 上下滚；备用屏 overlay 下滚轮路径未测 |
| SFTP 面板单击/双击进入目录 | 规格未要求；原版仅在 SFTP tab 上处理命令模式右键粘贴；Rust 额外实现了面板单击选中、双击目录进入 | `src/app.rs:2169-2203`；`src/ui/sftp_view.rs` | 入口阻断 | 直接测试覆盖双击目录；单击选择、第二面板、滚动后的点击命中未测；额外的面板鼠标能力需保留并测试 |
| SFTP 右键粘贴命令行 | 规格：右键 SFTP 命令行粘贴；原版 SFTP tab 任意位置只要处于命令模式即可触发 | `src/app.rs:2270-2280` | 入口阻断 | **命中范围缺陷**：只命中左右列表的 `local_inner` / `remote_inner`，不包含底部命令行、路径行、表头区域；现有测试点在面板内所以未发现 |
| SFTP 文件列表滚轮 | 原版两个列表是 `ScrollBox(scrollY)`，支持滚轮 | 无 | 不可用 | **未实现** |
| 模态打开时鼠标隔离 | Help / Confirm / Form 打开时不允许鼠标操作穿透到后台 | `src/app.rs:1928-1983` 提前分支 | 入口阻断 | 分支结构正确；无鼠标穿透测试（尤其帮助打开时点击背景） |
| 远端鼠标协议转发 | 原版 `forwardMouse` 将鼠标事件转发给远端程序（PTY 应用） | 无 | 不适用 | **已知不移植**：README/计划已列为限制；终端鼠标仅用于本地选择/粘贴/滚轮 |

---

## 4. 问题清单（按优先级）

### P0-1 真实事件入口丢弃所有鼠标事件（阻断级）

- **位置**：`src/app.rs:1563-1567`
- **现象/影响**：整个鼠标功能（所有 9 类鼠标操作）在真实程序中完全不可用。
- **证据**：
  - `src/main.rs:443-461` 将 crossterm `Event` 发送为 `AppEvent::Terminal`。
  - `handle_app_event` 只匹配 `Event::Key`。
  - `App::handle_mouse`（`src/app.rs:1922`）是 `pub` 的但没有任何生产代码调用它（只有测试直接调用）。
  - release 实机 ConPTY 注入工具栏点击无效果。
- **修复建议**：在 `AppEvent::Terminal(event)` 中完整分发：

```rust
AppEvent::Terminal(event) => match event {
    crossterm::event::Event::Key(key) => self.handle_key_event(&key),
    crossterm::event::Event::Mouse(mouse) => self.handle_mouse(mouse),
    crossterm::event::Event::Paste(text) => self.handle_paste(&text),
    crossterm::event::Event::Resize(cols, rows) => self.on_resize(cols, rows),
    _ => {}
},
```

  建议抽成 `pub fn handle_terminal_event(&mut self, event: Event)`，便于用集成测试直接覆盖真实入口路径（与 `main` 走同一个函数）。

### P0-2 测试与冒烟未覆盖真实输入入口（导致 P0 漏检）

- **实测**：现有 8 个鼠标测试直接调用 `app.handle_mouse`；ConPTY 冒烟只验证键盘 F1/Ctrl+Q；没有 `Event::Mouse` 测试、没有事件路由测试、没有 `Event::Paste` / `Event::Resize` 路由测试。
- **修复建议**：
  - 新增测试：通过 `handle_app_event(AppEvent::Terminal(Event::Mouse(...)))` 驱动关键点击（至少工具栏、表单、侧边栏、终端右键），确保入口不可绕过。
  - 更新 ConPTY 冒烟脚本：注入 SGR 鼠标序列点击工具栏 new，断言出现 “New Connection”。
  - 修复后重跑 release 构建与实机冒烟。

### P1-1 表单输入不支持鼠标拖选文本

- **规格**：`docs/rewrite-plan.md:432` 明确“任意文本拖动选择……表单输入支持拖选”。
- **现状**：
  - `handle_form_mouse`（`src/app.rs:2006-2100`）只处理左键 Down/Up、右键 Down，不处理 `Drag`。
  - `TextInput::set_cursor`（`src/ui/connection_form.rs:174-177`）会清空 `anchor`，没有鼠标拖选状态。
  - 密码自定义 `PasswordEdit` 也没有选区/拖选支持。
- **建议**：为表单文本字段增加鼠标拖选（按下设置 anchor 与光标，拖动更新焦点光标并保留 anchor，松开结束；绘制复用现有 `selection()` 高亮）；至少覆盖 Name/Host/Port/Username/Key Path，密码字段按原版/产品决定是否支持（掩码下若支持需注意不泄露明文）。同时增加拖选后输入替换、右键粘贴覆盖选区等测试。

### P1-2 表单字段点击光标位置偏移 + 宽字符/滚动处理错误

- **位置**：
  - 字段矩形从 `field_x` 开始（`src/ui/connection_form.rs:736-743`），文本绘制区域为 `rect.x + 1`（`754-763` 等）。
  - 鼠标偏移计算：`offset = col - rect.x`（`src/app.rs:2057`、`2083`），没有减 1。
  - 现有测试 `mouse_form_eye_reveals_while_held_and_field_click_places_caret` 点击 `field_x + 2` 并断言 `cursor == 2`，把偏移固定为错误值。
- **另外**：
  - 当输入框内容超出可视宽度时，`draw_text_content` 根据光标计算显示起点 `start`，但鼠标点击偏移没有加回 `start`，长文本点击定位会错位。
  - 偏移使用终端列数（cell）而不是字符索引，CJK 宽字符占用 2 列时会定位错误。
- **建议**：抽取“屏幕列 -> 字符索引”的坐标换算函数，考虑左侧 inset（`rect.x + 1`）、显示滚动起点、宽字符宽度；修正测试期望并补充 CJK、长文本滚动后点击的测试。

### P1-3 SFTP 右键粘贴命中范围错误（命令行点不到）

- **规格**：`docs/rewrite-plan.md:433` 要求“右键（终端 / SFTP 命令行 / 表单字段）粘贴”；原版 `sftp-tab.ts` 的 `mainBox` 在整个 SFTP tab 上处理右键，只要 `cmdMode` 为真就请求粘贴。
- **现状**：
  - `App::render` 只记录两个列表内部矩形：`sftp_local_area = info.local_inner`、`sftp_remote_area = info.remote_inner`（`src/app.rs:2438-2443`）。
  - `handle_right_down` 只判断这两个矩形（`src/app.rs:2270-2280`）。
  - 底部命令行（`src/ui/sftp_view.rs:155-214`）、顶部路径行、标题/提示行、边框都不在命中范围。
  - 现有测试右键点在面板内部（col=70, row=5），因此没有暴露。
- **建议**：记录整个 SFTP 内容区（或命令行区域）矩形，处于命令模式时右键 SFTP 内容区（含命令行）都触发粘贴；补充右键点命令行/路径行/面板外的测试，以及命令模式未开启时右键不粘贴、不报错的测试。

### P1-4 侧边栏与 SFTP 列表缺少滚轮滚动

- **原版**：`sidebar.ts` 使用 `ScrollBox(scrollY)`，`sftp-tab.ts` 的 local/remote 列表也使用 `ScrollBox(scrollY)`，鼠标滚轮可滚动列表。
- **现状**：
  - `handle_mouse` 的 `ScrollUp/ScrollDown` 分支只检查 `last_terminal_area` 并调用终端 `scroll_up/down`（`src/app.rs:1985-1997`）。
  - 侧边栏、SFTP 面板没有任何滚轮处理。
  - 帮助弹窗的滚轮已实现（`self.help.is_some()` 分支），终端普通历史滚轮已实现。
- **注意**：现有渲染每次都会 `ensure_visible()` / `ensure_index_visible()` 依据选区强制滚动（`src/ui/sidebar.rs:67-73`、`src/ui/sftp_view.rs:51-56`）。如果实现“滚轮只滚视口、不改变选中项”，需要把自动保持可见的触发条件与渲染解耦，否则下次渲染会把滚动位置拉回选中项。可先明确两种行为之一：
  1. 原版式视口滚动（选区可离开视口）：改 `draw_*` 只在选择变化/加载完成/键盘移动时 `ensure_visible`。
  2. 滚轮移动选区（实现简单、选中项始终可见）：需在规格/文档中明确为有意差异。
- **建议**：优先按原版式视口滚动实现，至少保证长连接列表和长 SFTP 目录滚轮可用；补对应测试。

### P2-1 表单右键粘贴范围过宽/误报状态

- **位置**：`src/app.rs:2071-2097`
- **问题**：
  - 右键在弹窗内任意位置都会走剪贴板读取；即使点在 Save/Cancel/Delete/Auth 行/空白处也会把内容粘贴到“当前焦点字段”（可能不是点击处）。
  - 若当前焦点是按钮（Save/Cancel/Delete/Auth），`FormModal::paste_text` 实际不插入任何内容，但代码仍会设置 `Pasted to form` 成功状态。
  - 原版只有文本字段/条件字段盒子的 `onMouseDown` 在右键时请求粘贴，按钮/认证行/弹窗空白不触发。
- **建议**：仅当右键命中可编辑字段矩形时聚焦并粘贴；否则忽略右键。粘贴成功与否以实际字段接受文本为准。

### P2-2 表单认证行点击行为与原版不一致

- **原版**：Auth 行（`authRow`）左键点击整行即切换 Key/Password（`D:\Code\ssh-cli\src\ui\connection-form.ts` 中 `authRow.onMouseDown` 切换认证类型）。
- **现状**：只有点在 Key/Password 标签矩形内才切换；点在 Auth 行其它区域（标签/空白）只聚焦 `FormFocus::Auth`，不切换（`src/app.rs:2022-2033`、`2050-2061`）。
- **建议**：确认目标行为；若对齐原版，整行点击触发一次按当前状态切换（而不是仅点特定侧）；并补点击测试。

### P2-3 终端未连接时右键粘贴无反馈；点击仍建立选区

- **位置**：`src/app.rs:2257-2269`（右键只在 `Connected` 时粘贴，其它状态直接返回，不改焦点、不提示）；`src/app.rs:2154-2168`（左键选择不检查连接状态，而 `render_terminal` 仅在 `Connected` 时绘制）。
- **原版**：终端右键回调会 `focusTerminal(); clipboard.paste()`，粘贴目标会报 `Not connected`。
- **建议**：右键终端区域时先聚焦终端；未连接时给 `Not connected` 警告（若规格要求保持原版）；非 Connected 状态不建立/保留选区，或在进入 Connected 时清空旧选区。

### P2-4 分隔线拖动宽度有 1 列偏差

- **位置**：`src/app.rs:2206-2215`：`let width = col.saturating_add(1);`
- **原版**：`dragStartWidth + (e.x - dragStartX)`，即鼠标列号与分隔线目标列一致。
- **建议**：使用拖动起点/初始宽度计算 `drag_start_width + (col - drag_start_col)`，并 clamp；同时检查 `area.x != 0` 场景（当前实现未减 `area.x`，全屏下 `area.x=0` 时只是 +1 偏差）。

### P2-5 其他边界/健壮性

- 双击判定 `last_click` 在点击空白/其它区域后不会清零：`click A -> 点击终端 -> 300ms 内再点 A` 会被判为双击（参考原版 sidebar/tab 也各自维护 lastClick，影响很小，可顺手在非目标点击时清理）。
- 帮助弹窗滚轮在弹窗外部也生效（`help.is_some()` 分支不检查 `help_rect`）；作为模态可能可接受，但最好与规格/原版确认。
- 表单 `form_hits` / `confirm_hits` / `help_rect` 依赖至少一次渲染；启动时 `dirty=true` 先绘制再收事件，正常；但在测试或窗口极小（宽高不足导致提前返回）时命中矩形可能全零，需要测试小尺寸下的行为（不应 panic）。

---

## 5. 同根因连带问题

### 5.1 `Event::Resize` 被丢弃，窗口 resize 不生效

- `src/main.rs:436` 只在启动时调用一次 `app.on_resize(initial_size.width, initial_size.height)`。
- 运行期间 `Event::Resize(cols, rows)` 被 `handle_app_event` 丢弃，因此：
  - `TerminalEmulator` 的 rows/cols 不会更新；
  - 远端 PTY 不会收到 `window_change`（只有初始尺寸）；
  - ratatui 自身可能在下次 draw 时自动调整 buffer，导致渲染区域与 emulator 网格不一致；
  - 侧边栏宽度 clamp / 网格尺寸计算不刷新。
- 与 P0 一起在 `handle_app_event` 补 `Event::Resize(cols, rows) => self.on_resize(cols, rows)`，并补测试断言 emulator 尺寸变化和 `SshHandle::resize` 调用。

### 5.2 `Event::Paste` 被丢弃

- `App::handle_paste` 与测试均已存在，但真实事件循环只有键盘 Key 会进入 `handle_key`。
- `handle_app_event` 需补 `Event::Paste(text) => self.handle_paste(&text)`。
- 额外注意：当前依赖 `crossterm 0.29`，检查其源码可见 Unix parser 支持 `\x1b[200~...\x1b[201~` -> `Event::Paste`，Windows parser 中未看到 bracketed paste 解析分支；Windows Terminal / VS Code 下的 bracketed paste 实际到达方式（是否被转成逐字符 Key 事件）需要单独验证，避免粘贴内容被误当快捷键。此项与鼠标同为输入入口问题，建议一并列入下一轮验证。

---

## 6. 修复实施计划

### 阶段 0：接通事件入口（P0，最先做）

1. 在 `src/app.rs` 的 `handle_app_event` 中路由 `Event::Mouse`、`Event::Paste`、`Event::Resize`（建议抽出 `handle_terminal_event` 公共入口，供 main 与测试共用）。
2. 新增入口级测试（使用 `AppEvent::Terminal`，不要直接调 `handle_mouse`）：
   - 鼠标点击工具栏 new → 表单打开。
   - 鼠标点击/拖选终端 → 剪贴板收到文本。
   - 鼠标右键终端（已连接）→ 输入发送到 fake SSH channel。
   - `Event::Paste` → 表单/终端粘贴；`Event::Resize` → emulator 尺寸变化且发出 resize 命令。
3. 编译 release，更新 ConPTY 冒烟脚本：注入 SGR 鼠标点击工具栏 new 断言 “New Connection” 出现；再注入右键/滚轮做基本验证。
4. 修复文档与验收记录（`docs/implementation-plan.md` §5 中“鼠标测试已覆盖”的表述需要注明只覆盖状态机，修复后补入口级证据）。

### 阶段 1：修复 P1 功能缺口

1. **表单鼠标完整支持**：
   - 修复字段点击光标偏移（处理 `rect.x + 1`、水平滚动 start、CJK 宽度）；更新现有错误断言。
   - 实现文本字段拖选（Down 设 anchor，Drag 更新，Up 完成）；复用现有选区绘制与粘贴替换逻辑。
   - 测试：点击定位（含 CJK、长文本滚动后）、拖选高亮、拖选后键入替换、拖选后右键粘贴。
2. **SFTP 右键粘贴范围**：
   - 记录 SFTP 内容区或命令行矩形；命令模式下右键内容区/命令行均可粘贴；非命令模式忽略。
   - 测试：右键命令行行、路径行、面板内；命令行未开启不粘贴。
3. **滚轮**：
   - 侧边栏和 SFTP 两个列表面板支持滚轮；明确并实现“视口滚动”或“移动选区”语义，处理 `ensure_visible` 逻辑避免回弹。
   - 测试：长列表滚轮后可视窗口变化/选择保持可见；帮助滚轮回归。

### 阶段 2：P2 一致性修正

1. 表单右键仅在可编辑字段内触发粘贴；未命中字段不读剪贴板、不改状态。
2. Auth 行整行点击切换（按原版）或明确记录保留当前按钮式行为。
3. 终端未连接右键提示 `Not connected`；未连接终端不建立选区。
4. 分隔线拖动宽度公式改为按起点增量计算，消除 1 列偏移。
5. 双击计时在非目标点击时清理（可选）。

### 阶段 3：测试与验收补强

- 单元/集成测试：入口级鼠标分发、模态鼠标隔离（Help/Confirm/Form 打开时点击背景无效果）、表单按钮点击（Save/Cancel/Delete/Auth）、确认框按钮点击、帮助拖动/滚轮、工具栏六个按钮、滚动后侧边栏点击、SFTP 命令行右键、列表滚轮、分隔线精确宽度、CJK/长文本字段点击。
- E2E/PTY 冒烟：保留键盘冒烟并新增鼠标断言；release 产物验证。
- 人工验收矩阵：真实 Windows Terminal 与 VS Code 集成终端（Windows 鼠标事件投递、右键粘贴、拖动分隔线、tab 双击关闭、终端拖选复制、SFTP 列表滚轮/右键、Windows Terminal 与 ConPTY 下的滚轮方向与坐标）。

### 验收命令

```powershell
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo test --test keyring_compat_test -- --ignored
cargo build --release
# 更新后的 pywinpty 鼠标冒烟脚本
```

---

## 7. 风险与待确认项

1. **真实终端鼠标投递尚未验证**：
   - 当前代码在 Windows 上使用 crossterm 0.29 的 `EnableMouseCapture`（WinAPI 设置控制台输入模式）；crossterm Windows 后端通过 `MOUSE_EVENT_RECORD` 解析鼠标事件。
   - 之前所有冒烟都在 pywinpty/ConPTY 内进行，未在真实 Windows Terminal / VS Code 窗口验证鼠标事件是否按预期到达；修好 P0 后必须人工验证。
   - 此外 crossterm 的 Windows `enable_mouse_capture` 会把控制台输入模式直接设为固定值 `0x0010 | 0x0080 | 0x0008`，可能与 raw mode 的其它标志交互；若实机出现事件模式异常，需要单独排查（不是当前 P0 的原因，P0 已足以解释鼠标完全无响应）。
2. **滚轮语义选择**：侧边栏/SFTP 列表原版是 ScrollBox 视口滚动；当前 Rust 列表渲染会自动 `ensure_visible` 跟随选中项。实现前需要决定严格对齐原版（视口独立滚动）还是接受“滚轮移动选中项”的简化行为，并在文档中记录。
3. **表单拖选范围**：规格明确要求表单输入拖选；密码字段原版是自定义渲染的掩码字段，是否支持拖选/复制需要产品确认；普通字段（Name/Host/Port/Username/Key Path）应优先补齐。
4. **远端鼠标协议转发**：原版 `terminal-tab.ts` 的 `resolveForwardMouse` 会向远端终端应用转发鼠标协议；当前实现已明确列为已知限制（`README.md` / `README.zh.md` / `docs/implementation-plan.md` §5.4），本次不改变该范围，但应在文档中继续明确“终端内 vim/tmux 等应用的鼠标操作不可用”。
5. **Bracketed paste（附带）**：Windows 后端 crossterm 对 bracketed paste 的实际事件形式需要单独确认。

---

## 8. 证据索引

### 8.1 源码

| 位置 | 内容 |
|---|---|
| `src/main.rs:443-461` | 输入线程读取 crossterm 事件并发送 `AppEvent::Terminal`（包含按键/鼠标/粘贴/尺寸） |
| `src/main.rs:93-124` | `TerminalGuard::enter` / 恢复：进入 alternate screen、`EnableMouseCapture`、`EnableBracketedPaste`、raw mode |
| `src/main.rs:436` | 启动时调用一次 `app.on_resize` |
| `src/app.rs:1563-1567` | **P0 根因**：`AppEvent::Terminal` 只处理 `Event::Key` |
| `src/app.rs:1922-2004` | `App::handle_mouse`：帮助/确认/表单/终端滚轮/左键/拖动/右键分发 |
| `src/app.rs:2006-2100` | 表单鼠标处理（字段点击、认证按钮、保存/取消/删除、眼睛、右键粘贴） |
| `src/app.rs:2102-2204` | 左键：工具栏、分隔线、侧边栏、tab、终端、SFTP 面板 |
| `src/app.rs:2206-2255` | 拖动（分隔线/终端选区）与松开复制 |
| `src/app.rs:2257-2281` | 右键粘贴：终端与 SFTP 面板命中范围 |
| `src/app.rs:2409-2458` | 渲染时写入命中矩形；SFTP 重置 `last_terminal_area`；各 tab 区域记录 |
| `src/ui/connection_form.rs:403-434` | `focus_field_mouse`（鼠标聚焦与光标） |
| `src/ui/connection_form.rs:736-763` | 表单字段矩形与文本从 `rect.x + 1` 开始绘制 |
| `src/ui/connection_form.rs:934-965` | 密码字段与眼睛图标矩形 |
| `src/ui/sftp_view.rs:143-153` | SFTP 面板内部矩形（被 App 记录为右键/点击命中区） |
| `src/ui/sftp_view.rs:155-214` | SFTP 命令行不在上述命中区内 |
| `src/ui/sidebar.rs:67-83` | 侧边栏渲染与自动保持选中项可见 |
| `src/ui/help_popup.rs:94-107` | 帮助拖动与边界 clamp |
| `src/ui/divider.rs:9-35` | 侧边栏宽度 clamp（18..48，原版 15..80） |

### 8.2 测试现状

| 测试 | 覆盖内容 | 盲区 |
|---|---|---|
| `tests/app_key_routing_test.rs` 8 个含鼠标调用的测试 | 直接调用 `handle_mouse`：工具栏 new、分隔线、终端选择/右键、侧边栏、tab、终端滚轮、SFTP 面板双击/右键、眼睛/字段点击 | 全部绕过 `AppEvent::Terminal(Event::Mouse)`；未测按钮 Save/Cancel/Delete、表单右键/拖选、SFTP 命令行右键、列表滚轮、帮助拖动/滚轮、确认框鼠标点击 |
| `tests/ui_render_test.rs` | 命中矩形和渲染内容 | 仅验证几何，不验证事件消费与模态阻挡 |
| `tests/app_lifecycle_test.rs` | Tab 生命周期、后台关闭、Idle 等 | 不覆盖鼠标输入入口 |
| 既有 ConPTY 冒烟 | 渲染、F1 帮助、Ctrl+Q 退出 | 未注入任何鼠标事件 |

### 8.3 对照文档/原版

- `docs/rewrite-plan.md:145-174`：§3.1 事件循环要求输入事件含按键、鼠标、resize、paste；§3.2 只有活动 tab 接收鼠标。
- `docs/rewrite-plan.md:427-439`：鼠标行为表（侧边栏、拖选、右键、工具栏、tab、分隔线、帮助、表单点击、眼睛）。
- `docs/rewrite-plan.md:274, 281-285`：终端滚轮、复制粘贴与选区限制。
- 原版 `D:\Code\ssh-cli\src\index.ts`：`useMouse: true`。
- 原版 `src/ui/connection-form.ts`：字段、认证行、眼睛、按钮的 `onMouseDown`；右键粘贴只注册在字段上。
- 原版 `src/sftp/sftp-tab.ts`：`mainBox.onMouseDown` 在整个 SFTP tab 处理命令模式右键粘贴；列表使用 `ScrollBox(scrollY)`。
- 原版 `src/ui/sidebar.ts` / `tab-bar.ts` / `toolbar.ts` / `divider.ts` / `help-popup.ts` / `confirm-dialog.ts`：各自鼠标绑定。
- 原版 `src/app/terminal-tab.ts`：`forwardMouse` 远端鼠标转发（当前 Rust 版有意未移植）。

---

## 9. 下一步建议

先做 **阶段 0 的入口修复与入口级测试**（改动很小，但决定鼠标是否“真的存在”），然后重新构建 release 并用真实 Windows Terminal 验证基本点击/拖选/右键/滚轮；随后按阶段 1/2 补齐表单拖选、SFTP 命令行右键、列表滚轮和 P2 偏差。等这些完成后再更新 `docs/implementation-plan.md` §5 的验收记录，避免把“直接调用 `handle_mouse` 的单元测试通过”误写成“鼠标功能已验收”。
