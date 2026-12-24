# 鼠标功能实现清单

- 生成日期：2026-12-24
- 对应代码基线：`94befee feat: migrate legacy data and document mouse audit`；后续已修复 P0 事件入口与 Debug 输入日志
- 关联文档：`docs/mouse-audit.md`（问题检查、缺口与修复计划）
- 本文范围：**只列当前代码里已经存在的鼠标实现**，包括入口配置、命中区域、事件状态机、各区域行为、剪贴板/选区、渲染反馈、文档生成与测试覆盖；同时标注当前是否真正可从真实输入到达。

> 状态说明：此前 `App::handle_app_event` 只把 `Event::Key` 交给 App，导致所有鼠标事件被丢弃；该 P0 已修复。现在 `Event::Mouse` / `Event::Paste` / `Event::Resize` 均经 `App::handle_terminal_event` 分发，鼠标测试也已改为从 `AppEvent::Terminal(Event::Mouse(...))` 进入。下表“真实输入是否可达”已按修复后状态标注。

---

## 1. 总体分层

```text
终端层
  src/main.rs
    TerminalGuard::enter() / Drop / panic hook
    EnableMouseCapture / DisableMouseCapture
    crossterm event::poll/read 输入线程 -> AppEvent::Terminal(event)
        │
        ▼
App 事件入口（已接线）
  src/app.rs: App::handle_app_event
    AppEvent::Terminal(event) -> App::handle_terminal_event
      Event::Key    -> handle_key_event
      Event::Mouse  -> handle_mouse
      Event::Paste  -> handle_paste
      Event::Resize -> on_resize
        │
        ▼
鼠标状态机
  App::handle_mouse
    ├─ help 模态分支（拖动/滚轮/拦截）
    ├─ confirm 模态分支（Cancel/Confirm 按钮点击）
    ├─ form 模态分支（字段/按钮/眼睛/右键）
    └─ 非模态分支（滚轮 / 左键按下 / 拖动 / 松开 / 右键）
        │
        ├─ 共享状态：last_click、divider_drag、terminal_drag、help_drag、form_eye_held
        ├─ 渲染期命中矩形：sidebar_rect、divider_rect、last_terminal_area、
        │                   sftp_local_area、sftp_remote_area、toolbar_hits、tab_hits、
        │                   form_hits、confirm_hits、help_rect
        └─ 产出：修改 App 状态、生成 AppEffect（连接/关闭/加载等）、
                读写 ClipboardOps、设置状态栏消息
        ▼
渲染与命中区域生成
  src/app.rs:2332-2476 App::render
    draw_toolbar / draw_sidebar / draw_tab_bar / draw_terminal_panel
    draw_sftp_view / draw_connection_form / render_confirm_dialog / draw_help_popup
        │
        ▼
测试
  tests/app_key_routing_test.rs（经 AppEvent::Terminal(Event::Mouse) 进入）
  tests/ui_render_test.rs（命中矩形与渲染）
  tests/terminal_test.rs（选区文本）
  tests/clipboard_test.rs（剪贴板结果/状态）
```

---

## 2. 终端层与事件入口

### 2.1 鼠标捕获的开启与恢复

| 位置 | 实现 |
|---|---|
| `src/main.rs:108-124` `TerminalGuard::enter` | 检查 stdout 是交互式终端；启用 raw mode；`execute!` 依次进入 alternate screen、`EnableMouseCapture`、`EnableBracketedPaste` |
| `src/main.rs:93-103` `restore_terminal_best_effort` | `execute!` 依次 `DisableBracketedPaste`、`DisableMouseCapture`、`LeaveAlternateScreen`、显示光标；再 `disable_raw_mode()` |
| `src/main.rs:127-131` `Drop for TerminalGuard` | 析构时调用 `restore_terminal_best_effort` |
| `src/main.rs:525-529` panic hook | panic 时先调用 `restore_terminal_best_effort` 再执行默认 hook |
| `src/main.rs:519-540` `main` | 退出路径调用 `run_tui`，错误时返回非零；`run_tui` 在退出阶段 `drop(terminal)` / `drop(guard)` |

鼠标捕获实际由 `crossterm::event::EnableMouseCapture` 配置（Windows 下走 WinAPI 控制台模式；非 Windows 写 CSI `?1000/?1002/?1003/?1015/?1006`）。

### 2.2 输入读取线程

| 位置 | 实现 |
|---|---|
| `src/main.rs:438-462` | 启动名为 `rust-ssh-input` 的线程；循环 `event::poll(100ms)` / `event::read()`，把每个 crossterm `Event` 原样发送为 `AppEvent::Terminal(ev)` |
| `src/main.rs:180-195` 注释相关 | 输入线程与 SSH/SFTP 后台事件共用 `mpsc::UnboundedSender<AppEvent>` |
| `src/app.rs:184-186` `AppEvent::Terminal` | 定义为 `Terminal(crossterm::event::Event)` |

事件分发（已修复）：`App::handle_app_event` 将 `AppEvent::Terminal(event)` 交给 `App::handle_terminal_event`：

```rust
match event {
    Event::Key(key) => self.handle_key_event(&key),
    Event::Mouse(mouse) => {
        log_debug("input", &format!("mouse {:?} at ({}, {})", mouse.kind, mouse.column, mouse.row));
        self.handle_mouse(mouse);
    }
    Event::Paste(text) => self.handle_paste(&text),
    Event::Resize(cols, rows) => self.on_resize(cols, rows),
    Event::FocusGained | Event::FocusLost => {}
}
```

即：鼠标捕获配置、输入线程、事件分发和 `handle_mouse` 现已连通；鼠标事件同时输出 `debug` 日志（`--log-level debug` 或 `DEBUG` 环境变量启用）。

### 2.3 鼠标事件类型与按钮支持范围

`App::handle_mouse` 的匹配覆盖：

| 事件类型（crossterm） | 帮助弹窗 | 确认框 | 表单 | 非模态区域 |
|---|---|---|---|---|
| `Down(Left)` | 在弹窗内按下 → 开始拖动 | 命中按钮 → 结算 | 字段/按钮/眼睛/Delete | 工具栏/分隔线/侧边栏/tab/终端/SFTP |
| `Drag(Left)` | 拖动弹窗位置 | 忽略 | 拖动字段文本选区 | 拖动分隔线、拖动终端选区 |
| `Up(Left 或其它)` | 清除拖动锚点 | 忽略 | 结束选区/释放眼睛、恢复掩码 | 结束分隔线拖动、完成终端选区并复制 |
| `Down(Right)` | 忽略 | 忽略 | 仅在可编辑字段粘贴 | 终端粘贴 / SFTP 命令模式粘贴 |
| `ScrollUp` / `ScrollDown` | 帮助向上/下滚 3 行 | 忽略 | 忽略 | 终端滚轮 3 行 / 侧边栏 1 项 / SFTP 列表 3 行 |
| 中间键、侧键、`Moved`、`Drag(Right/Middle)` 等 | 忽略 | 忽略 | 忽略 | 忽略 |

坐标来源：使用 `MouseEvent { column, row, kind, modifiers }` 的 0-based 单元格坐标；命中判断统一用 `Rect::contains((col,row).into())`。`modifiers` 目前未参与任何鼠标逻辑。

### 2.4 模态优先级

`handle_mouse` 的分支顺序（`src/app.rs:1922-2004`）：

1. `self.help.is_some()` → 只走帮助逻辑，任何鼠标事件都不向下传递（包括滚轮、点击背景）。
2. `self.confirm.is_some()` → 只处理左键点击 Cancel/Confirm 按钮，其余全部忽略并返回。
3. `self.form.is_some()` → 进入 `handle_form_mouse`，弹窗外的点击直接忽略并返回。
4. 无模态时才处理滚轮、左键、拖动、右键。

渲染时工具栏/侧边栏/终端焦点态根据 `modal_open` 关闭高亮（`src/app.rs:2350-2355`、`2375`、`2416`、`2437`、`2450`），但命中区域仍会生成，依靠上述分支阻止穿透。

---

## 3. 鼠标相关状态与命中区域

### 3.1 交互状态字段（`src/app.rs:201-247`）

| 字段 | 类型 | 用途 |
|---|---|---|
| `last_click` | `Option<(ClickTarget, Instant)>` | 记录上一次点击目标与时间，用于 300ms 双击判定（`DOUBLE_CLICK_MS = 300`，`src/app.rs:58`） |
| `ClickTarget` | 枚举 | `SidebarItem(usize)`、`Tab(String)`、`SftpItem(PanelSide, usize)` 三种双击目标 |
| `divider_drag` | `bool` | 是否正在拖动分隔线 |
| `terminal_drag` | `Option<(Selection, Selection)>` | 终端拖选状态；保存 `(anchor, last)` 两个坐标（`Selection = ((row,col),(row,col))`） |
| `help_drag` | `Option<(u16,u16)>` | 帮助弹窗最近一次拖动位置；`Some` 表示正在拖动 |
| `form_eye_held` | `bool` | 眼睛图标按下状态；松开（任意 `Up`）恢复掩码 |

双击判定 `App::is_double_click`（`src/app.rs:1910-1920`）：

- 同一 `ClickTarget` 且两次点击间隔 `<= 300ms` 判为双击；
- 判定为双击后把 `last_click` 清为 `None`（连点三次不会触发两次双击）；
- 非双击则记录当前目标与时间。

### 3.2 渲染期写入的命中矩形

| 字段 | 写入位置 | 含义 |
|---|---|---|
| `sidebar_rect` | `src/app.rs:2358, 2372` | 整个侧边栏（含边框） |
| `divider_rect` | `src/app.rs:2359-2364, 2373` | 侧边栏右侧 1 列分隔线 |
| `last_terminal_area` | `src/app.rs:2433`（终端 tab）、`2452-2457`（Idle）、`2411/2443` 重置 | 终端网格内部区域（去掉面板边框）；SFTP tab 显式重置为 `Rect::default()`，避免被终端分支截获 |
| `sftp_local_area` / `sftp_remote_area` | `src/app.rs:2438-2440`（来自 `draw_sftp_view` 的 `local_inner` / `remote_inner`） | SFTP 左右文件列表内部区域（去掉边框，不含命令行/路径行） |
| `toolbar_hits` | `src/app.rs:2352-2356`（由 `draw_toolbar` 返回） | 每个可见工具栏按钮的动作与矩形 |
| `tab_hits` | `src/app.rs:2406`（由 `draw_tab_bar` 返回） | 每个 tab 的 `(tab_id, Rect)` |
| `form_hits` | `src/app.rs:2462-2464`（仅当 `form.is_some()`） | 表单弹窗、字段、认证按钮、保存/取消/删除、眼睛的矩形 |
| `confirm_hits` | `src/app.rs:2465-2467`（仅当 `confirm.is_some()`） | `dialog`、`cancel_button`、`confirm_button` 矩形 |
| `help_rect` | `src/app.rs:2468-2471`（仅当 `help.is_some()`） | 帮助弹窗当前矩形 |

每次 `App::render` 开始时会先重置 `sftp_local_area`、`sftp_remote_area`、`last_terminal_area`（`src/app.rs:2408-2411`），再根据当前活动 tab 类型写入对应矩形；因此隐藏 tab/SFTP tab 不会残留终端区域命中。

### 3.3 命中区域生成细节

| 区域 | 生成函数 | 细节 |
|---|---|---|
| 工具栏 | `src/ui/toolbar.rs:77-183` `draw_toolbar` | 按顺序生成 new/edit/connect/delete/quit/help 六个按钮矩形；按 Unicode 显示宽度截断；放不下的按钮不生成命中矩形；`focus` 只影响右侧焦点提示与按钮绘制 |
| 侧边栏 | `src/ui/sidebar.rs:18-142` `draw_sidebar` | 边框内每项占 2 行；`scroll` 为第一个可见项索引，绘制时按 `inner.y + row_offset * 2` 布局；选中项用 `SURFACE_ACTIVE` 高亮 |
| Tab 栏 | `src/ui/tab_bar.rs:18-85` `draw_tab_bar` | 从 `area.x + 1` 起依次绘制 ` {index} {title} `；每个 tab 返回一个矩形；空间不足时截断最后一个并停止；活动 tab 有背景色与左侧 `▎` 标记 |
| 表单 | `src/ui/connection_form.rs:695-1047` `draw_connection_form` | 返回 `FormHitAreas { popup, fields, auth_key, auth_password, save, cancel, delete, eye }`；字段矩形从 `field_x` 开始，宽为 `field_w`；眼睛矩形在密码行右端 2 列 |
| 确认框 | `src/ui/confirm_dialog.rs:121-212` `render_confirm_dialog` | 返回对话框、Cancel 按钮、Confirm 按钮矩形；按钮文本居中排列 |
| 帮助弹窗 | `src/ui/help_popup.rs:134-201` `draw_help_popup` | 用 `help_popup_rect` 计算几何（默认屏幕中心，50% 宽 × 80% 高，clamp 在屏幕内）；返回矩形写入 `help_rect` |
| SFTP | `src/ui/sftp_view.rs:23-75` `draw_panel` | 面板边框内部的 `Rect` 作为 `local_inner` / `remote_inner`；列表当前滚动偏移 `scroll_offset`、视口高度 `viewport_height` 在绘制时更新 |

---

## 4. 按区域的功能实现清单

### 4.1 帮助弹窗（`src/app.rs:1928-1963`）

已实现：

- **顶部模态**：`help.is_some()` 时拦截所有鼠标事件，不操作后台。
- **左键按下开始拖动**：仅当坐标在 `help_rect` 内；记录 `help_drag = Some((col,row))`。
- **左键拖动移动弹窗**：计算相对上次位置的 `(dx, dy)`，通过 `HelpState::drag_to(screen, current, dx, dy)`（`src/ui/help_popup.rs:94-107`）更新 `position`，并用 `clamp_popup_position_pixels` 限制弹窗完全留在屏幕内（`src/ui/help_popup.rs:20-34`）。
- **鼠标松开**：任意 `Up(_)` 清除 `help_drag`。
- **滚轮滚动**：`ScrollUp` / `ScrollDown` 调用 `help.scroll_up(3)` / `help.scroll_down(3)`（在任何位置都生效，因为帮助是当前顶层模态）。

未实现/限制：

- 点击弹窗外不会关闭帮助；中间键/右键无行为。

### 4.2 确认对话框（`src/app.rs:1965-1976`）

已实现：

- **模态拦截**：确认框打开时，不处理后台点击。
- **左键点击 Cancel 按钮**：命中 `confirm_hits.cancel_button` → `resolve_confirm(false)`。
- **左键点击 Confirm 按钮**：命中 `confirm_hits.confirm_button` → `resolve_confirm(true)`。
- 结算逻辑复用键盘路径（`src/app.rs:711-734`）：`ConfirmAction::DeleteConnection` / `DeleteFromForm` / `Responder`。
- `render_confirm_dialog` 绘制按钮与默认焦点 Cancel（`focused_button = 0`）。

未实现/限制：

- 只能点击按钮；右键、滚轮、中间键忽略；无 hover 视觉状态。

### 4.3 连接表单（`src/app.rs:2006-2100`、`src/ui/connection_form.rs:555-1047`）

命中矩形：`FormHitAreas { popup, fields: Vec<(FormFocus, Rect)>, auth_key, auth_password, save, cancel, delete, eye }`。

已实现：

1. **弹窗外点击忽略**：左键按下时先检查 `form_hits.popup.contains(pos)`，否则返回。
2. **眼睛按住显示密码**：
   - 左键按在 `form_hits.eye`（密码行右侧）→ `form_eye_held = true`，调用 `form.set_reveal_password(true)`；
   - 任意 `Up(_)` → 若 `form_eye_held` 为真则清除并 `set_reveal_password(false)`；
   - 渲染时眼睛图标在显示状态为 `theme::CYAN`，否则 `theme::TEXT_DIM`（`src/ui/connection_form.rs:955-963`）。
3. **认证方式切换按钮**：
   - 左键点击 `auth_key` 矩形 → `form.set_auth_type(AuthType::Key)`；
   - 左键点击 `auth_password` 矩形 → `form.set_auth_type(AuthType::Password)`；
   - `set_auth_type` 会 `sync_state()`、设置类型、关闭明文显示、把焦点设为 `FormFocus::Auth`（`src/ui/connection_form.rs:447-452`）。
4. **按钮点击**：
   - `save` → `submit_form()`（校验/保存/凭据处理走原有逻辑）；
   - `cancel` → `close_form()`；
   - `delete`（仅编辑时存在）→ `request_form_delete()`（打开删除确认框）。
5. **字段点击聚焦与光标定位**：
   - 在 `form_hits.fields` 中查找命中字段；
   - `offset = col - rect.x`；
   - 调用 `FormModal::focus_field_mouse(field, Some(offset))`（`src/ui/connection_form.rs:403-434`）：
     - 先 `sync_state()`，设置 `focus`，关闭密码明文；
     - 普通字段（Name/Host/Port/Username/KeyPath）设置 `TextInput` 光标并清除选区（不自动全选）；
     - Password/Passphrase 重建 `PasswordEdit`，设置 `replace_on_type = false`，光标 clamp 到字符长度；
   - Auth 行的整行字段命中也会聚焦 `FormFocus::Auth`（但不切换认证类型）。
6. **右键粘贴**：
   - 右键若命中字段 → 先聚焦并把光标放到点击位置；
   - 读取剪贴板（`handle_read_outcome`）→ 有文本则调用 `form.paste_text(&text)`；
   - 成功时状态栏 `Pasted to form`（`StatusKind::Success`）；读取失败/空时显示剪贴板错误状态。
   - `FormModal::paste_text`（`src/ui/connection_form.rs:458-484`）：
     - 普通字段过滤换行后插入当前光标位置（若存在选区则先删除选区）；
     - Password/Passphrase 走 `apply_password_paste`（首输入替换规则、去除换行）。

已补充/限制：

- 字段点击定位按 `rect.x + 1` 文本起点、显示宽度、横向滚动和 CJK 宽字符映射；`Drag(Left)` 拖动选择文本（含密码/口令掩码字段），输入或粘贴会替换选区；
- 右键粘贴只对可编辑字段生效，Auth 行/按钮/弹窗空白读取剪贴板被忽略；
- Auth 行整行点击切换 Key/Password；
- 弹窗外左键点击仍直接忽略（行为差异不影响模态隔离）。

### 4.4 工具栏（`src/ui/toolbar.rs`、`src/app.rs:2104-2113, 2283-2292`）

已实现：

- 六个按钮的命中矩形在 `draw_toolbar` 绘制时生成：`new`、`edit`、`connect`、`delete`、`quit`、`help`。
- 左键点击命中后 `handle_toolbar_action` 分派：

| 按钮 | 动作 | 实现 |
|---|---|---|
| `new` | `ToolbarAction::New` | `open_form(None)` |
| `edit` | `ToolbarAction::Edit` | `edit_selected()`（用当前选中连接打开编辑表单） |
| `connect` | `ToolbarAction::Connect` | `connect_selected()` |
| `delete` | `ToolbarAction::Delete` | `delete_selected()`（打开确认框） |
| `quit` | `ToolbarAction::Quit` | `request_quit()` |
| `help` | `ToolbarAction::Help` | `toggle_help()` |

- 快捷键文本来自 `binding_shortcut`（`src/keymap/bindings.rs`），按钮标签与焦点提示由 `draw_toolbar` 统一绘制。

限制：无 hover/highlight；窄终端下未绘制出来的按钮没有命中矩形（与可见区域一致）。

### 4.5 侧边栏（`src/app.rs:2120-2138`）

已实现：

- **点击区域**：`sidebar_rect.contains(pos)` 后计算边框内部 `inner`（`x+1, y+1, width-2, height-2`）。
- **单击选中**：
  - `item_row = row - inner.y`；
  - `index = sidebar_scroll + item_row / 2`（每项占 2 行）；
  - 若 `index < connections.len()`：设置 `selected_connection = index`、`focus = FocusZone::Sidebar`；
  - 若该点击被 `is_double_click(ClickTarget::SidebarItem(index), now)` 判为双击 → `connect_selected()` 发起连接。
- **选中高亮**：`draw_sidebar` 用 `SURFACE_ACTIVE` 背景绘制选中项的前两行（名称行与 `user@host:port` 副行）。
- **滚轮滚动**：鼠标位于 `sidebar_rect` 内时滚轮上/下移动 `sidebar_scroll` 1 项，不改变选中项；选择变化或窗口 resize 时由 `ensure_item_visible` 自动保持选中项可见。

限制：

- 点击空白区域以下/空列表不改变选中；
- 双击连接后焦点由 `start_connect` 切到终端。

### 4.6 分隔线（`src/app.rs:2114-2117, 2206-2215, 2232-2236`、`src/ui/divider.rs`）

已实现：

- **命中**：`divider_rect.contains(pos)`（侧边栏右侧宽 1 列）时左键按下记录 `(起始列, 起始宽度)`。
- **拖动调整宽度**：
  - `handle_left_drag` 中计算 `start_width + (col - start_col)`；
  - `clamp_sidebar_width(...)` 限制范围（默认宽度 28；`MIN_SIDEBAR_WIDTH = 18`、`MAX_SIDEBAR_WIDTH = 48`，同时适配小终端宽度）；
  - 若宽度变化：更新 `sidebar_width` 并调用 `self.on_resize(viewport.0, viewport.1)`（同步终端网格与 PTY resize）；
  - 返回，不继续走终端拖选逻辑。
- **松开**：`handle_left_up` 中若正在拖动则清除并返回。

限制：没有 hover 高亮。

### 4.7 Tab 栏（`src/app.rs:2140-2152, 897-920, 948-974`、`src/ui/tab_bar.rs`）

已实现：

- **命中**：遍历 `tab_hits`（由 `draw_tab_bar` 每帧生成 `(tab_id, Rect)`），取第一个包含点击坐标的 tab。
- **单击切换**：`is_double_click(ClickTarget::Tab(id), now)` 为 false 时调用 `activate_tab(&id)`：
  - 清除后台终端 tab 的旧选区（避免隐藏 tab 选区混入复制）；
  - `tabs.set_active(id)`；
  - `focus_content()`（Sftp tab → `FocusZone::Sftp`，否则 Terminal）；
  - 清空 `terminal_drag`；
  - 若目标是 SFTP tab，触发 `refresh_sftp_if_due(id, false, now)`（2 秒 TTL）。
- **双击关闭**：同一 tab 在 300ms 内第二次左键按下 → `close_tab(&id)`：
  - 终端 tab：取走 `ssh` handle 生成 `AppEffect::Disconnect`；
  - SFTP tab：`state.destroy()` + `AppEffect::CloseSftp`；
  - 更新 live 连接集合；
  - 若 tab 全部关闭：焦点回 Sidebar、清空 `terminal_drag`；
  - 若关闭的是活动 tab：`focus_content()`、清空 `terminal_drag`、按需刷新新活动 SFTP 的负载。

限制：只能左键单击/双击；没有中键关闭；tab 溢出不支持横向滚动（只生成已绘制 tab 的命中矩形）。

### 4.8 终端面板（`src/app.rs:1985-2003, 2154-2168, 2206-2255, 2257-2269`、`src/terminal/*`）

已实现：

1. **选区与拖选复制**：
   - 左键按下（`last_terminal_area.contains(pos)`）：
     - 焦点设为 Terminal；
     - 坐标转换为终端本地 `(row, col)`，分别 clamp 到 `term.rows()-1` / `term.cols()-1`；
     - `tab.selection = Some((point, point))`；
     - `terminal_drag = Some(((point,point),(point,point)))`。
   - 左键拖动：
     - 取存储的 anchor，按当前鼠标位置（clamp 在终端区域内并限制到网格尺寸）计算 `current`；
     - `tab.selection = Some((anchor, current))`（实时高亮）；
     - 更新 `terminal_drag` 的 last。
   - 左键松开：
     - 取出 `terminal_drag`；
     - `anchor == last`（单击未拖动）→ `selection = None`；
     - 否则 `selection = Some((anchor, last))`，调用 `TerminalEmulator::selection_text(anchor, last)` 提取文本；
     - 非空文本调用 `copy_to_clipboard` 写系统剪贴板；成功状态 `Copied to clipboard`，失败 `Copy failed`。
   - **选区文本提取**（`src/terminal/emulator.rs:175-219`）：
     - 支持反向拖动（自动交换起止坐标）；
     - 跨行收集，每行裁剪尾部空格，丢弃内容为空的尾部行，行间 `\n`；
     - 跳过宽字符 continuation cell；
     - 选区坐标为当前屏幕网格内的 `(row, col)`，通过 `screen.cell(row, col)` 读取。
   - **选区绘制**（`src/terminal/render.rs:51-53, 76`）：`render_terminal` 将选区内 cell 的前景/背景设为 `theme::TEXT` / `theme::SELECTION`。
   - **隐藏 tab 处理**：`activate_tab` 切换离开终端 tab 时清除旧 tab 的 `selection`（`src/app.rs:901-909`）；`handle_app_event` 的终端 tab 渲染只写当前活动 tab 的区域。
2. **右键粘贴**：
   - `handle_right_down`：命中 `last_terminal_area` 且活动 tab 是 Terminal 且状态为 `Connected`：
     - `focus = Terminal`；
     - `paste_from_clipboard()`：读取剪贴板（`handle_read_outcome`）→ `handle_paste(text)`；
     - `handle_paste` 在 `FocusZone::Terminal` 下走 `paste_to_active_terminal`：
       - `normalize_paste_str` 规范化文本（换行、去尾部换行避免立即执行）；
       - 检查活动终端状态 Connected 且有 `ssh` handle，否则提示 `Not connected`；
       - 按终端 `bracketed_paste()` 状态用 `encode_paste` 包装（`ESC[200~...ESC[201~`）；
       - 通过 `SshCommand::Input` 发送；
       - 成功状态 `Pasted to terminal`。
3. **滚轮滚动本地历史**：
   - `handle_mouse` 的 `ScrollUp/ScrollDown` 分支：鼠标位于 `last_terminal_area` 时，活动终端 tab：
     - 上滚：`tab.term.scroll_up(3)`；
     - 下滚：`tab.term.scroll_down(3)`。
   - `TerminalEmulator::scroll_up/scroll_down`（`src/terminal/emulator.rs:128-154`）：
     - 普通屏：调整 vt100 scrollback offset，限制在 `scrollback_len()` 内；
     - 备用屏：上滚时通过 `?1049l` 临时切到主屏，用 `?47h` 重新进入保留的备用屏（`alt_overlay`），下滚到 0 时回到备用屏；新输出/resize 也会离开 overlay；
     - 回滚上限为 `DEFAULT_SCROLLBACK = 10_000` 行。

已修复/限制：

- 右键粘贴要求 `Connected`；未连接时聚焦终端并提示 `Not connected`；
- 未连接时左键不建立选区，避免连接成功后残留不可见选区；
- 不向远端应用转发鼠标协议（无 xterm mouse reporting；原版 `resolveForwardMouse` 对应能力有意未移植）；
- 仅复制到系统剪贴板（`arboard`），未实现 OSC52 写宿主终端；
- 无右键菜单、中键、双击选词/选行。

### 4.9 SFTP 面板（`src/app.rs:2169-2203, 2270-2280`、`src/ui/sftp_view.rs`）

已实现：

1. **左键单击选中面板项**：
   - 命中 `sftp_local_area` 或 `sftp_remote_area`；
   - 要求当前活动 tab 是 SFTP（否则返回）；
   - `focus = FocusZone::Sftp`；
   - 设置 `state.active_side = side`（左 Local / 右 Remote）；
   - `row_offset = row - area.y`，`index = panel.scroll_offset + row_offset`；
   - 若 `index < panel.items.len()`：
     - `panel.selected_index = index`；
     - 记录该项 `is_directory`；
     - `panel.ensure_visible()`；
     - 宽 1 行列表项由 `draw_panel` 绘制，选中项使用 `theme::selection_style()` 高亮。
2. **左键双击进入目录**：
   - 同一项在 300ms 内双击，`ClickTarget::SftpItem(side, index)` 命中，且该项 `is_directory == true`；
   - 调用 `self.handle_sftp_binding(ActionId::SftpEnter)` → 走 SFTP 原有 Enter 逻辑（进入目录/触发加载）；
   - 双击文件不执行任何操作（与规格“文件不执行”一致）。
3. **右键粘贴到 SFTP 命令行**：
   - 命中整个 SFTP 内容区 `sftp_tab_area`（含面板、路径行、命令行、边框），且活动 SFTP tab 的 `cmd_mode == true`：
     - `focus = FocusZone::Sftp`；
     - `paste_from_clipboard()` → `handle_paste(text)`；
     - `handle_paste` 的 `FocusZone::Sftp` 分支调用 `state.cmd_insert_text(text)`（光标处插入命令行缓冲），随后 `copy_sftp_status` + 状态 `Pasted to SFTP`。
   - 非命令模式或非活动 SFTP 时，`handle_right_down` 不读取剪贴板、不做任何操作。
4. **滚轮滚动**：
   - 鼠标位于 `sftp_local_area` / `sftp_remote_area` 时滚轮上/下移动对应列表 `scroll_offset` 3 行，不改变选中项；
   - 键盘选择变化仍通过 `ensure_visible` 保持选中项可见；resize 也会重新保证可见。

限制：

- 命令行不支持鼠标点击定位光标；
- 面板点击/双击是 Rust 版额外加的能力（原版 `sftp-tab.ts` 仅有整个 SFTP tab 的命令模式右键粘贴；原版列表是 `ScrollBox` 负责滚轮）。

### 4.10 Idle / 空标签状态（`src/app.rs:2449-2458, 2154-2168`）

已实现：

- 无打开 tab 时 `render` 仍写入 `last_terminal_area` 为 Idle 面板内部矩形；
- 但 `handle_left_down` / 滚轮 / 右键进入后都要求存在活动终端 tab（`self.tabs.active_mut().and_then(Tab::as_terminal_mut)` 返回 `None`），所以**实际上是不做任何操作的占位处理**；
- 无选区、无粘贴目标、无滚轮效果。

---

## 5. 剪贴板、粘贴与选区共享实现

| 位置 | 实现 |
|---|---|
| `src/app/clipboard.rs:68-120` | `ClipboardOps` trait（`write_text` / `read`）；`SystemClipboard` 用 `arboard` 实现系统剪贴板；`ReadOutcome` 区分 `Text`/`Empty`/`Unsupported`/`TimedOut`/`Failed` |
| `src/app/clipboard.rs:122-145` | `copy_to_clipboard(clipboard, text)`：空文本不写；成功返回 `Copied to clipboard`（Success），失败 `Copy failed`（Error）；写失败时记录 debug 日志 |
| `src/app/clipboard.rs:147-188` | `handle_read_outcome`：将读取结果映射为文本或用户可见状态（`Clipboard is empty` / `Clipboard unsupported` / `Clipboard read timed out` / `Clipboard read failed`） |
| `src/app/clipboard.rs:35-52` | `normalize_paste_bytes` / `normalize_paste_str`：统一换行、去尾部换行（复用 `terminal::input::normalize_paste_text`） |
| `src/app.rs:1895-1904` | `paste_from_clipboard`：读剪贴板 → 处理结果 → 有文本则调用 `handle_paste` |
| `src/app.rs:1825-1872` | `handle_paste`：按模态/焦点分发到表单、终端、SFTP 命令行或提示 `Nothing to paste to`；帮助/确认框打开时忽略 |
| `src/app.rs:1874-1893` | `paste_to_active_terminal`：检查 Connected、编码 bracketed paste、发 `SshCommand::Input`、状态 `Pasted to terminal` |
| `src/terminal/emulator.rs:175-219` | `selection_text`：终端选区文本提取（反向、跨行、宽字符、裁剪尾空格/尾空行） |
| `src/app.rs:1910-1920` | 双击计时器（所有区域共用同一 `last_click` 字段与 300ms 阈值） |

测试替身：`tests/common/mod.rs` 的 `FakeClipboard` 实现 `ClipboardOps`，支持预设文本、读取结果（`ReadOutcome`）与记录写入/状态。

---

## 6. 渲染层的鼠标相关视觉反馈

| 组件 | 鼠标相关渲染 |
|---|---|
| 工具栏 | 按钮按顺序绘制；焦点侧栏/终端/SFTP 高亮由当前焦点决定，模态打开时 `focus=None`；按钮不产生 hover 样式 |
| 侧边栏 | 选中连接行背景 `SURFACE_ACTIVE`；在线状态圆点 `●`/`○`；边框颜色区分焦点 |
| Tab 栏 | 活动 tab 背景 `SURFACE_ACTIVE` + 加粗 + 左侧 `▎` 青色标记；非活动 tab 用 `TEXT_DIM` |
| 分隔线 | 固定单列 `│`；拖动时没有额外颜色反馈（原版 hover/drag 有高亮） |
| 终端 | 选区高亮 `theme::SELECTION`；光标只在活动终端聚焦且远端未隐藏光标等条件满足时设置（`terminal_cursor_position`） |
| SFTP 列表 | 选中项 `theme::selection_style()`；面板聚焦侧边框 `BORDER_ACTIVE`；当前面板路径用 `CYAN` |
| 表单 | 聚焦字段标签 `CYAN`、输入区域背景 `SURFACE_ACTIVE`；选中文本/全选高亮；密码掩码 `•`；按住眼睛时明文与 `CYAN` 眼睛图标；按钮聚焦反色 |
| 确认框 | 聚焦按钮（默认 Cancel）反色高亮；危险操作 Confirm 用 `RED` |
| 帮助 | 弹窗矩形可被拖动；底部右侧滚动位置指示 `scroll/max_scroll` |

---

## 7. 帮助与 README 中的鼠标说明（文档生成）

`src/keymap/bindings.rs:655-737` 的 `MANUAL_ENTRIES` 里有 11 条 `Group::Mouse` 文档行（只用于帮助/README 展示，不是 keymap 动作绑定）：

1. `Single-click (sidebar)` — Select connection / 选中连接
2. `Double-click (sidebar)` — Connect to selected server / 连接选中的服务器
3. `Drag to select (any text)` — Copy the selection to the clipboard / 把选中的文本复制到剪贴板
4. `Right-click (terminal / SFTP command line / form field)` — Paste the clipboard / 粘贴剪贴板内容
5. `Toolbar buttons` — new / edit / connect / delete / quit / help
6. `Single-click (tab)` — Switch to that tab / 切换到该标签页
7. `Double-click (tab)` — Close tab / 关闭标签页
8. `Drag divider` — Resize sidebar / 调整侧边栏宽度
9. `Drag help window` — Move help popup / 移动帮助弹窗
10. `Click form field` — Focus that field (click places the caret) / 聚焦该字段（光标落在点击处）
11. `Hold eye icon` — Reveal password / 按住显示密码

这些行由 `docs_to_lines` 生成到帮助弹窗，并由 `cargo run --bin gen-docs` 生成到 `README.md` / `README.zh.md` 的快捷键章节；`tests/keymap_test.rs` 断言 Mouse 分组包含这些条目，`tests/readme_sync_test.rs` 校验 README 同步。

---

## 8. 现有测试覆盖清单

### 8.1 经 `AppEvent::Terminal(Event::Mouse)` 进入的测试（`tests/app_key_routing_test.rs`）

| 测试函数 | 覆盖的鼠标实现 |
|---|---|
| `help_scroll_keys_and_paste_routing`（鼠标部分） | 终端右键粘贴成功路径、剪贴板读取失败映射状态 |
| `mouse_drag_selection_copies_only_active_tab_text` | 终端左键按下 + 拖动 + 松开；自动写剪贴板；状态 `Copied to clipboard`；焦点切 Terminal |
| `mouse_toolbar_and_divider_work` | 点击工具栏 new 打开表单；分隔线左键按下/拖动/松开按相对起点改变侧边栏宽度到精确值；小终端宽度 clamp |
| `mouse_sidebar_click_selects_and_double_click_connects` | 侧边栏单击选中第二项、双击第一项触发连接 effect |
| `mouse_tab_single_click_switches_and_double_click_closes` | tab 单击切换、双击关闭并回退到剩余 tab、产生 Disconnect effect |
| `mouse_terminal_wheel_scrolls_local_history` | 终端区域内 ScrollUp/ScrollDown 改变 `scrollback_offset` |
| `mouse_sftp_panel_double_click_enters_directory_and_right_click_pastes_command` | SFTP 面板单击切侧/选中、双击目录产生 `LoadLocal`；非命令模式右键不读剪贴板；命令行模式在面板/命令行/路径行右键均能粘贴到 `cmd_buffer` |
| `mouse_form_eye_reveals_while_held_and_field_click_places_caret` | 表单眼睛按下显示/松开隐藏且渲染出明文；字段点击聚焦并按 `rect.x+1` 正确设置光标 |
| `mouse_form_drag_selection_maps_cjk_and_scrolled_columns` | 表单拖选、选区替换；CJK 宽字符映射；长文本横向滚动后的点击定位 |
| `mouse_form_password_field_drag_selects_and_replaces` | Password 掩码字段拖选高亮、输入替换选区 |
| `mouse_form_auth_row_toggles_and_right_click_only_pastes_in_fields` | Auth 行整行点击切换；右键在 Auth/边框不读剪贴板；字段右键定位粘贴 |
| `mouse_wheel_scrolls_sidebar_without_moving_selection` | 侧边栏滚轮移动视口不改选中；重渲染不弹回；键盘选择自动跟随 |
| `mouse_wheel_scrolls_sftp_panels_without_moving_selection` | SFTP 本地/远程列表滚轮移动 `scroll_offset` 不改选中；重渲染不弹回 |
| `mouse_disconnected_terminal_warns_and_skips_selection` | 未连接终端左键不建立选区；右键提示 `Not connected` 且不读剪贴板 |
| `switching_tabs_clears_hidden_terminal_selection_and_isolates_input` | tab 切换时清理旧终端选区；输入只到活动 tab（选区清理相关实现） |

### 8.2 渲染/命中区域测试（`tests/ui_render_test.rs` 等）

- 工具栏返回按钮矩形及顺序/焦点提示：`toolbar_returns_click_rectangles_in_order_and_focus_hint`
- tab bar 标题与命中矩形：`tab_bar_draws_titles_and_returns_hit_rects`
- 侧边栏选中/滚动：`sidebar_marks_live_connections_and_highlights_selection`、`sidebar_scrolls_to_keep_selection_visible`
- 确认框默认焦点与按钮矩形：`confirm_dialog_defaults_to_safe_cancel_focus`
- 帮助生成文档、滚动与 `HelpState::drag_to`：`help_popup_renders_generated_docs_and_scrolls`、`help_popup_reaches_sftp_command_documentation`
- 表单渲染字段/按钮/眼睛/验证错误：`connection_form_renders_all_fields_and_buttons_for_new_and_edit`、`connection_form_shows_bullets_for_password_and_reveals_on_eye` 等
- SFTP 视图渲染与长目录保持可见：`sftp_view_renders_paths_panels_and_command_prompt`、`sftp_view_keeps_selected_item_visible_in_large_directory`
- 终端选区文本（`tests/terminal_test.rs`）：`terminal_selection_text_handles_ranges_and_reversed_drag`
- 剪贴板行为（`tests/clipboard_test.rs`）：复制成功/失败、空文本不写剪贴板、粘贴结果状态映射

### 8.3 测试盲区（摘要）

- P0 修复后所有鼠标测试均经 `AppEvent::Terminal(Event::Mouse(...))` 进入，不再绕过分发入口。
- P1/P2 修复后已补充：表单拖选（含 CJK 宽字符和横向滚动点击）、Password 拖选替换、Auth 行整行切换、表单右键范围、侧边栏/SFTP 滚轮、SFTP 命令行/路径行右键粘贴、未连接终端右键提示/禁止选区、分隔线精确宽度。
- 仍未直接覆盖：表单 Save/Cancel/Delete 按钮鼠标点击、帮助 `handle_mouse` 拖动/滚轮、确认框鼠标按钮点击、模态穿透边界。详细缺口与历史计划见 `docs/mouse-audit.md`。

---

## 9. 当前实现状态总表

| 能力 | 代码是否已有 | 真实输入是否可达 | 备注 |
|---|---|---|---|
| 鼠标捕获开启/恢复 | 是 | 配置已执行 | 事件经 `handle_terminal_event` 进入 App；已由 release ConPTY 冒烟验证工具栏鼠标点击 |
| 帮助拖动 / 滚轮 | 是 | 是 | 模态分支已有，缺集成测试 |
| 确认框按钮点击 | 是 | 是 | 只支持左键按钮 |
| 表单字段点击 / 光标 | 是 | 是 | 已按 `rect.x+1`、横向滚动与 CJK 宽字符映射 |
| 表单认证/保存/取消/删除点击 | 是 | 是 | Auth 行整行切换已测；Save/Cancel/Delete 按钮点击实现已有 |
| 表单眼睛按住显示 | 是 | 是 | 直接测试覆盖 |
| 表单右键粘贴 | 是 | 是 | 仅可编辑字段触发；Auth 行/按钮/空白读取剪贴板被忽略 |
| 表单文本拖选 | 是 | 是 | 文本字段与 Password/Passphrase 掩码字段均支持拖选替换 |
| 工具栏按钮点击（6 个） | 是 | 是 | 仅 new 有直接测试 |
| 侧边栏单击/双击 | 是 | 是 | 直接测试覆盖基本路径 |
| 侧边栏滚轮 | 是 | 是 | 滚轮滚动视口不改变选中项；选择变化时自动保持可见 |
| 分隔线拖动 | 是 | 是 | 按拖动起点与起始宽度计算 |
| Tab 单击/双击 | 是 | 是 | 直接测试覆盖 |
| 终端拖选复制 | 是 | 是 | 仅系统剪贴板；无 OSC52；未连接时不建立选区 |
| 终端右键粘贴 | 是 | 是 | 仅 Connected 粘贴；未连接提示 `Not connected` |
| 终端滚轮本地历史 | 是 | 是 | 普通/备用屏 overlay 逻辑在 emulator |
| SFTP 面板单击/双击 | 是 | 是 | Rust 额外能力 |
| SFTP 右键命令行粘贴 | 是 | 是 | 命令模式下整个 SFTP tab（面板/路径行/命令行）均可右键粘贴 |
| SFTP 列表滚轮 | 是 | 是 | 滚轮滚动视口不改变选中项；resize/选择变化保持选中可见 |
| 远端鼠标协议转发 | 否 | — | 已知不移植（原版 forwardMouse） |
| 帮助/README 鼠标说明 | 是 | — | 由 MANUAL_ENTRIES 生成并测试同步 |

---

## 10. 代码索引

| 文件 | 鼠标相关部分 |
|---|---|
| `src/main.rs` | `EnableMouseCapture`/`DisableMouseCapture`、`TerminalGuard`、panic hook、输入线程、初始 `on_resize` |
| `src/app.rs` | `AppEvent::Terminal`、`ClickTarget`、鼠标状态字段、`handle_mouse`、`handle_form_mouse`、`handle_left_down/drag/up`、`handle_right_down`、`handle_toolbar_action`、`activate_tab`、`close_tab`、`handle_paste`、`paste_from_clipboard`、`paste_to_active_terminal`、`render` 命中区域 |
| `src/ui/toolbar.rs` | 工具栏按钮与 `ToolbarHit` 矩形 |
| `src/ui/sidebar.rs` | 侧边栏选中/滚动绘制 |
| `src/ui/divider.rs` | 分隔线绘制与宽度 clamp |
| `src/ui/tab_bar.rs` | tab 标题与命中矩形 |
| `src/ui/terminal_panel.rs` | 终端面板内区域与光标/状态绘制 |
| `src/ui/connection_form.rs` | `FormHitAreas`、`focus_field_mouse`、眼睛/按钮/字段绘制 |
| `src/ui/confirm_dialog.rs` | `ConfirmHitAreas` 与按钮绘制 |
| `src/ui/help_popup.rs` | 帮助弹窗几何、拖动 `drag_to`、滚动 clamp |
| `src/ui/sftp_view.rs` | SFTP 左右列表内部矩形、选中高亮、命令行绘制 |
| `src/terminal/render.rs` | 终端选区高亮绘制 |
| `src/terminal/emulator.rs` | `scroll_up/down`、备用屏 overlay、`selection_text` |
| `src/app/clipboard.rs` | `ClipboardOps`、`SystemClipboard`、剪贴板结果状态、复制/粘贴规范化 |
| `src/keymap/bindings.rs` | `MANUAL_ENTRIES` 中的 `Group::Mouse` 文档条目 |
| `tests/app_key_routing_test.rs` | 鼠标入口/状态机测试（经 `AppEvent::Terminal(Event::Mouse)` 进入） |
| `tests/ui_render_test.rs` | 命中矩形/渲染测试 |
| `tests/terminal_test.rs` | 选区文本测试 |
| `tests/clipboard_test.rs` | 剪贴板读/写/结果状态测试 |
| `tests/keymap_test.rs` / `tests/readme_sync_test.rs` | 鼠标文档条目与 README 同步测试 |
| `tests/common/mod.rs` | `FakeClipboard` 等测试替身 |

> 配套阅读：`docs/mouse-audit.md`（原始审计记录、P0 与 P1/P2 修复记录）。
