# 切换工程时 Agent Panel 与 Agents TUI 全程存活，并让工程跟随选中行

## 概述

需求有两条：切换工程时 Agent Panel 和 Agents TUI 不能被重建、不能闪烁；在 panel 里选一个 agent 或 terminal 行，如果与当前行跨了工程，编辑器要切到那一行所在的工程。

实现过程中暴露出六个相互牵连的缺陷，共同根因是「Agent 控制台的所有权绑在 workspace 上」：panel 与 TUI 都是旧 workspace 的一部分，`detach_workspace` 一执行就一起销毁。修复分三层：把所有权挪到进程级、把布局恢复的时序理顺、把目录信息补进快照。下文按问题分述。

---

## 一、切换工程时 Agent Panel 与 Agents TUI 被拆掉重建

### 表现

- Agent Panel 空白一个刷新周期，数据才回来。
- Agents TUI 的 tab 从 tab 栏消失，随后以新进程重新出现；偶发一次不再回来。

### 原因

`AgentPanel::load` 每次为新 workspace 新建实例，新实例的列表要等下一轮 `client::fetch`。TUI 则是 pane 里的一个 tab，`Pane::items` 是 Pane 自己的状态，Pane 跟着 workspace 一起销毁；`TerminalView` 没有析构钩子、`Project` 也没有 `Drop`，视图一旦没人持有，pty 也就结束了。

### 方案

**panel 走进程级单例。** 新增 `crates/agent_panel/src/agent_console.rs`：一个 `gpui::Global`，只存 `WeakEntity<AgentPanel>`。`load` 先尝试 `upgrade`，成功就 `attach_to_workspace` 换宿主并置 `needs_sync`，返回同一个实体；失败才新建。持弱引用即可，因为新 workspace 的 dock 在 `load` 阶段就会接管。

**TUI 走强引用索引。** `crates/terminal_view/src/terminal_view.rs:295` 的 `AGENT_TERMINAL_VIEW: Mutex<Option<Entity<TerminalView>>>`，写入点是 `set_pinned_title`，读取点是 `deserialize` 与 `sync_agent_terminal`。这里必须强引用：旧 workspace 已放掉、新 workspace 还没接管的窗口期没有任何 pane 持有视图，弱引用会让 pty 直接死掉（就是「TUI 被关闭且不再开启」那个现象）。销毁只有一条路——`close_agent_terminals` 先 `clear_pinned_title`，再 `forget_live_agent_terminal`。

**接管不经过关闭。** `attach_to_workspace`（`terminal_view.rs:1424`）换掉 `workspace`/`project`/`workspace_id` 三个弱句柄后 `set_terminal` 重建订阅；入 pane 用 `add_item_inner` 而不是 `add_item`——后者写死 `activate = true`，会把后台 tab 抢到前台，看起来就像关掉又打开。

---

## 二、切工程后 TUI 内容整屏重绘一次

### 表现

tab 已经留在 tab 栏，但内容从第一屏重画一遍再跳回末尾。只有 TUI 一个 tab 时不出现，工程里开着文件 tab 时必现。日志给出尺寸序列 `118x35 -> 89x35 -> 118x35`。

### 原因

收养发生在布局稳定之前，两次不真实的尺寸被转给了 pty，`hicodeerd agent-tui` 按新宽度重排整屏。中间那个 89 列来自「pane 先按默认 dock 宽度布局、dock 恢复后再回到保存宽度」；另一个来源是收养后第一帧的 0 尺寸被 `normalize_terminal_bounds` 钳成 1 格，发出 1x1 的 SIGWINCH。

### 方案

三层一起，缺一层都不够：

1. 先恢复布局再收养：`crates/zed/src/zed.rs` 把 `attach_agent_terminal_after_restore` 放到 `finish_dock_restoration` 之后。
2. 零尺寸不落到 pty：`crates/terminal/src/terminal.rs:2207` 在 `normalize_terminal_bounds` 之前直接返回零行或零列的 bounds（OHOS 门控）。
3. 收养后 300ms 内不转发尺寸：`resize_is_deferred`（`terminal_view.rs:1443`）配合 `crates/terminal_view/src/terminal_element.rs:1433` 跳过 `set_size`。这是兜底，万一上游调整了恢复顺序仍然挡得住。

---

## 三、切工程时 Project Panel 闪现后消失

### 表现

Project Panel 事前是关闭的，切换瞬间出现一帧又收回。只在该工程有文件 tab 时出现。

### 原因

两个缺陷叠加。其一，布局写入是 debounce 的，`detach_workspace` 会连同实体取消这个 task，旧 workspace 的「Project Panel 关闭」从未落库，日志里是 `saved_visible=None`。其二，`Dock::add_panel` 依据 `starts_open` 先打开一帧，保存状态在 `load_workspace` 末尾才应用，下一帧又把它关掉。

### 方案

- `save_layout_now`（`crates/workspace/src/workspace.rs:7728`）不走 debounce 直接序列化，`multi_workspace.rs:1319` 在 `detach_workspace` 之前调用（OHOS 门控）。
- `load_workspace` 把三个 dock 的 `restore_serialized_state` 从末尾移到 `add_panel` 之前（`workspace.rs:7943` 附近，OHOS 门控），让 `pending()` 在 `add_panel` 时已有值。
- `Dock::add_panel` 在 `replay_pending_serialized_state` 之前取 `saved_closed`，`starts_open` 分支增加 `!saved_closed`（`dock.rs:861`、`:871`，OHOS 门控）。必须在 replay 之前取，replay 可能丢弃 pending 状态。

---

## 四、启动后 TUI 要十几秒才出现

### 表现

冷启动后只有 panel 没有 TUI，约 15 秒后才出现；稳态切工程不受影响。

### 原因

`deployed_agent_token` 在发起部署前就写入，而「部署是否成功」是靠 `DEPLOY_SETTLE_TIMEOUT`（15 秒）窗口推定的。启动时第一次部署常失败——pane 还在恢复会话，会替换 active pane 的 tab，刚加进去的终端随之被丢弃——失败后 token 没回滚，接下来 15 秒全被判为「还在安顿」。

### 方案

把部署的 `Task` await 起来，失败回滚（`crates/agent_panel/src/agent_panel.rs:1158` 附近）：清空 `deployed_agent_token` 并置 `needs_sync`，下一轮刷新走 2 秒的 `DEPLOY_RETRY_INTERVAL`。窗口本身保留，它防的是同一 token 下并发加出两个 tab。

---

## 五、点行时编辑器工程不跟随

### 表现

点另一个工程的行，panel 高亮与 TUI 都切了，但编辑器还在原工程。

### 原因

panel 手里没有「这一行属于哪个目录」。最初用 `workspace.list` 的 `worktree.checkout_path`，但 herdr 只在恢复的 worktree 会话上写这个字段（`herdr/src/app/actions.rs:2368` 附近），常规会话恒为空，跟随逻辑每次提前返回。

### 方案

- `snapshot.rs` 给 `Space` 加 `root`、给 `Agent` 加 `cwd`（取 `agent.list` 的 `cwd`，回退 `foreground_cwd`）；`space_root_for_pane` / `space_root_for_tab` 按行反查。
- `switch_project_to`（`agent_panel.rs:1275`）先从行目录上溯到最近的 `.git`，目标已在打开列表里就不切，否则走 `open_workspace_for_paths(OpenMode::Activate, ...)`，与菜单切工程同一条路径。
- `reveal_terminal_on_attach` 只在点了行时置 true；`switch_project_to` 的三条提前返回路径与 `attach_agent_terminal_after_restore` 都会复位，否则下一次普通切工程会把 TUI 拽到前台。

`pane.list` 能给 terminal 行也补上目录，但它是重调用：加进 `fetch` 后整个刷新会等它的读超时，把 `wanted` 和 TUI 一起推迟十几秒，所以没有引入；terminal 行靠 `space.root` 兜底。

---

## 六、检视发现：非 OHOS 平台的 dock 恢复被误删

### 原因

把 dock 恢复从 `load_workspace` 末尾挪到开头时，末尾那段被整段删除。那段原本没有平台门控，是 macOS / Linux / Windows 唯一的恢复点。本机 `target_env = "ohos"`，编译和运行都暴露不出来。

### 方案

在 `workspace.rs:8013` 起把原段加回原位置，用 `#[cfg(not(target_env = "ohos"))]` 包住。OHOS 已在函数开头恢复过，再执行一次会把同一份状态应用两遍，因此必须跳过而不是简单保留两处。

---

## 修改文件

| 文件 | 改了什么 |
| --- | --- |
| `crates/agent_panel/src/agent_console.rs` | 新增：进程级 panel 注册表（弱引用） |
| `crates/agent_panel/src/agent_panel.rs` | panel 复用与接管、TUI 补回、工程跟随、部署失败回滚 |
| `crates/agent_panel/src/snapshot.rs` | `Space.root`、`Agent.cwd` |
| `crates/terminal_view/src/terminal_view.rs` | TUI 强引用索引、`attach_to_workspace`、保存布局收养、尺寸抑制 |
| `crates/terminal_view/src/terminal_element.rs` | 收养后跳过尺寸同步 |
| `crates/terminal/src/terminal.rs` | `set_size` 忽略零尺寸 |
| `crates/workspace/src/workspace.rs` | `save_layout_now`、dock 恢复提前、非 OHOS 恢复入口 |
| `crates/workspace/src/dock.rs` | `saved_closed` 压过 `starts_open` |
| `crates/workspace/src/multi_workspace.rs` | detach 前立即持久化布局 |
| `crates/zed/src/zed.rs` | panel 实体回传、收养挪到 dock 恢复之后 |

## 验证

- `./script/bundle-ohos`：`=== HAP BUILD SUCCESSFUL ===`，`EXIT=0`。
- `./install-local.sh`：安装成功、启动成功；`ps -ef` 中只有一条 `hicodeerd agent-tui --socket .../agent.sock`，多次切换后 pid 不变。
- 启动日志无 panic；只剩一条 `agent terminal is not live yet; the panel will deploy it`，是冷启动没有可收养视图时上游对跳过项的 error 级记录，`cleanup` 会在同一趟删掉该残留记录。
- 设备侧（用户实测确认）：TUI 的 tab 全程留在 tab 栏、内容不重绘、Project Panel 不闪、启动后 TUI 立即出现、点行时工程跟随。
- **未验证**：非 OHOS 平台的 dock 恢复（本机无桌面构建环境，只确认代码与删除前逐字一致且仅在 `not(target_env = "ohos")` 下编译）；daemon 被替换（token 变化）时切工程的表现；Project Panel 事前打开状态下的切换观感。