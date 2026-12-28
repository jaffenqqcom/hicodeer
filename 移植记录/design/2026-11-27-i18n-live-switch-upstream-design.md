# i18n 界面语言热切换（作为上游通用改动）

- 日期：2026-11-27
- 状态：设计待确认（未开始编码）
- 范围：`crates/localization` 运行时模型 + 设置变更触发点 + 设置页文案
- 性质：**上游通用改动**，不加 `#[cfg(target_env = "ohos")]` 门控（理由见第 2 节）
- 前置文档：`移植记录/design/i18n/17-locale-switch-and-live-reload.md`（2026-09-29，当时决定"只做重启生效"）、`17a-live-switch-design-full.md`

## 1. 结论摘要

- 当前"改语言必须重启"由两层一次性缓存造成，缺一不可：语言表是 `OnceLock`（启动定终身），`localized_str!` 宏为每个调用点各生成一个 `OnceLock<&'static str>`（首次求值后永久固化）。
- 方案：**表改成按语言懒加载、加载后常驻，当前语言用 `AtomicUsize` 索引；宏去掉静态缓存**。调用点零改动，返回值仍是 `&'static str`，不需要锁，也不需要 `Box::leak`。
- 触发点放在设置变更观察者（`crates/zed` 应用层），不放在 `locale_picker` 的点击回调里，也不放在 `crates/settings`。理由：`settings_store.rs:400` 的 watcher 已经会对每次设置文件变化调 `cx.refresh_windows()`，观察者只需负责切表，顺序天然正确；同时手改 `settings.json` 也能生效。
- 已确认无法覆盖、需要重建的部分：构造期就把译文存进字段的 UI（首个已知实例是设置页的 `SettingItem.title/description: &'static str`）。这类靠重绘覆盖不到，第一版接受"重开设置页后才刷新"。

## 2. 决策与边界

### 2.1 为什么作为上游通用改动

- 这份改动只改变"什么时候把 key 解析成字符串"，不改变任何 locale 的解析优先级、词典格式、fallback 规则。
- 不调 `set_locale` 时，初始语言与现状完全一致；唯一变化是每次 render 多一次查表（见第 10 节风险 2）。
- 结构性改动集中在 `Registry` 内部，无法用 `cfg` 只让 OHOS 生效而不把同一个结构写两遍；写两遍会让最终架构变复杂，违反"以最终架构简单度为第一判据"。
- 桌面端同样受益：语言在设置里改完立即生效，是上游产品价值，不是 OHOS 特例。

### 2.2 非目标

- 系统语言在应用运行中变化后自动跟随：`LANGUAGE` 是启动时写入的（`crates/gpui_ohos/depend/launch-zed/src/launch_app.rs:43`、`:111`），本次不做 ArkTS 配置变更上报。
- 时间格式跟随 `ui_locale`：`crates/time_format/src/time_format.rs:573` 有自己的 `OnceLock`，且读 `sys_locale` 而非 `ui_locale`，本次不动。
- OHOS 应用菜单重建：应用层当前没有调用 `cx.set_menus`，`OhosPlatform.menus` 实际为空（`crates/gpui_ohos/src/ohos/platform.rs:818` 只写不读），没有菜单需要重建。
- 已构造 UI 中的存量字符串：见第 9 节。

### 2.3 与第 17 章的关系

17 章（2026-09-29）的结论是"本阶段只做重启生效，实时切换记录在案不实施"。本设计**推翻该阶段性结论**，启用当时记录的方向；但**不采用 17a 的 `Box::leak` 实现**（理由见第 8 节）。17 章的现状描述仍然有效，实现细节以本文为准。

## 3. 现状关键事实（2026-11-27 本轮核查）

- 语言表：`static REGISTRY: OnceLock<Registry>`（`crates/localization/src/localization.rs:103`），`initialize` 用 `get_or_init` 只建一次（`localization.rs:269`）。
- `Registry` 只持有一张表：`messages: HashMap<Box<str>, Box<str>>`、`formats: HashMap<...>`（`localization.rs:95-101`）。
- 宏为每个调用点生成静态缓存（`localization.rs:591-598`）；全仓 **3030 处调用、231 个文件**（不含 localization 自身）。
- 初始化只在启动时调用一次：`crates/zed/src/main.rs:533`。
- 设置页明确要求重启：描述文案 `crates/settings_ui/src/components/locale_picker.rs:16`，重启用按钮 `:131` → `workspace::reload`（`crates/workspace/src/workspace.rs:11819`）→ `cx.restart()`（`workspace.rs:11857`）。
- 设置文件变化后自带全局重绘：`crates/settings/src/settings_store.rs:400` 在 watcher 循环里调 `cx.refresh_windows()`。
- 上游已有"比对设置旧值再响应"的范式：`crates/zed/src/zed.rs:2005` 的 `cx.observe_global::<SettingsStore>`（keymap / vim / disable_ai）。
- 当前词典只有两种语言：`en-US`（无 bundle，源语言）与 `zh-CN`（`assets/locales/zh-CN.json`，7656 条消息，761 KB）。
- `resolved_locale()` 的外部使用点只有两处：`locale_picker.rs:111`（重启判定，本次删除）与 `crates/zed/src/zed/ui_locale.rs:71`（debug 期未翻译文本观测）。
- 设置页条目把译文存进结构体：`crates/settings_ui/src/settings_ui.rs:1620-1621`（`title: &'static str`、`description: &'static str`）。

## 4. 为什么必须同时改表与宏

只改表：宏在第一次 render 时已经把译文取走，之后永远返回那个指针，切表无效。
只改宏：每次查表都命中同一张被冻结的表，仍然只会是启动语言。
结论：两者是"缓存的两级"，必须一起拆。

## 5. 运行时模型

### 5.1 数据结构

```rust
// One language's parsed bundle. Parsed on first use, kept for the process lifetime,
// so every &'static str handed out stays valid.
struct Translations {
    messages: OnceLock<HashMap<Box<str>, Box<str>>>,
    formats: OnceLock<HashMap<Box<str>, Box<[FormatSegment]>>>,
}

struct Registry {
    outcome: InitOutcome,                    // startup snapshot, for logs and the first resolution
    locales: Box<[LocaleMetadata]>,
    translations: Box<[Translations]>,       // same order as locales; en-US stays empty
    source_formats: HashMap<Box<str>, Box<[FormatSegment]>>,
    current: AtomicUsize,                    // index into locales/translations
}
```

- `REGISTRY` 仍是 `OnceLock<Registry>`。`OnceLock` 冻结的是结构，内部的 `AtomicUsize` 与 `OnceLock` 字段照常可变，因此**不需要 RwLock、不需要替换整个 Registry、不存在旧表被释放后悬垂的问题**。这是本方案与 17a 的关键差异。
- `Translations` 必须 `Sync`，与 `Registry` 同在被 `OnceLock` 包裹；`OnceLock` 与 `HashMap` 均满足。
- 英文（源语言）不需要表：查不到就返回 `source` 本身，与现状 `Registry::english` 的语义一致。

### 5.2 表懒加载

```rust
impl Translations {
    fn messages(&self, locale: &str) -> &HashMap<Box<str>, Box<str>> {
        self.messages.get_or_init(|| load_bundle(locale).messages)
    }
}
```

`load_bundle` 复用现有 `embedded_text` + `serde_json::from_str::<LocaleBundle>`，并保留现有三条校验（`schema_version`、`locale` 与 index 对应、`catalog_sha256` 一致）。校验失败时该语言退回空表（等价英文），并记 `log::error!`；**不 panic、不影响当前已生效语言**。

### 5.3 set_locale

```rust
pub fn set_locale(user_preference: &str) -> Option<LocaleResolution>
```

流程：

1. 取 `REGISTRY.get()?`；未初始化返回 `None`（启动早期不该调）。
2. 用现有私有 `resolve_locale(user_preference, None, &system_locales, &registry.locales)` 解析，`system_locales` 在初始化时已存在 `outcome.system_locale`，复用即可。
3. 找不到该 id 对应的 index 时返回 `None`，**不改动当前语言**。
4. 写入 `current.store(index, Ordering::Relaxed)`。
5. `log::info!` 记录 old → new、source、fallback。
6. 返回解析结果，供调用方回显。

`Relaxed` 足够：切换只在 UI 线程发生，`refresh_windows` 之后的读取都与写入有 happens-before 关系。

### 5.4 宏

```rust
#[macro_export]
macro_rules! localized_str {
    ($source:literal) => {{
        if $crate::is_initialized() {
            $crate::translate_static($source)
        } else {
            $source
        }
    }};
}
```

- 删除 `static VALUE` 两行，其余不变。
- 保留 `is_initialized()` 分支：初始化之前返回源串，避免在启动早期拿到空表结果。
- 副作用（正面）：旧实现里"在 `initialize` 之前求值过的调用点会被永久固化为英文"的坑自动消失。

### 5.5 resolved_locale 语义

- `resolved_locale()` 改为读 `locales[current].id`，返回**当前生效语言**。
- `outcome` 保留为启动快照：`source` / `fallback_reason` / `persist_legacy_locale` 仍是启动语义。日志与 `preview_resolution` 不受影响。
- `preview_resolution(preference)` 语义不变（"如果选这个会解析成什么"）。

### 5.6 查找路径

- `translate_static`：`current` 为英文索引时直接返回 `source`（不进 HashMap）；否则查 `translations[current].messages()`，未命中返回 `source`。
- `lookup`：同路径，未命中返回 `None`（保持 `ui_locale.rs:71` 的判定语义）。
- `format_message`：先查当前语言的 `formats`，再查 `source_formats`，语义与现状一致。

## 6. 触发点

### 6.1 位置

在 `crates/zed/src/zed.rs` 的 `watch_settings_files` 之后新增观察者（与 `handle_keymap_file_changes` 并列，`zed.rs:2005` 是范式）：

```rust
cx.observe_global::<SettingsStore>(move |cx| {
    let next = current_ui_locale(cx);
    if next != previous {
        previous = next;
        localization::set_locale(&requested);
    }
})
.detach();
```

- `requested` 取 `SettingsStore::global(cx).raw_user_settings().content.ui_locale`，缺省为 `"system"` —— 与 `initialize_localization` 的读法一致（`ui_locale.rs:9-12`）。
- 不需要在观察者里调 `refresh_windows`：`settings_store.rs:400` 的 watcher 会在本轮设置加载结束后统一刷新，且观察者先于刷新触发。
- 不在 `locale_picker` 的 `on_click` 里做：那条路径只覆盖"从下拉框点选"，手改 `settings.json`、或将来别的入口改这项设置都不生效。观察者是唯一事实来源。

### 6.2 为什么不用 `crates/settings` 内部挂点

`crates/settings` 是底层 crate，不依赖 `localization`，加依赖会把两个底层 crate 粘在一起，并被所有上层 crate 继承。应用层观察者是上游既定做法（keymap 就是这么做的），依赖方向也正确。

### 6.3 设置页文案

`locale_picker.rs`：
- 描述改成"切换后立即生效"。
- 删除 `restart_required` 计算（`:111`）与 Restart 按钮（`:121-133`）。

## 7. 文件改动清单

### A. `crates/localization/src/localization.rs`（主体，约 120 行）

- `Registry`：`messages`/`formats` → `translations: Box<[Translations]>`，新增 `current: AtomicUsize`。
- `from_index` / `english`：不再解析单个 bundle，构造与 `locales` 同长的 `Translations` 数组；初始 `current` 取 `resolution.resolved_locale` 的 index。
- `translate_static` / `lookup` / `format_message`：走 `current`。
- `resolved_locale`：读 `current`。
- 新增 `set_locale`，以及内部 `load_bundle(locale_id) -> Option<LocaleBundle>`（复用 `embedded_text` 与三条校验）。
- 单测：现有 `localization.rs:753-759` 依赖"宏首答即固化"，需改写为"切换后重答"；新增英文回退、未初始化、切到未知语言不改当前值三项。

### B. `crates/localization/src/localization.rs` 宏（4 行）

- 删除 `static VALUE` 与 `get_or_init`，直接调用 `translate_static`。

### C. `crates/zed/src/zed.rs`（约 25 行）

- 新增 `observe_ui_locale(cx: &mut App)`，在 `watch_settings_files` 之后调用（`main.rs:532` 与 `main.rs:533` 之间）。
- 注意与 `initialize_localization` 的顺序：首次 `watch_settings_files` 会同步触发一次 `settings_changed`，此时 `REGISTRY` 可能尚未初始化；`set_locale` 必须先判 `is_initialized()` 再动作，或在 `initialize_localization` 之后再注册观察者。设计取**后者**：注册点放在 `initialize_localization`（`main.rs:533`）之后。

### D. `crates/settings_ui/src/components/locale_picker.rs`（约 15 行）

- 删除重启提示与按钮，改文案。

### E. 不改动

- `crates/time_format`、`crates/settings`、`crates/gpui`、`crates/gpui_ohos`。
- `assets/locales/*.json` 与 `index.json` 格式。
- `initialize` 的解析优先级与 `InitRequest` 形状。

## 8. 不采用 17a 的 `Box::leak` 方案

17a 的思路是"重建一份 Registry 再 `Box::leak` 换掉旧指针"。问题：

- 每次切换永久泄漏一份表（源语言包 0.75–1.16 MB/份），切几次涨几 MB，且没有任何上限。
- 需要 `RwLock` 或原子指针替换，读路径多一层同步。
- 需要保证 `&'static str` 的旧指针不被解引用到已释放内存，正确性完全依赖"只 leak 不 free"这一纪律。

本设计用"所有表懒加载后常驻 + 原子索引"，得到同样的 `&'static str` 语义，但没有泄漏、没有锁、没有替换动作，最终架构更简单。

## 9. 已知不覆盖

- **构造期定型的 UI**：`localized_str!` 返回 `&'static str`，凡是在构造时把它存进字段的地方（首个已知实例：`SettingItem.title/description`，`settings_ui.rs:1620-1621`），重绘不会重算。第一版接受"设置页需重开一次"；其余此类点靠实测清点，不预先改动。
- **JSON schema 里的文案**：若 `json_schema_store` 在启动时把译文写进 schema，同样属构造期定型，归入上一类。
- **终端子进程**：`LANGUAGE` 环境变量是启动时给整棵进程树设的，已启动的 shell 不会变；新启动的子进程仍继承旧值。

## 10. 风险

1. **内存**：切过的语言各常驻一张表。当前 zh-CN 约 7656 条，估 1–2 MB。判据：切换前后读 `/proc/self/status` 的 `VmRSS`（本机即设备可直接读）。
2. **render 开销**：3030 处调用从"读原子指针"变成"读原子索引 + 一次 HashMap 查"。英文路径可优化为直接返回 `source`（不进表），实际增量主要落在中文等有表的语言。判据：切换后连续滚动大文件与打开命令面板，观察帧时间与输入延迟；如明显回退，再考虑给英文路径走快分支。
3. **一致性窗口**：切换发生在设置加载完成的回调里，重绘在之后；两者之间不会渲染，因此不存在"半新半旧"的帧。但已构造且未重建的视图会保留旧文案直到重建。
4. **测试依赖**：现有单测假设宏首答固化，必须同步改，否则会给出错误的安全感。
5. **`current` 与 `outcome` 不一致**：日志里若同时打印两者，需明确一个是"当前"一个是"启动快照"，避免误读。

## 11. 验证

单测：

- `cargo test -p localization`：切换后 `translate_static` 返回新语言；切回英文返回源串；未初始化时 `localized_str!` 返回源串；`set_locale` 传未知语言不改当前值；`format_message` 跟随当前语言。
- `cargo test -p settings_ui`（若有相关测试）与 `cargo test -p zed` 的 keymap/菜单测试不得回退。

设备：

- `./script/bundle-ohos` + `./install-local.sh`。
- 设置 → 显示语言：中文 → English → 中文，每次观察侧边栏、标签页标题、面板按钮、命令面板是否立即变化。
- 切回英文确认可逆；关闭重开设置页确认标题也更新。
- 抓 hilog 确认 `localization set_locale` 日志与 `refresh_windows` 次数正常，无 error。

## 12. 回退

改动集中在 `crates/localization` 一个 crate + 两个应用层文件，回退只需撤销这三处提交；词典与设置文件格式未变，不存在数据迁移。

## 13. 待确认

1. 是否接受"设置页自身标题需重开一次"这一瑕疵。
2. `translations` 数组是否要与 `locales` 同长（简单）还是只给有 bundle 的语言建（省一点内存、多一层映射）。
3. 英文快分支是否第一版就做（第 10 节风险 2）。
4. 观察者注册点放在 `initialize_localization` 之后，还是在 `initialize_localization` 内部末尾直接注册（后者少一处调用点，但把"启动顺序"耦合进 localization 封装）。
