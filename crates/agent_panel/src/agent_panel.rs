//! Agent panel: the GPUI front end for the agent server hosted by hicodeerd.
//!
//! The server's own sidebar is hidden (see its `ui.sidebar_start_collapsed`), so
//! this panel is where the user sees and drives spaces and agents. Its data is
//! the server's, read over the daemon's control bridge: each space is drawn
//! with its agents nested one level underneath, in the server's order, carrying
//! the server's own status for each agent.

pub mod agent_display;
#[cfg(target_env = "ohos")]
mod agent_console;
mod client;
pub(crate) mod controller;
pub mod herdr_settings;
#[cfg(target_env = "ohos")]
mod im_link;
#[cfg(target_env = "ohos")]
mod im_notify;
mod session_service;
mod snapshot;
#[cfg(target_env = "ohos")]
mod talk_to_agent_modal;

use std::sync::Arc;
use std::time::{Duration, Instant};

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

#[cfg(target_env = "ohos")]
use audio::{Audio, Sound};
use editor::{Editor, actions::SelectAll};
use fs::Fs;
#[cfg(target_env = "ohos")]
use gpui::ActivityGuard;
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, ClipboardItem, Context, ElementId, Entity,
    EventEmitter, FocusHandle, Focusable, FontWeight, MouseButton, MouseDownEvent, Pixels, Render,
    ScrollHandle,
    SharedString, Subscription, Task, TaskExt, WeakEntity, Window, actions, div, prelude::*, px,
    transparent_black,
};
use menu;
#[cfg(target_env = "ohos")]
use notifications::status_toast::StatusToast;
use settings::{IntoGpui, RegisterSetting, Settings, SettingsStore, update_settings_file};
use terminal_view::TerminalView;
use theme::ActiveTheme as _;
use ui::{
    Color, Icon, IconName, IconSize, Label, LabelCommon, LabelSize, ScrollAxes, Scrollbars, Switch,
    ToggleState, Tooltip, WithScrollbar, prelude::*,
};
#[cfg(target_env = "ohos")]
use workspace::MultiWorkspace;
use workspace::{
    OpenMode, SaveIntent, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

use crate::client::ClientError;
use crate::controller::AgentController as _;
use crate::session_service::{HistoryView, SessionKey, SessionService};
use crate::snapshot::{Agent, AgentStatus, Snapshot, Space, SpaceEntry, TerminalEntry};

/// Cadence of the refresh loop. The API path used here has no push channel for
/// agent status, so the tree is re-read at this interval: fast enough that a
/// status change reads as live, slow enough to be two idle requests.
const REFRESH_INTERVAL: Duration = Duration::from_millis(1000);
/// Refresh failures in a row before the panel treats the server as gone.
///
/// A single failed poll is not a disconnection: the server answers some
/// requests from disk (the session scan), so one of them can outlast this
/// client's read timeout while the server is perfectly alive. Acting on the
/// first failure replaced the whole tree with the disconnected message and
/// closed the Agent terminal for a moment, so only a run of failures counts.
const REFRESH_FAILURES_BEFORE_DISCONNECT: usize = 3;
/// Minimum gap between two attempts to add the Agent terminal. Deploying is
/// asynchronous, so without this a refresh that lands mid-deploy would start a
/// second terminal while the first is still being placed.
const DEPLOY_RETRY_INTERVAL: Duration = Duration::from_secs(2);
/// How long a started deploy may take to show up as a terminal before another
/// one is attempted. Adding the terminal goes through the project's terminal
/// task, which spawns the client process; on a slow device that can outlast the
/// retry interval, and retrying then would place a second tab next to one that
/// is still coming up.
const DEPLOY_SETTLE_TIMEOUT: Duration = Duration::from_secs(15);
/// How often the panel re-reads the server's launch state while a resumed
/// session is starting. The server reports `launch_pending` / `interactive_ready`
/// itself; this is only the poll cadence, not a deadline.
const START_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// A hard cap on watching one launch, so a server that stops answering cannot
/// leave an observer running forever. The server's own start deadline is thirty
/// seconds, so anything still unresolved here is a broken endpoint, not a slow
/// agent.
const START_WATCH_LIMIT: Duration = Duration::from_secs(90);
/// How long a click may claim a row's highlight before the server's own state
/// has to confirm it. A refresh plus one slow request has to fit inside this,
/// so a dropped request does not leave the wrong row highlighted forever.
const PENDING_FOCUS_TIMEOUT: Duration = Duration::from_secs(5);
/// Indentation of an agent row under its space label.
const AGENT_INDENT: Pixels = px(16.0);
/// Width of the icon slot every row starts with, so status markers, header
/// icons, and labels all share one left edge.
const STATUS_SLOT_SIZE: Pixels = px(16.0);
/// Left and right padding of a row, matching the thread sidebar's entries.
const ROW_SIDE_PADDING: Pixels = px(6.0);
/// Name of the daemon the agent server runs in. It is a public HNP, so it is on
/// `PATH` in a normal terminal.
const AGENT_DAEMON_PROGRAM: &str = "hicodeerd";
/// Size of a space's label: one step above the header entries, which stay
/// small, so a space reads as the heading of its block.
const SPACE_LABEL_SIZE: LabelSize = LabelSize::Default;
/// Width used when neither the user's settings nor the packaged defaults give
/// the panel one. The OHOS defaults set the same value. It is one full-width
/// (CJK) character wider than upstream's 224px, so a Chinese label plus its
/// row padding does not get truncated.
const DEFAULT_PANEL_WIDTH: Pixels = px(238.0);
/// First line written to the clipboard ahead of the skill file, so the pasted
/// text reads as an instruction to the agent rather than a bare file. This is
/// a fixed protocol line, not user-facing copy, so it is not localized.
const ADD_SKILL_CLIPBOARD_HEADER: &str = "Add the skill as global skill of agent:";
/// The hicodeer skill definition, embedded at build time so the clipboard
/// copy always matches the herdr tree this build ships with.
const HICODEER_SKILL_MD: &str = include_str!("../../../herdr/skills/herdr/SKILL.md");
/// Space reserved on the right of the scrolling content for the panel's own
/// scrollbar. The scrollbar is drawn over the content, so without this gutter
/// it would sit on top of the trailing buttons of a row.
const SCROLLBAR_GUTTER: Pixels = px(9.);
/// The single spacing value for the action buttons at the right edge of every
/// row. Spaces, agents, empty-terminal tabs, history rows and archived rows all
/// use these two values, so the icons keep the same gap and line up on the same
/// right edge across the whole Agent panel.
const ROW_ACTION_GAP: Pixels = px(2.);
const ROW_ACTION_SIDE_PADDING: Pixels = px(4.);
/// Gap between the footer row and the history tree: one default label line.
const HISTORY_TOP_GAP: Pixels = px(20.0);
/// Indent of a history session row: its icon slot starts where a space row's
/// label starts, one icon slot (16px) and one gap (6px) in from the row start.
const HISTORY_ROW_INDENT: Pixels = px(22.0);
/// Key written once the user finishes setup. While it is absent the panel stays
/// closed. Spelled out here because this crate cannot depend on the onboarding
/// crate, which depends on this one.
const ONBOARDING_FIRST_OPEN_KEY: &str = "first_open";

// Until the first-run onboarding flow is completed the panel does not open
// itself, so the setup page owns the whole window. The status bar entry stays
// available, and the flag is read on demand rather than cached, so finishing
// onboarding in the same session takes effect immediately.
//
// The flag lives in the workspace database, which is where the onboarding flow
// writes it. Reading it from the global database would never find it, leaving
// the panel hidden forever.
fn hidden_until_onboarding(cx: &App) -> bool {
    !matches!(
        db::kvp::KeyValueStore::global(cx).read_kvp(ONBOARDING_FIRST_OPEN_KEY),
        Ok(Some(_))
    )
}

actions!(
    agent_panel,
    [
        /// Toggles the Agent panel.
        Toggle,
        /// Focuses the Agent panel.
        ToggleFocus,
        /// Creates a new space and focuses it.
        NewSpace,
    ]
);

/// A row that was just clicked, claimed as focused before the server has
/// confirmed it. The panel reads this instead of waiting a whole refresh for
/// the highlight to move, which is what made the click feel lagged.
struct PendingFocus {
    /// Public pane id of the agent row.
    target: String,
    at: Instant,
}

/// A row whose label is being edited in place. Spaces and empty-terminal tabs
/// share the one in-place editor, but write back through different API calls.
enum RenameTarget {
    Space { workspace_id: String },
    Tab { tab_id: String },
}

/// What the panel shows while it has no tree to draw.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unavailable {
    WaitingForServer,
    ServerUnavailable,
}

/// Where the panel docks, whether its status bar button shows, and how wide it
/// opens. Written by the layout presets in the title bar as well as by dragging
/// the panel to another dock.
#[derive(Debug, Clone, PartialEq, RegisterSetting)]
pub struct AgentPanelSettings {
    pub button: bool,
    pub dock: DockPosition,
    pub default_width: Pixels,
    pub starts_open: bool,
    /// Whether agent integrations are installed as soon as the endpoint can
    /// answer for them. Written by the settings page.
    pub auto_install_integrations: bool,
    /// Whether the history view lists sessions scanned from the agents this
    /// build reads. Written by the settings page; the scan itself is skipped
    /// while this is off, so the daemon is not asked for a list nobody shows.
    pub show_history: bool,
    /// Whether to keep the screen awake while an agent task is running.
    /// Written by the settings page and by the onboarding page.
    pub prevent_idle_sleep: bool,
    /// Whether the editor plays a sound when an agent changes state in the
    /// background. Written by the settings page.
    pub sound_enabled: bool,
    /// Whether the editor shows a toast when an agent changes state in the
    /// background. Written by the settings page.
    pub notifications_enabled: bool,
}

impl Settings for AgentPanelSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let panel = content.agent_panel.clone().unwrap_or_default();
        Self {
            button: panel.button.unwrap_or(true),
            dock: panel.dock.unwrap_or(settings::DockPosition::Left).into(),
            default_width: panel
                .default_width
                .map(IntoGpui::into_gpui)
                .unwrap_or(DEFAULT_PANEL_WIDTH),
            starts_open: panel.starts_open.unwrap_or(true),
            auto_install_integrations: panel.auto_install_integrations.unwrap_or(true),
            show_history: panel.show_history.unwrap_or(true),
            prevent_idle_sleep: panel.prevent_idle_sleep.unwrap_or(true),
            sound_enabled: panel.sound_enabled.unwrap_or(true),
            notifications_enabled: panel.notifications_enabled.unwrap_or(true),
        }
    }
}

pub fn init(cx: &mut App) {
    AgentPanelSettings::register(cx);
    #[cfg(target_env = "ohos")]
    {
        cx.set_global(herdr_settings::AgentIntegrations::default());
        // Pick up a binding saved before this launch; the bridge owns its own
        // thread and is idle when nothing is bound.
        im_link::install();
        // The Agent terminal draws its right-click menu and scrollbar, but the
        // data and actions come from the agent server. Register the hooks the
        // terminal view calls so that crate does not need the agent client.
        cx.set_global(terminal_view::agent_chrome::AgentChromeHooks {
            context_menu: client::pane_context_menu,
            invoke: client::invoke_pane_context_menu,
            scroll: client::focused_pane_scroll,
            set_scroll: client::set_pane_scroll,
            rename_pane: client::rename_pane,
        });
    }

    cx.observe_new(|workspace: &mut Workspace, _, cx| {
        register(workspace, cx);
    })
    .detach();
}

/// Adds the panel's actions to a workspace.
fn register(workspace: &mut Workspace, _cx: &mut Context<Workspace>) {
    workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
        workspace.toggle_panel_focus::<AgentPanel>(window, cx);
    });
    workspace.register_action(|workspace, _: &Toggle, window, cx| {
        if !workspace.toggle_panel_focus::<AgentPanel>(window, cx) {
            workspace.close_panel::<AgentPanel>(window, cx);
        }
    });
    workspace.register_action(|workspace, _: &NewSpace, _window, cx| {
        if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
            panel.update(cx, |panel, cx| panel.create_space(cx));
        }
    });
    // [OHOS PORT BEGIN] Talk to Agent dialog, opened from the editor selection.
    #[cfg(target_env = "ohos")]
    workspace.register_action(
        |workspace,
         action: &zed_actions::agent::SendSelectionToAgent,
         window,
         cx| {
            let Some(panel) = workspace.panel::<AgentPanel>(cx) else {
                log::warn!("talk to agent: the Agent panel is not available");
                return;
            };
            let context = talk_to_agent_modal::TalkToAgentContext {
                file_path: action.file_path.clone(),
                start_line: action.start_line,
                end_line: action.end_line,
                selected_text: action.selected_text.clone(),
                language_name: action.language_name.clone(),
                is_before_change: action.is_before_change,
            };
            workspace.toggle_modal(window, cx, |window, cx| {
                talk_to_agent_modal::TalkToAgentModal::new(panel.clone(), context, window, cx)
            });
        },
    );
    // [OHOS PORT END]
}

/// Whether the workspace currently holds the Agent terminal.
fn workspace_has_agent_terminal(workspace: &Workspace, cx: &App) -> bool {
    workspace.panes().iter().any(|pane| {
        pane.read(cx)
            .items_of_type::<TerminalView>()
            .any(|view| view.read(cx).is_agent_terminal())
    })
}

/// Directory of the space that owns the agent shown in `pane_id`.
#[cfg(target_env = "ohos")]
fn space_root_for_pane(spaces: &[Space], pane_id: &str) -> Option<std::path::PathBuf> {
    spaces.iter().find_map(|space| {
        let agent = space.agents().find(|agent| agent.pane_id == pane_id)?;
        // A worktree restore names the repository root outright; otherwise the
        // pane's own directory is the only source there is.
        space.root.clone().or_else(|| agent.cwd.clone())
    })
}

/// Directory of the space that owns `tab_id`.
#[cfg(target_env = "ohos")]
fn space_root_for_tab(spaces: &[Space], tab_id: &str) -> Option<std::path::PathBuf> {
    spaces.iter().find_map(|space| {
        let owns = space.active_tab_id == tab_id
            || space.entries.iter().any(|entry| match entry {
                SpaceEntry::Agent(agent) => agent.tab_id == tab_id,
                SpaceEntry::Terminal(terminal) => terminal.tab_id == tab_id,
            });
        if !owns {
            return None;
        }
        let entry_cwd = space.entries.iter().find_map(|entry| match entry {
            SpaceEntry::Agent(agent) if agent.tab_id == tab_id => agent.cwd.clone(),
            _ => None,
        });
        space.root.clone().or(entry_cwd)
    })
}

/// Closes every Agent terminal in the workspace, whether its client is still
/// running or the tab was left behind by a client that already exited.
fn close_agent_terminals(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let targets: Vec<_> = workspace
        .panes()
        .iter()
        .flat_map(|pane| {
            pane.read(cx)
                .items_of_type::<TerminalView>()
                .filter(|view| view.read(cx).is_agent_terminal())
                .map(|view| (pane.clone(), view))
                .collect::<Vec<_>>()
        })
        .collect();
    for (pane, view) in targets {
        // The tab refuses to close while it is pinned, which is what stops the
        // user from closing it; clearing the title is how its owner closes it.
        view.update(cx, |view, cx| view.clear_pinned_title(cx));
        let item_id = view.entity_id();
        pane.update(cx, |pane, cx| {
            pane.close_item_by_id(item_id, SaveIntent::Close, window, cx)
                .detach_and_log_err(cx);
        });
    }
    // [OHOS PORT BEGIN] The index holds the view strongly so it survives a
    // project switch; closing the tab here has to drop that reference too, or
    // its pty would outlive every path that closes it.
    #[cfg(target_env = "ohos")]
    TerminalView::forget_live_agent_terminal();
    // [OHOS PORT END]
}

/// A session this panel opened and is hiding from history until the server's
/// snapshot catches up. Tied to the pane that runs it, so the entry cannot
/// outlive the launch it describes.
struct OptimisticOpenSession {
    agent: String,
    session: String,
    pane_id: String,
}

/// Whether this panel is holding an idle-sleep inhibitor for a working agent.
///
/// The platform returns a guard whose drop releases the inhibitor, so this
/// state exists to keep that guard alive, to acquire it at most once per
/// working stretch, and to remember a failure instead of retrying it on every
/// refresh.
#[cfg(target_env = "ohos")]
enum IdleSleepPrevention {
    Inactive,
    Acquiring { _task: Task<()> },
    Active { _guard: ActivityGuard },
    Failed,
}

pub struct AgentPanel {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    fs: Arc<dyn Fs>,
    spaces: Vec<Space>,
    unavailable: Option<Unavailable>,
    /// Refresh failures in a row, used to log one line per outage instead of
    /// one per second.
    consecutive_failures: usize,
    /// When the terminal was last added, so a refresh during the add does not
    /// start another one.
    last_deploy_attempt: Option<std::time::Instant>,
    /// Whether the terminal should exist, as last decided by a refresh: on as
    /// soon as a refresh reads the server, off as soon as one fails to.
    wanted: bool,
    /// Daemon token the Agent terminal was last started against, or `None` when
    /// the panel has not started one in this run.
    ///
    /// The client is bound to the daemon run that started it: a daemon issues a
    /// new token every time it starts, and a client that outlives its daemon
    /// exits on the shutdown notice instead of reconnecting. Comparing the token
    /// is therefore what tells a live tab from one whose process is gone -- the
    /// tab itself still looks present, so nothing else in the workspace says so.
    deployed_agent_token: Option<String>,
    /// Whether the workspace has to be brought in line with `wanted`. Set by a
    /// refresh and acted on during render, which is where a window is available:
    /// an entity update also needs a window, and a workspace is not a window's
    /// root entity, so `update_in` on it fails.
    needs_sync: bool,
    /// Set when the user picked a row, so the reused Agents TUI comes back to
    /// the front instead of returning as a background tab. A plain project
    /// switch leaves it behind, which is what a user browsing projects expects.
    #[cfg(target_env = "ohos")]
    reveal_terminal_on_attach: bool,
    /// Agent row that was clicked and is waiting for the server to confirm it.
    pending_agent: Option<PendingFocus>,
    /// Space whose label is being edited in place.
    renaming: Option<RenameTarget>,
    rename_editor: Option<Entity<Editor>>,
    rename_subscription: Option<Subscription>,
    /// Agent row whose name is being edited in place, as its public pane id.
    agent_renaming: Option<String>,
    agent_rename_editor: Option<Entity<Editor>>,
    agent_rename_subscription: Option<Subscription>,
    /// The name the agent row carried when its rename began, kept so the
    /// session title's existing prefix can be replaced instead of stacked.
    agent_rename_previous_name: Option<String>,
    _settings_subscription: Subscription,
    _refresh: Task<()>,
    /// Last state the server reported for each agent, keyed by its public pane
    /// id. The refresh has no change feed, so a transition is only visible by
    /// comparing one snapshot with the previous one.
    #[cfg(target_env = "ohos")]
    last_agent_status: HashMap<String, AgentStatus>,
    /// Whether a snapshot has been recorded. The first one fills the map
    /// without notifying: every agent in it would look newly changed.
    #[cfg(target_env = "ohos")]
    status_recorded: bool,
    /// Agents whose last transition still needs the user's attention, keyed by
    /// public pane id. The row shows a bell beside the state marker until the
    /// user opens that agent, from the row or from the notification toast.
    ///
    /// Unlike the sound and the toast, this mark has no setting: it is the
    /// panel's own record of which agent changed, so it stays visible when
    /// either notification is switched off.
    #[cfg(target_env = "ohos")]
    attention_agents: HashSet<String>,
    /// Whether the window was active as of the last activation change. A
    /// notification is skipped while the user is looking at the agent's own
    /// terminal.
    #[cfg(target_env = "ohos")]
    window_active: bool,
    /// Keeps the activation observer alive. Registered on the first render,
    /// because the panel has no window when it is constructed.
    #[cfg(target_env = "ohos")]
    window_activation: Option<gpui::Subscription>,
    /// Whether the screen is being held awake for a working agent, or the
    /// in-flight request that will hold it.
    #[cfg(target_env = "ohos")]
    idle_sleep_prevention: IdleSleepPrevention,
    /// History-session state store and view builder (design doc §5).
    session_service: SessionService,
    /// The history view as of the last session scan. `None` until the first
    /// scan answers.
    history: Option<HistoryView>,
    /// The last scan, kept so pin/archive/rename can rebuild the view without
    /// asking the daemon again.
    last_sessions: Vec<controller::RawSession>,
    /// Open sessions as of the last snapshot, `(agent, session value)` pairs.
    last_open_sessions: Vec<(String, String)>,
    /// Sessions this panel has just opened but the status snapshot does not
    /// report yet. Without them the row stays clickable between "open finished"
    /// and the next poll, so a second click starts the same session again.
    optimistic_open_sessions: Vec<OptimisticOpenSession>,
    /// Whether the last session scan failed. The history area shows an empty
    /// state with a retry hint instead of pretending there is no history.
    sessions_failed: bool,
    /// Session whose row is in the "opening" state.
    opening: Option<SessionKey>,
    /// History session whose title is being edited in place.
    history_renaming: Option<SessionKey>,
    history_rename_editor: Option<Entity<Editor>>,
    history_rename_subscription: Option<Subscription>,
    /// History group ids the user expanded. Empty means every group starts
    /// collapsed, which is how the panel first draws History and Archived.
    expanded_history_groups: HashSet<String>,
    /// Set while a history scan is in flight, so collapsing and expanding a
    /// group in quick succession does not queue two scans.
    history_loading: bool,
    /// Whether the "add skill" helper popover is showing below the actions row.
    show_add_skill_popover: bool,
    /// Whether the footer switch has temporarily muted IM notifications.
    ///
    /// This is not a setting: the value lives in memory only, so a restart
    /// goes back to delivering, and it never touches the stored IM channel
    /// configuration.
    im_notifications_muted: bool,
    /// Scroll position of the space/agent tree, shared with its scrollbar.
    scroll_handle: ScrollHandle,
}

impl AgentPanel {
    /// Builds the panel for a workspace the same way the other dock panels are
    /// built, so `initialize_panels` can join it with the rest.
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> anyhow::Result<Entity<Self>> {
        // [OHOS PORT BEGIN] Reuse the panel the previous workspace showed.
        // The panel reads the agent server, which is process-wide, so building a
        // fresh one per project only empties the list for a refresh interval.
        // The view it drives is kept alive by the same mechanism; see
        // `sync_agent_terminal`.
        #[cfg(target_env = "ohos")]
        {
            let reused = cx.update(|_window, cx| {
                let panel = agent_console::AgentConsole::panel(cx)?.upgrade()?;
                panel.update(cx, |panel, cx| {
                    panel.attach_to_workspace(workspace.clone(), cx)
                });
                Some(panel)
            })?;
            if let Some(panel) = reused {
                return Ok(panel);
            }
        }
        // [OHOS PORT END]

        workspace.update_in(&mut cx, |workspace, _window, cx| {
            let fs = workspace.app_state().fs.clone();
            let panel = cx.new(|cx| Self::new(workspace, fs, cx));
            #[cfg(target_env = "ohos")]
            agent_console::AgentConsole::set_panel(cx, panel.downgrade());
            panel
        })
    }

    /// Points an existing panel at the workspace that now displays it. The
    /// panel keeps its data and its refresh loop; only the host handle moves.
    #[cfg(target_env = "ohos")]
    fn attach_to_workspace(&mut self, workspace: WeakEntity<Workspace>, cx: &mut Context<Self>) {
        self.workspace = workspace;
        // The new workspace has no Agent tab yet; the next refresh adds the
        // view this panel already owns back into it.
        self.needs_sync = true;
        cx.notify();
    }

    /// Puts the reused Agents TUI into the current workspace once its dock
    /// layout is final.
    ///
    /// Adding it earlier makes the pane lay out at the default dock width and
    /// then resize to the saved one; the TUI answers that resize by reflowing
    /// its whole screen. The layout is restored by `finish_dock_restoration`,
    /// so the caller runs this right after it.
    #[cfg(target_env = "ohos")]
    pub fn attach_agent_terminal_after_restore(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = TerminalView::live_agent_terminal_view() else {
            return;
        };
        if !view.read(cx).is_agent_terminal() {
            return;
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let reveal = self.reveal_terminal_on_attach;
        self.reveal_terminal_on_attach = false;
        workspace.update(cx, |workspace, cx| {
            let pane = workspace.active_pane().clone();
            pane.update(cx, |pane, cx| {
                pane.add_item_inner(Box::new(view), false, reveal, reveal, Some(0), window, cx);
            });
        });
        self.needs_sync = false;
    }

    pub fn new(workspace: &Workspace, fs: Arc<dyn Fs>, cx: &mut Context<Self>) -> Self {
        let refresh = cx.spawn(async move |this, cx| {
            loop {
                let fetched = if cmd_client::agent_control().is_some() {
                    cx.background_spawn(async { client::fetch() }).await
                } else {
                    Err(ClientError::NotReady)
                };
                if this.update(cx, |this, cx| this.apply(fetched, cx)).is_err() {
                    return;
                }
                cx.background_executor().timer(REFRESH_INTERVAL).await;
            }
        });

        // Data files live under a directory per feature, matching the rest of
        // the app's data dir (`config/`, `db/`, `logs/`, …).
        let state_path = paths::data_dir().join("agent").join("history.json");
        Self {
            focus_handle: cx.focus_handle(),
            workspace: workspace.weak_handle(),
            fs,
            spaces: Vec::new(),
            unavailable: Some(Unavailable::WaitingForServer),
            consecutive_failures: 0,
            last_deploy_attempt: None,
            wanted: false,
            deployed_agent_token: None,
            needs_sync: false,
            #[cfg(target_env = "ohos")]
            reveal_terminal_on_attach: false,
            pending_agent: None,
            renaming: None,
            rename_editor: None,
            rename_subscription: None,
            agent_renaming: None,
            agent_rename_editor: None,
            agent_rename_subscription: None,
            agent_rename_previous_name: None,
            _settings_subscription: cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
            _refresh: refresh,
            #[cfg(target_env = "ohos")]
            last_agent_status: HashMap::new(),
            #[cfg(target_env = "ohos")]
            status_recorded: false,
            #[cfg(target_env = "ohos")]
            attention_agents: HashSet::new(),
            #[cfg(target_env = "ohos")]
            window_active: false,
            #[cfg(target_env = "ohos")]
            window_activation: None,
            #[cfg(target_env = "ohos")]
            idle_sleep_prevention: IdleSleepPrevention::Inactive,
            session_service: SessionService::load(state_path),
            history: None,
            last_sessions: Vec::new(),
            last_open_sessions: Vec::new(),
            optimistic_open_sessions: Vec::new(),
            sessions_failed: false,
            opening: None,
            history_renaming: None,
            history_rename_editor: None,
            history_rename_subscription: None,
            // The archive group is folded by design; everything else starts open.
            expanded_history_groups: HashSet::new(),
            history_loading: false,
            show_add_skill_popover: false,
            im_notifications_muted: false,
            scroll_handle: ScrollHandle::new(),
        }
    }

    fn apply(&mut self, fetched: Result<Snapshot, ClientError>, cx: &mut Context<Self>) {
        match fetched {
            Ok(snapshot) => {
                #[cfg(target_env = "ohos")]
                self.notify_agent_transitions(&snapshot.spaces, cx);
                self.spaces = snapshot.spaces.clone();
                self.unavailable = None;
                self.consecutive_failures = 0;
                self.wanted = true;
                self.needs_sync = true;
                self.reconcile_pending_focus();
                #[cfg(target_env = "ohos")]
                self.ensure_integrations(cx);
                let open_sessions_changed = self.refresh_open_sessions(&snapshot);
                if open_sessions_changed && self.history.is_some() {
                    // The history view filters on which sessions are already
                    // open, so a status change can move a row between groups —
                    // but only rebuild when that set actually changed, not on
                    // every one-second status refresh.
                    self.rebuild_history();
                }
                // The history list is a separate endpoint from the status poll
                // and is not refreshed on a timer. It is primed here until the
                // first scan lands: right after startup the agent endpoint is
                // often not ready yet, and a single attempt would leave the
                // section empty for the rest of the session.
                if self.history.is_none() && !self.history_loading {
                    self.refresh_history(cx);
                }
            }
            Err(error) => {
                // Not ready means the endpoint itself is gone; a failed answer
                // means it is there but this one request did not come back.
                // Only a run of the latter, or the former at once, is a
                // disconnection: until then the last snapshot stays on screen
                // and the Agent terminal stays open.
                let disconnected = match &error {
                    ClientError::NotReady => true,
                    ClientError::Failed(message) => {
                        // One line per outage: the refresh runs once a second, so
                        // logging every failure would bury the first, useful error.
                        if self.consecutive_failures == 0 {
                            log::warn!("agent panel: refresh failed: {message}");
                        }
                        self.consecutive_failures + 1 >= REFRESH_FAILURES_BEFORE_DISCONNECT
                    }
                };
                self.consecutive_failures += 1;
                // The next successful snapshot has no reliable predecessor to
                // compare against, so it becomes the new baseline instead of
                // reporting every change that happened during the outage.
                #[cfg(target_env = "ohos")]
                {
                    self.status_recorded = false;
                }
                if disconnected {
                    // Only the endpoint status differs per kind.
                    match &error {
                        ClientError::NotReady => {
                            // No endpoint at all: the daemon went away and the
                            // bootstrap cleared what it had reported.
                            self.unavailable = Some(Unavailable::WaitingForServer);
                        }
                        ClientError::Failed(_) => {
                            self.unavailable = Some(Unavailable::ServerUnavailable);
                        }
                    }
                    // Showing that message means the panel can read nothing from
                    // the server: the Agent terminal has nothing left to attach to,
                    // so it is closed in the same refresh. There is no separate
                    // disconnection rule to fall behind this one; a successful
                    // refresh flips `wanted` back on and the terminal is reopened.
                    self.wanted = false;
                    self.needs_sync = true;
                    self.clear_history();
                }
            }
        }
        #[cfg(target_env = "ohos")]
        self.update_idle_sleep_prevention(cx);
        cx.notify();
    }

    /// Keeps the screen awake while any agent is working, when the setting
    /// allows it and the server is reachable.
    ///
    /// Storing `Inactive` is also what releases the screen: the platform guard
    /// hands it back when dropped. A failed refresh keeps the previous
    /// snapshot, so it counts as "cannot confirm an agent is running" and
    /// releases the guard rather than holding it on stale data.
    #[cfg(target_env = "ohos")]
    fn update_idle_sleep_prevention(&mut self, cx: &mut Context<Self>) {
        let enabled = AgentPanelSettings::get_global(cx).prevent_idle_sleep;
        let server_reachable = self.unavailable.is_none() && self.consecutive_failures == 0;
        let any_agent_working = self.spaces.iter().any(|space| {
            space
                .agents()
                .any(|agent| agent.status == AgentStatus::Working)
        });
        if !enabled || !server_reachable || !any_agent_working {
            self.idle_sleep_prevention = IdleSleepPrevention::Inactive;
            return;
        }
        // A request already in flight, a guard already held, or a failure that
        // has been logged once: none of them should start another acquisition
        // on the next one-second refresh.
        if !matches!(self.idle_sleep_prevention, IdleSleepPrevention::Inactive) {
            return;
        }
        let acquisition = cx.prevent_idle_sleep("Agent task in progress");
        self.idle_sleep_prevention = IdleSleepPrevention::Acquiring {
            _task: cx.spawn(async move |panel, cx| {
                let result = acquisition.await;
                let updated = panel.update(cx, |panel, _| {
                    panel.idle_sleep_prevention = match result {
                        Ok(guard) => IdleSleepPrevention::Active { _guard: guard },
                        Err(error) => {
                            log::error!("agent panel: cannot prevent idle sleep: {error:#}");
                            IdleSleepPrevention::Failed
                        }
                    };
                });
                // The panel owns this task, so an ordinary close cancels it
                // before this line runs; reaching the error means the panel
                // went away with the request still in flight, where the guard
                // drops with the state and the screen is handed back.
                if let Err(error) = updated {
                    log::debug!("agent panel: idle-sleep state update dropped: {error:#}");
                }
            }),
        };
    }

    /// Turns one refresh into at most one notification.
    ///
    /// The server reports states, not transitions, so a change is only visible
    /// by comparing this snapshot with the previous one. The first snapshot
    /// after the panel starts only records state: without that, every agent in
    /// it would look newly changed.
    #[cfg(target_env = "ohos")]
    fn notify_agent_transitions(&mut self, spaces: &[Space], cx: &mut Context<Self>) {
        let mut current = HashMap::new();
        for space in spaces {
            for agent in space.agents() {
                current.insert(agent.pane_id.clone(), agent.status);
            }
        }
        let first_snapshot = !self.status_recorded;
        self.status_recorded = true;
        // An agent that left the list takes its mark with it, so a pane id
        // reused later does not inherit a stale bell.
        self.attention_agents
            .retain(|pane_id| current.contains_key(pane_id));
        let previous = std::mem::replace(&mut self.last_agent_status, current);

        if first_snapshot {
            return;
        }
        let panel_settings = AgentPanelSettings::get_global(cx);
        let notifications_enabled = panel_settings.notifications_enabled;

        let sound_enabled = panel_settings.sound_enabled;

        // One event feeds all three outputs: the row mark, the sound and the
        // toast. They share the transition test, and each adds only its own
        // switch, so a refresh carrying several events shows, rings and toasts
        // every one of them instead of letting one win.
        for space in spaces {
            for agent in space.agents() {
                // A new working turn means the user has taken the agent over:
                // they answered the block or sent the next prompt. The bell has
                // done its job, even when the agent was opened from the client's
                // own TUI rather than from this row.
                if agent.status == AgentStatus::Working {
                    self.attention_agents.remove(&agent.pane_id);
                }
                let Some(previous_status) = previous.get(&agent.pane_id).copied() else {
                    continue;
                };
                let Some(kind) = im_notify::AgentNotification::from_transition(
                    previous_status,
                    agent.status,
                    agent.completion_seq,
                ) else {
                    continue;
                };
                // The row mark needs no switch: it is the panel's own record of
                // which agent changed.
                self.attention_agents.insert(agent.pane_id.clone());
                // The IM channel is a separate output: it is fed before the
                // toast decides whether the user is already looking at this
                // agent, and the footer switch can mute it for a while without
                // touching the stored configuration.
                if !self.im_notifications_muted {
                    im_notify::forward(spaces, space, agent, kind);
                }
                if sound_enabled {
                    match kind {
                        im_notify::AgentNotification::NeedsAttention => audio::play_system_bell(),
                        im_notify::AgentNotification::Finished => {
                            Audio::play_sound(Sound::AgentDone, cx);
                        }
                    }
                }
                // The toast is skipped for the agent in the tab the user is
                // already looking at: its output is on screen, so a toast would
                // only repeat it.
                if !notifications_enabled || self.toast_is_silent(space, agent, cx) {
                    continue;
                }
                let text = format!(
                    "{} {}: {}",
                    client::display_name(&agent.pane_id, &agent.name),
                    kind.text(),
                    space.label
                );
                self.show_agent_notification(agent.pane_id.clone(), text, cx);
            }
        }
    }

    /// Whether a toast about this agent would duplicate what is on screen.
    ///
    /// The test is the space and tab the server has in front, not the pane:
    /// `Agent::focused` also requires the agent's own pane to hold pane focus,
    /// so it goes false when the user moved pane focus somewhere else in the
    /// same tab (a split, or the client's own sidebar) and the toast then
    /// repeats a tab the user is already watching.
    ///
    /// Any terminal in front counts, not only the fixed Agent terminal: an
    /// agent can also run in a terminal the user opened themselves, and that
    /// tab is still the agent's own output. Only when something else is in
    /// front -- a settings page, an editor -- does the news need a toast.
    #[cfg(target_env = "ohos")]
    fn toast_is_silent(&self, space: &Space, agent: &Agent, cx: &App) -> bool {
        if !self.window_active || !space.focused || space.active_tab_id != agent.tab_id {
            return false;
        }
        self.workspace.upgrade().is_some_and(|workspace| {
            workspace
                .read(cx)
                .active_item_as::<TerminalView>(cx)
                .is_some()
        })
    }

    /// Shows one agent notification whose action jumps to that agent.
    #[cfg(target_env = "ohos")]
    fn show_agent_notification(&mut self, pane_id: String, text: String, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let panel = cx.entity();
        // The toast's action runs after this call returns, so it owns its own
        // handle to the workspace.
        let toast_workspace = workspace.clone();
        let toast = StatusToast::new(text, cx, move |this, _cx| {
            this.icon(Icon::new(IconName::Bell).size(IconSize::Small))
                .action(localization::localized_str!("Open"), move |window, cx| {
                    let Some(handle) = window.window_handle().downcast::<MultiWorkspace>() else {
                        log::error!("agent panel: the window root is not a MultiWorkspace");
                        return;
                    };
                    cx.activate(true);
                    let pane_id = pane_id.clone();
                    let workspace = toast_workspace.clone();
                    let panel = panel.clone();
                    cx.defer(move |cx| {
                        if let Err(error) = handle.update(cx, |multi_workspace, window, cx| {
                            multi_workspace.activate(workspace.clone(), None, window, cx);
                            panel.update(cx, |panel, cx| {
                                panel.focus_agent(pane_id.clone(), window, cx);
                            });
                        }) {
                            log::error!(
                                "agent panel: cannot open the notification target: {error:?}"
                            );
                        }
                    });
                })
                .dismiss_button(true)
        });
        workspace.update(cx, |workspace, cx| {
            workspace.toggle_status_toast(toast, cx);
        });
    }

    /// Installs missing agent integrations once the endpoint can answer, and
    /// re-checks after a while so an agent installed later is picked up. The
    /// switch belongs to the settings page; this loop only reacts to it.
    #[cfg(target_env = "ohos")]
    fn ensure_integrations(&mut self, cx: &mut Context<Self>) {
        if !AgentPanelSettings::get_global(cx).auto_install_integrations {
            return;
        }
        if !herdr_settings::automatic_check_due(cx) {
            return;
        }
        herdr_settings::refresh_integrations(cx, true);
    }

    /// Drops a click claim once the server agrees with it, or once it is old
    /// enough that the server clearly will not. Without the timeout a focus
    /// request that failed would leave the click's row highlighted forever.
    fn reconcile_pending_focus(&mut self) {
        let agent_confirmed = self.pending_agent.as_ref().is_some_and(|pending| {
            pending.at.elapsed() >= PENDING_FOCUS_TIMEOUT
                || self
                    .spaces
                    .iter()
                    .flat_map(|space| space.agents())
                    .any(|agent| agent.pane_id == pending.target && agent.focused)
        });
        if agent_confirmed {
            self.pending_agent = None;
        }
    }

    /// Hands the pending agent-terminal change to the next turn of the event
    /// loop.
    ///
    /// It cannot run inside render: the workspace is borrowed for the whole
    /// render pass, and updating it there would be a borrow conflict. A task
    /// started here runs after the pass, and a `spawn_in` context carries the
    /// window that is current now -- the one captured when the panel was loaded
    /// can already have been replaced during start-up.
    fn schedule_agent_terminal_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.needs_sync {
            return;
        }
        self.needs_sync = false;
        cx.spawn_in(window, async move |this, cx| {
            if let Err(err) =
                this.update_in(cx, |this, window, cx| this.sync_agent_terminal(window, cx))
            {
                log::warn!("agent panel: could not sync the Agent terminal: {err:?}");
            }
        })
        .detach();
    }

    /// Brings the workspace in line with `wanted`, adding or closing the Agent
    /// terminal as needed.
    ///
    /// Runs during render because that is where a window is available: adding or
    /// closing a tab needs one, and a workspace cannot be updated through
    /// `update_in` -- it is not a window's root entity, so that path fails with
    /// "entity has no current window".
    ///
    /// The workspace is also still settling when the server first answers:
    /// restoring the previous session replaces the active pane's tabs, and a
    /// terminal added before that finishes is dropped with the pane it landed
    /// in, closing its pty and ending the TUI on stdin EOF. Re-checking on every
    /// refresh repairs that a couple of seconds later instead of leaving the tab
    /// missing for the rest of the session.
    fn sync_agent_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };

        let control = cmd_client::agent_control();
        let present = workspace_has_agent_terminal(workspace.read(cx), cx);

        // One decision covers every way the connection can stop backing the
        // tab: a refresh failed (`wanted` is off, the same state that draws the
        // "start the daemon" message), or the daemon was replaced under it (a
        // new run issues a new token, so the pinned tab outlived its owner).
        // Both leave a dead tab, and both close here rather than in a second
        // place.
        let owned_by_current_daemon = match (&control, &self.deployed_agent_token) {
            (Some(control), Some(token)) => control.token == *token,
            _ => false,
        };
        let replaced_daemon = control.is_some() && !owned_by_current_daemon;

        if present && (!self.wanted || replaced_daemon) {
            // Closing is idempotent: `close_agent_terminals` walks whatever
            // Agent terminals are there, so an already-closed tab is a no-op.
            self.deployed_agent_token = None;
            workspace.update(cx, |workspace, cx| {
                close_agent_terminals(workspace, window, cx);
            });
            if self.wanted {
                self.needs_sync = true;
            }
            return;
        }

        if !self.wanted {
            return;
        }

        if present {
            // [OHOS PORT BEGIN] The tab is already here, so nothing is waiting to
            // be revealed by a later attach.
            #[cfg(target_env = "ohos")]
            {
                self.reveal_terminal_on_attach = false;
            }
            // [OHOS PORT END]
            return;
        }

        // [OHOS PORT BEGIN] The TUI outlives a project switch. When this
        // workspace has no Agent tab but the previous one left a live view
        // behind, put that view back instead of deploying a second client.
        // `owned_by_current_daemon` already rejects a view left over from a
        // replaced daemon, which would have no socket left to talk to.
        #[cfg(target_env = "ohos")]
        if owned_by_current_daemon
            && let Some(view) = TerminalView::live_agent_terminal_view()
            && view.read(cx).is_agent_terminal()
        {
            self.needs_sync = false;
            self.last_deploy_attempt = Some(std::time::Instant::now());
            workspace.update(cx, |workspace, cx| {
                let host = workspace.weak_handle();
                let workspace_id = workspace.database_id();
                let project = workspace.project().downgrade();
                view.update(cx, |view, cx| {
                    view.attach_to_workspace(host, workspace_id, project, window, cx);
                });
                // A row the user picked brings the TUI to the front, since that
                // is what they asked to look at. A plain project switch leaves
                // it behind, so the target project's own tab stays in front.
                let reveal = self.reveal_terminal_on_attach;
                self.reveal_terminal_on_attach = false;
                let pane = workspace.active_pane().clone();
                pane.update(cx, |pane, cx| {
                    pane.add_item_inner(Box::new(view), false, reveal, reveal, Some(0), window, cx);
                });
            });
            return;
        }
        // [OHOS PORT END]

        let Some(control) = control else {
            return;
        };

        // Already started one for this daemon run: wait for it to land instead
        // of adding a second tab beside it.
        let deploy_still_settling = self.deployed_agent_token.as_deref()
            == Some(control.token.as_str())
            && self
                .last_deploy_attempt
                .is_some_and(|at| at.elapsed() < DEPLOY_SETTLE_TIMEOUT);
        if deploy_still_settling {
            self.needs_sync = true;
            return;
        }
        if let Some(last_attempt) = self.last_deploy_attempt
            && last_attempt.elapsed() < DEPLOY_RETRY_INTERVAL
        {
            // Let the next refresh try again rather than spinning here.
            self.needs_sync = true;
            return;
        }
        self.last_deploy_attempt = Some(std::time::Instant::now());
        self.deployed_agent_token = Some(control.token.clone());
        workspace.update(cx, |workspace, cx| {
            // The leftover tab keeps its pinned title, so the panel closes it
            // itself before adding the replacement; otherwise the pane would
            // hold two Agent terminals and only the new one would be live.
            close_agent_terminals(workspace, window, cx);
        });
        let deploy = workspace.update(cx, |workspace, cx| {
            TerminalView::deploy_agent_terminal(workspace, control.socket_path, window, cx)
        });
        // [OHOS PORT BEGIN] A failed deploy must not hold the retry window. The
        // token above is written before the deploy runs, and while it matches
        // the daemon the next attempt is gated for DEPLOY_SETTLE_TIMEOUT (15s).
        // On start-up the first attempt often loses its terminal to the pane
        // that is still restoring, so the TUI showed up fifteen seconds late.
        cx.spawn(async move |this, cx| {
            if let Err(err) = deploy.await {
                log::warn!("agent panel: deploying the Agents TUI failed: {err:?}");
                this.update(cx, |panel, _cx| {
                    panel.deployed_agent_token = None;
                    panel.needs_sync = true;
                })
                .ok();
            }
        })
        .detach();
        // [OHOS PORT END]
    }

    /// Creates a space and focuses it, the way the server's own `new` entry does.
    fn create_space(&mut self, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        cx.spawn(async move |_this, cx| {
            let cwd = workspace
                .update(cx, |workspace, cx| {
                    workspace
                        .project()
                        .read(cx)
                        .worktrees(cx)
                        .next()
                        .map(|worktree| worktree.read(cx).abs_path().to_string_lossy().to_string())
                })
                .ok()
                .flatten();
            if let Err(err) = cx
                .background_spawn(async move { client::create_space(cwd.as_deref()) })
                .await
            {
                log_client_error("create space", err);
            }
        })
        .detach();
    }

    /// Brings the Agent terminal to the front.
    ///
    /// The panel drives the TUI, so acting on a row has to make the result
    /// visible: the terminal can be connected the whole time while the user is
    /// looking at an editor tab, and the switch would otherwise happen out of
    /// sight.
    fn reveal_agent_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        workspace.update(cx, |workspace, cx| {
            let agent_view = workspace.panes().iter().find_map(|pane| {
                pane.read(cx)
                    .items_of_type::<TerminalView>()
                    .find(|view| view.read(cx).is_agent_terminal())
            });
            if let Some(view) = agent_view {
                workspace.activate_item(&view, true, true, window, cx);
            }
        });
    }

    /// Gives the keyboard back to the Agent terminal after a click that did
    /// not land in one of the panel's own inputs.
    ///
    /// The panel's root tracks focus, so without this a plain click anywhere in
    /// it would leave the panel holding the keyboard and the TUI unable to
    /// receive typing. In-place renaming is the one case where the panel must
    /// keep focus: its editor is created by the same click, and the deferred
    /// check below then sees it.
    fn return_focus_to_agent_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let renaming = self.rename_editor.is_some()
            || self.agent_rename_editor.is_some()
            || self.history_rename_editor.is_some();
        if renaming {
            return;
        }
        self.reveal_agent_terminal(window, cx);
    }

    /// Focuses one space, which switches the terminal to it. A space row never
    /// carries the highlight -- only the agent row inside it does -- so this
    /// claims nothing and waits for no confirmation.
    fn focus_space(&mut self, workspace_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.reveal_agent_terminal(window, cx);
        cx.spawn(async move |_this, cx| {
            if let Err(err) = cx
                .background_spawn(async move { client::focus_space(&workspace_id) })
                .await
            {
                log_client_error("focus space", err);
            }
        })
        .detach();
    }

    /// Walks up to the nearest directory holding `.git`, so a row whose shell
    /// sits in a subdirectory still opens the repository, not that subdirectory.
    #[cfg(target_env = "ohos")]
    fn project_root_for(path: &std::path::Path) -> std::path::PathBuf {
        let mut current = path;
        loop {
            if current.join(".git").exists() {
                return current.to_path_buf();
            }
            match current.parent() {
                Some(parent) if parent != current => current = parent,
                _ => return path.to_path_buf(),
            }
        }
    }

    /// Opens the project the chosen row belongs to, when it differs from the
    /// one in front.
    ///
    /// The agent server keeps its own spaces; the editor has to follow the row
    /// the user picked, or the tree and the terminal show different projects.
    /// The switch reuses this panel and its terminal (see `sync_agent_terminal`),
    /// so the list and the TUI survive it.
    #[cfg(target_env = "ohos")]
    fn switch_project_to(
        &mut self,
        root: Option<std::path::PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A row that does not lead to a switch leaves nothing to reveal later,
        // so the flag must not outlive this call and bring the TUI to the front
        // on the next, unrelated project switch.
        let Some(root) = root else {
            self.reveal_terminal_on_attach = false;
            return;
        };
        let root = Self::project_root_for(&root);
        let Some(workspace) = self.workspace.upgrade() else {
            self.reveal_terminal_on_attach = false;
            return;
        };
        let target = root.to_string_lossy().to_string();
        let project = workspace.read(cx).project().clone();
        let open_worktrees: Vec<String> = project
            .read(cx)
            .worktrees(cx)
            .map(|worktree| worktree.read(cx).abs_path().to_string_lossy().to_string())
            .collect();
        if open_worktrees.iter().any(|open| open == &target) {
            self.reveal_terminal_on_attach = false;
            return;
        }
        workspace.update(cx, |workspace, cx| {
            workspace
                .open_workspace_for_paths(OpenMode::Activate, vec![root], window, cx)
                .detach_and_log_err(cx);
        });
    }

    /// Focuses one agent's pane, which also switches the space and tab it lives
    /// in. The row is claimed so the highlight moves on the click, not a refresh
    /// later.
    fn focus_agent(&mut self, pane_id: String, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_env = "ohos")]
        {
            self.reveal_terminal_on_attach = true;
            let root = space_root_for_pane(&self.spaces, &pane_id);
            self.switch_project_to(root, window, cx);
        }
        // Both ways of opening an agent -- its row and the notification toast
        // -- come through here, so this is the one place the mark is cleared.
        #[cfg(target_env = "ohos")]
        self.attention_agents.remove(&pane_id);
        self.reveal_agent_terminal(window, cx);
        self.pending_agent = Some(PendingFocus {
            target: pane_id.clone(),
            at: Instant::now(),
        });
        cx.notify();
        cx.spawn(async move |_this, cx| {
            if let Err(err) = cx
                .background_spawn(async move { client::focus_agent(&pane_id) })
                .await
            {
                log_client_error("focus agent", err);
            }
        })
        .detach();
    }

    /// Starts editing one row's label in place. The editor is created here
    /// rather than in `render` so the row can draw it and route its confirm and
    /// cancel actions to `finish_renaming`.
    fn begin_rename(&mut self, target: RenameTarget, window: &mut Window, cx: &mut Context<Self>) {
        let label = match &target {
            RenameTarget::Space { workspace_id } => self
                .spaces
                .iter()
                .find(|space| space.id.as_str() == workspace_id.as_str())
                .map(|space| space.label.clone()),
            RenameTarget::Tab { tab_id } => self
                .spaces
                .iter()
                .flat_map(|space| space.terminals())
                .find(|terminal| terminal.tab_id.as_str() == tab_id.as_str())
                .map(|terminal| terminal.label.clone()),
        };
        let Some(label) = label else {
            return;
        };

        let editor = cx.new(|cx| Editor::single_line(window, cx));
        let subscription = cx.subscribe_in(&editor, window, {
            let editor = editor.clone();
            move |_this, _, event, window, cx| {
                if let editor::EditorEvent::Blurred = event {
                    // Focus moves while the click that caused it settles; check
                    // on the next turn rather than cancelling mid-gesture.
                    let editor = editor.clone();
                    cx.defer_in(window, move |this, window, cx| {
                        let still_current = this
                            .rename_editor
                            .as_ref()
                            .is_some_and(|current| current == &editor);
                        if still_current && !editor.focus_handle(cx).is_focused(window) {
                            this.finish_renaming(false, window, cx);
                        }
                    });
                }
            }
        });

        self.renaming = Some(target);
        self.rename_editor = Some(editor.clone());
        self.rename_subscription = Some(subscription);

        editor.update(cx, |editor, cx| {
            editor.set_text(label, window, cx);
            editor.select_all(&SelectAll, window, cx);
            editor.focus_handle(cx).focus(window, cx);
        });
        cx.notify();
    }

    /// Ends the in-place rename, saving the edited label when asked to.
    fn finish_renaming(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.rename_editor.take() else {
            return;
        };
        self.rename_subscription = None;
        let Some(target) = self.renaming.take() else {
            return;
        };

        if save {
            let label = editor.read(cx).text(cx).trim().to_string();
            // An empty label would erase the row's name; the server treats that
            // as "no change" too, so keep the old one.
            if !label.is_empty() {
                match target {
                    RenameTarget::Space { workspace_id } => {
                        self.rename_space(workspace_id, label, cx);
                    }
                    RenameTarget::Tab { tab_id } => self.rename_tab(tab_id, label, cx),
                }
            }
        }
        cx.notify();
        self.focus_handle.focus(window, cx);
    }

    fn rename_space(&self, workspace_id: String, label: String, cx: &mut Context<Self>) {
        cx.spawn(async move |_this, cx| {
            if let Err(err) = cx
                .background_spawn(async move { client::rename_space(&workspace_id, &label) })
                .await
            {
                log_client_error("rename space", err);
            }
        })
        .detach();
    }

    fn rename_tab(&self, tab_id: String, label: String, cx: &mut Context<Self>) {
        cx.spawn(async move |_this, cx| {
            if let Err(err) = cx
                .background_spawn(async move { client::rename_tab(&tab_id, &label) })
                .await
            {
                log_client_error("rename tab", err);
            }
        })
        .detach();
    }

    /// Starts editing one agent's name in place. The editor is created here
    /// rather than in `render` so the row can draw it and route its confirm and
    /// cancel actions to `finish_agent_rename`.
    fn begin_agent_rename(&mut self, pane_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(agent) = self.agent_row(pane_id) else {
            return;
        };
        // The editor starts from the server's name, not from the capitalised
        // label the row draws, so confirming without typing is a no-op.
        let previous_name = client::display_name(&agent.pane_id, &agent.name).to_owned();

        let editor = cx.new(|cx| Editor::single_line(window, cx));
        let subscription = cx.subscribe_in(&editor, window, {
            let editor = editor.clone();
            move |_this, _, event, window, cx| {
                if let editor::EditorEvent::Blurred = event {
                    // Focus moves while the click that caused it settles; check
                    // on the next turn rather than cancelling mid-gesture.
                    let editor = editor.clone();
                    cx.defer_in(window, move |this, window, cx| {
                        let still_current = this
                            .agent_rename_editor
                            .as_ref()
                            .is_some_and(|current| current == &editor);
                        if still_current && !editor.focus_handle(cx).is_focused(window) {
                            this.finish_agent_rename(false, window, cx);
                        }
                    });
                }
            }
        });

        self.agent_renaming = Some(pane_id.to_owned());
        self.agent_rename_editor = Some(editor.clone());
        self.agent_rename_subscription = Some(subscription);
        self.agent_rename_previous_name = Some(previous_name.clone());

        editor.update(cx, |editor, cx| {
            editor.set_text(previous_name, window, cx);
            editor.select_all(&SelectAll, window, cx);
            editor.focus_handle(cx).focus(window, cx);
        });
        cx.notify();
    }

    /// Ends the in-place agent rename, asking the server for the new name when
    /// asked to save it.
    fn finish_agent_rename(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.agent_rename_editor.take() else {
            return;
        };
        self.agent_rename_subscription = None;
        let Some(pane_id) = self.agent_renaming.take() else {
            return;
        };
        let previous_name = self.agent_rename_previous_name.take().unwrap_or_default();

        if save {
            let name = editor.read(cx).text(cx).trim().to_string();
            // An empty name would erase the row's label; the server treats that
            // as "no change" through `--clear`, which this path never sends.
            if !name.is_empty() && name != previous_name {
                self.rename_agent(pane_id, previous_name, name, cx);
            }
        }
        cx.notify();
        self.focus_handle.focus(window, cx);
    }

    fn rename_agent(
        &self,
        pane_id: String,
        previous_name: String,
        name: String,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let request_pane = pane_id.clone();
            let request_name = name.clone();
            let renamed = cx
                .background_spawn(async move { client::rename_agent(&request_pane, &request_name) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match renamed {
                    Ok(()) => this.apply_agent_rename(&pane_id, &previous_name, &name, cx),
                    Err(err) => {
                        log::warn!("agent panel: renaming an agent failed: {err}");
                        let message = agent_rename_failure_message(&err);
                        this.show_history_toast(&message, None, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Applies a rename the server accepted: the row's label changes now rather
    /// than on the next status poll, and the session this agent is showing
    /// takes the new name as a title prefix.
    fn apply_agent_rename(
        &mut self,
        pane_id: &str,
        previous_name: &str,
        name: &str,
        cx: &mut Context<Self>,
    ) {
        let mut session = None;
        for space in &mut self.spaces {
            if let Some(agent) = space.agents_mut().find(|agent| agent.pane_id == pane_id) {
                agent.name = name.to_owned();
                session = agent.agent_session.clone();
            }
        }
        if let Some((agent, session_id)) = session {
            self.prefix_open_session_title(&agent, &session_id, previous_name, name);
        }
        cx.notify();
    }

    /// Rewrites the title of the session an agent is showing to
    /// `{agent name}:{original title}`.
    ///
    /// The prefix already on the title belongs to the name this agent had
    /// before, so it is replaced rather than stacked: renaming twice leaves one
    /// prefix. A session with no name from its own store keeps none here; there
    /// is nothing to put after the colon.
    fn prefix_open_session_title(
        &mut self,
        agent: &str,
        session_id: &str,
        previous_name: &str,
        name: &str,
    ) {
        let key = SessionKey::new(agent, session_id);
        let scanned_title = self
            .last_sessions
            .iter()
            .find(|session| session.agent == key.agent && session.session_id == key.session_id)
            .and_then(|session| session.title.clone());
        let Some(current) = self
            .session_service
            .title_override_of(&key)
            .or(scanned_title)
        else {
            return;
        };
        let title = title_with_agent_prefix(&current, previous_name, name);
        if let Err(err) = self.session_service.rename(&key, Some(title)) {
            log::error!("agent panel: cannot rename the open session: {err}");
            return;
        }
        self.rebuild_history();
    }

    /// The agent drawn in one pane, if the last snapshot has it.
    fn agent_row(&self, pane_id: &str) -> Option<&Agent> {
        self.spaces
            .iter()
            .flat_map(|space| space.agents())
            .find(|agent| agent.pane_id == pane_id)
    }

    /// One space: its status marker and name. A space row is the container for
    /// its agents, so it never carries the selection highlight itself.
    ///
    /// A right click opens the same two entries the server offers on a space:
    /// rename and close. Rename edits the label in place, in the row itself.
    fn render_space(&self, space: &Space, cx: &mut Context<Self>) -> AnyElement {
        let id = space.id.clone();
        let rename_editor = if self.renaming.as_ref().is_some_and(|target| {
            matches!(target, RenameTarget::Space { workspace_id }
                if workspace_id.as_str() == space.id.as_str())
        }) {
            self.rename_editor.clone()
        } else {
            None
        };
        let panel = cx.entity();
        let label = space.label.clone();

        let title: AnyElement = if let Some(editor) = rename_editor {
            let confirm_panel = panel.clone();
            let cancel_panel = panel.clone();
            // The label stays in place, transparent, so the row keeps its size;
            // the editor is painted over the same box. An editor that has to lay
            // itself out inside a fixed-height flex slot renders blank here, so
            // it is given a full-size overlay instead.
            div()
                .id(ElementId::Name(SharedString::from(format!(
                    "agent-space-rename-{}",
                    space.id
                ))))
                .relative()
                .flex_1()
                .h_6()
                // Clicking into the label being edited must not also count as
                // clicking the row, which would switch the space.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    Label::new(label)
                        .size(SPACE_LABEL_SIZE)
                        .weight(FontWeight::BOLD)
                        .single_line()
                        .alpha(0.),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .child(editor)
                        .on_action(move |_: &menu::Confirm, window, cx| {
                            let _ = confirm_panel
                                .update(cx, |panel, cx| panel.finish_renaming(true, window, cx));
                        })
                        .on_action(move |_: &menu::Cancel, window, cx| {
                            let _ = cancel_panel
                                .update(cx, |panel, cx| panel.finish_renaming(false, window, cx));
                        }),
                )
                .into_any_element()
        } else {
            Label::new(label)
                .size(SPACE_LABEL_SIZE)
                .weight(FontWeight::BOLD)
                .into_any_element()
        };

        let row_id = SharedString::from(format!("agent-space-{}", space.id));
        row_container(ElementId::Name(row_id.clone()), px(0.0), false, cx)
            .group(row_id.clone())
            .child(
                h_flex()
                    .relative()
                    .w_full()
                    .gap_1p5()
                    .child(space_icon_slot())
                    .child(h_flex().flex_1().min_w_0().h_6().child(title))
                    // Same affordance as the history rows: the actions appear
                    // on hover at the row's right edge instead of behind a
                    // context menu.
                    .child(
                        h_flex()
                            .absolute()
                            .right_0()
                            .top_0()
                            .bottom_0()
                            .items_center()
                            .gap(ROW_ACTION_GAP)
                            .px(ROW_ACTION_SIDE_PADDING)
                            .bg(cx.theme().colors().ghost_element_hover)
                            .visible_on_hover(row_id.clone())
                            .child(
                                IconButton::new(
                                    ElementId::Name(SharedString::from(format!(
                                        "agent-space-new-tab-button-{}",
                                        space.id
                                    ))),
                                    IconName::Plus,
                                )
                                .icon_size(IconSize::Small)
                                .icon_color(Color::Muted)
                                .tooltip(move |_, cx| {
                                    Tooltip::simple(localization::localized_str!("New Tab"), cx)
                                })
                                .on_click({
                                    let panel = panel.clone();
                                    let workspace_id = space.id.clone();
                                    move |_, _, cx| {
                                        let _ = panel.update(cx, |panel, cx| {
                                            panel.create_tab_in_space(workspace_id.clone(), cx);
                                        });
                                    }
                                }),
                            )
                            .child(
                                IconButton::new(
                                    ElementId::Name(SharedString::from(format!(
                                        "agent-space-rename-button-{}",
                                        space.id
                                    ))),
                                    IconName::Pencil,
                                )
                                .icon_size(IconSize::Small)
                                .icon_color(Color::Muted)
                                .tooltip(move |_, cx| {
                                    Tooltip::simple(localization::localized_str!("Rename"), cx)
                                })
                                .on_click({
                                    let panel = panel.clone();
                                    let target = space.id.clone();
                                    move |_, window, cx| {
                                        let _ = panel.update(cx, |panel, cx| {
                                            panel.begin_rename(
                                                RenameTarget::Space {
                                                    workspace_id: target.clone(),
                                                },
                                                window,
                                                cx,
                                            );
                                        });
                                    }
                                }),
                            )
                            .child(
                                IconButton::new(
                                    ElementId::Name(SharedString::from(format!(
                                        "agent-space-close-button-{}",
                                        space.id
                                    ))),
                                    IconName::Close,
                                )
                                .icon_size(IconSize::Small)
                                .icon_color(Color::Muted)
                                .tooltip(move |_, cx| {
                                    Tooltip::simple(localization::localized_str!("Close"), cx)
                                })
                                .on_click({
                                    let panel = panel.clone();
                                    let target = space.id.clone();
                                    move |_, _, cx| {
                                        let _ = panel.update(cx, |panel, cx| {
                                            panel.close_space(target.clone(), cx);
                                        });
                                    }
                                }),
                            ),
                    ),
            )
            .on_click({
                let panel = panel.clone();
                move |_, window, cx| {
                    let _ = panel.update(cx, |panel, cx| {
                        panel.focus_space(id.clone(), window, cx);
                    });
                }
            })
            .into_any_element()
    }

    /// One agent, drawn one level under the space it works in. Only this row
    /// carries the selection highlight: the space above it is a heading.
    ///
    /// The row renames in place the way a space and a history row do: the
    /// pencil on the right opens an editor over the label.
    fn render_agent_row(&self, agent: &Agent, cx: &mut Context<Self>) -> AnyElement {
        let pane_id = agent.pane_id.clone();
        // A claimed row owns the highlight, so the one that was lit from the
        // previous snapshot goes dark on this frame instead of a second later.
        let focused = match self.pending_agent.as_ref() {
            Some(pending) => pending.target == agent.pane_id,
            None => agent.focused,
        };
        let panel = cx.entity();
        let (marker, marker_color) = status_marker(agent.status);
        let renaming = self.agent_renaming.as_deref() == Some(agent.pane_id.as_str());
        let editor = if renaming {
            self.agent_rename_editor.clone()
        } else {
            None
        };

        let title: AnyElement = if let Some(editor) = editor {
            let confirm_panel = panel.clone();
            let cancel_panel = panel.clone();
            div()
                .id(ElementId::Name(SharedString::from(format!(
                    "agent-rename-{}",
                    agent.pane_id
                ))))
                .relative()
                .flex_1()
                .h_6()
                // Clicking into the editor must not also count as clicking the
                // row, which would focus the agent.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .child(editor)
                        .on_action(move |_: &menu::Confirm, window, cx| {
                            let _ = confirm_panel.update(cx, |panel, cx| {
                                panel.finish_agent_rename(true, window, cx)
                            });
                        })
                        .on_action(move |_: &menu::Cancel, window, cx| {
                            let _ = cancel_panel.update(cx, |panel, cx| {
                                panel.finish_agent_rename(false, window, cx)
                            });
                        }),
                )
                .into_any_element()
        } else {
            // An agent name is user-written, so it can outgrow the panel. The
            // row keeps one line and truncates with an ellipsis; the hover card
            // carries the full name, the same way a history row carries a long
            // session title. The rename editor starts from this same string, so
            // a name the user wrote is shown exactly as stored and confirming
            // without typing changes nothing.
            let display_name = client::display_name(&agent.pane_id, &agent.name).to_owned();
            h_flex()
                .id(ElementId::Name(SharedString::from(format!(
                    "agent-title-{}",
                    agent.id
                ))))
                .flex_1()
                .min_w_0()
                .h_6()
                .child(Label::new(display_name.clone()).single_line().truncate())
                .tooltip(Tooltip::text(display_name))
                .into_any_element()
        };

        let row_id = SharedString::from(format!("agent-row-{}", agent.id));
        let rename_panel = panel.clone();
        let close_panel = panel.clone();
        row_container(ElementId::Name(row_id.clone()), AGENT_INDENT, focused, cx)
            .group(row_id.clone())
            .child(
                h_flex()
                    .relative()
                    .w_full()
                    .gap_1p5()
                    // The bell sits at the row's leading edge, before the state
                    // marker, so the eye lands on it before reading the row.
                    .when(self.agent_needs_attention(&agent.pane_id), |this| {
                        this.child(
                            Icon::new(IconName::BellRing)
                                .size(IconSize::Small)
                                .color(Color::Warning),
                        )
                    })
                    .child(status_slot(marker, marker_color))
                    .when(!agent.kind.is_empty(), |this| {
                        this.child(
                            Icon::new(agent_display::agent_icon(&agent.kind))
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                    })
                    .child(title)
                    .when(!renaming, |this| {
                        this.child(
                            h_flex()
                                .absolute()
                                .right_0()
                                .top_0()
                                .bottom_0()
                                .items_center()
                                .gap(ROW_ACTION_GAP)
                                .px(ROW_ACTION_SIDE_PADDING)
                                .bg(cx.theme().colors().ghost_element_hover)
                                .visible_on_hover(row_id.clone())
                                .child(
                                    IconButton::new(
                                        ElementId::Name(SharedString::from(format!(
                                            "agent-rename-button-{}",
                                            agent.pane_id
                                        ))),
                                        IconName::Pencil,
                                    )
                                    .icon_size(IconSize::Small)
                                    .icon_color(Color::Muted)
                                    .tooltip(move |_, cx| {
                                        Tooltip::simple(localization::localized_str!("Rename"), cx)
                                    })
                                    .on_click({
                                        let panel = rename_panel;
                                        let target = agent.pane_id.clone();
                                        move |_, window, cx| {
                                            let _ = panel.update(cx, |panel, cx| {
                                                panel.begin_agent_rename(&target, window, cx);
                                            });
                                        }
                                    }),
                                )
                                .child(
                                    IconButton::new(
                                        ElementId::Name(SharedString::from(format!(
                                            "agent-close-button-{}",
                                            agent.pane_id
                                        ))),
                                        IconName::Close,
                                    )
                                    .icon_size(IconSize::Small)
                                    .icon_color(Color::Muted)
                                    .tooltip(move |_, cx| {
                                        Tooltip::simple(localization::localized_str!("Close"), cx)
                                    })
                                    .on_click({
                                        let panel = close_panel;
                                        let target = agent.pane_id.clone();
                                        move |_, _, cx| {
                                            let _ = panel.update(cx, |panel, cx| {
                                                panel.close_agent(target.clone(), cx);
                                            });
                                        }
                                    }),
                                ),
                        )
                    }),
            )
            .on_click(move |_, window, cx| {
                let _ = panel.update(cx, |panel, cx| {
                    panel.focus_agent(pane_id.clone(), window, cx)
                });
            })
            .into_any_element()
    }

    /// One tab with no agent, drawn at the same level as the agent rows. It
    /// renames in place through the shared editor and closes the whole tab.
    fn render_terminal_row(&self, terminal: &TerminalEntry, cx: &mut Context<Self>) -> AnyElement {
        let tab_id = terminal.tab_id.clone();
        let panel = cx.entity();
        let (marker, marker_color) = status_marker(terminal.status);
        let renaming = self.renaming.as_ref().is_some_and(|target| {
            matches!(target, RenameTarget::Tab { tab_id }
                if tab_id.as_str() == terminal.tab_id.as_str())
        });
        let editor = if renaming {
            self.rename_editor.clone()
        } else {
            None
        };
        let label = localization::format_message("Terminal-{}", &[("0", terminal.label.clone())]);

        let title: AnyElement = if let Some(editor) = editor {
            let confirm_panel = panel.clone();
            let cancel_panel = panel.clone();
            div()
                .id(ElementId::Name(SharedString::from(format!(
                    "agent-terminal-rename-{}",
                    terminal.tab_id
                ))))
                .relative()
                .flex_1()
                .h_6()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .child(editor)
                        .on_action(move |_: &menu::Confirm, window, cx| {
                            let _ = confirm_panel
                                .update(cx, |panel, cx| panel.finish_renaming(true, window, cx));
                        })
                        .on_action(move |_: &menu::Cancel, window, cx| {
                            let _ = cancel_panel
                                .update(cx, |panel, cx| panel.finish_renaming(false, window, cx));
                        }),
                )
                .into_any_element()
        } else {
            h_flex()
                .id(ElementId::Name(SharedString::from(format!(
                    "agent-terminal-title-{}",
                    terminal.tab_id
                ))))
                .flex_1()
                .min_w_0()
                .h_6()
                .child(Label::new(label.clone()).single_line().truncate())
                .tooltip(Tooltip::text(label))
                .into_any_element()
        };

        let row_id = SharedString::from(format!("agent-terminal-row-{}", terminal.tab_id));
        let rename_panel = panel.clone();
        let close_panel = panel.clone();
        row_container(
            ElementId::Name(row_id.clone()),
            AGENT_INDENT,
            terminal.focused,
            cx,
        )
        .group(row_id.clone())
        .child(
            h_flex()
                .relative()
                .w_full()
                .gap_1p5()
                .child(status_slot(marker, marker_color))
                .child(terminal_icon())
                .child(title)
                .when(!renaming, |this| {
                    this.child(
                        h_flex()
                            .absolute()
                            .right_0()
                            .top_0()
                            .bottom_0()
                            .items_center()
                            .gap(ROW_ACTION_GAP)
                            .px(ROW_ACTION_SIDE_PADDING)
                            .bg(cx.theme().colors().ghost_element_hover)
                            .visible_on_hover(row_id.clone())
                            .child(
                                IconButton::new(
                                    ElementId::Name(SharedString::from(format!(
                                        "agent-terminal-rename-button-{}",
                                        terminal.tab_id
                                    ))),
                                    IconName::Pencil,
                                )
                                .icon_size(IconSize::Small)
                                .icon_color(Color::Muted)
                                .tooltip(move |_, cx| {
                                    Tooltip::simple(localization::localized_str!("Rename"), cx)
                                })
                                .on_click({
                                    let panel = rename_panel;
                                    let tab_id = terminal.tab_id.clone();
                                    move |_, window, cx| {
                                        let _ = panel.update(cx, |panel, cx| {
                                            panel.begin_rename(
                                                RenameTarget::Tab {
                                                    tab_id: tab_id.clone(),
                                                },
                                                window,
                                                cx,
                                            );
                                        });
                                    }
                                }),
                            )
                            .child(
                                IconButton::new(
                                    ElementId::Name(SharedString::from(format!(
                                        "agent-terminal-close-button-{}",
                                        terminal.tab_id
                                    ))),
                                    IconName::Close,
                                )
                                .icon_size(IconSize::Small)
                                .icon_color(Color::Muted)
                                .tooltip(move |_, cx| {
                                    Tooltip::simple(localization::localized_str!("Close"), cx)
                                })
                                .on_click({
                                    let panel = close_panel;
                                    let tab_id = terminal.tab_id.clone();
                                    move |_, _, cx| {
                                        let _ = panel.update(cx, |panel, cx| {
                                            panel.close_tab_entry(tab_id.clone(), cx);
                                        });
                                    }
                                }),
                            ),
                    )
                }),
        )
        .on_click(move |_, window, cx| {
            let _ = panel.update(cx, |panel, cx| {
                panel.focus_tab_entry(tab_id.clone(), window, cx)
            });
        })
        .into_any_element()
    }

    /// Whether this agent's row should wear the attention bell.
    ///
    /// Kept separate from the status marker: the marker describes what the
    /// server reports now, while the bell says the row has not been opened
    /// since its last transition.
    fn agent_needs_attention(&self, pane_id: &str) -> bool {
        #[cfg(target_env = "ohos")]
        {
            self.attention_agents.contains(pane_id)
        }
        #[cfg(not(target_env = "ohos"))]
        {
            let _ = pane_id;
            false
        }
    }

    // ------------------------------------------------------------------
    // History sessions (design doc §5–§7)
    // ------------------------------------------------------------------

    /// Keeps the "which sessions are already open" bookkeeping the history view
    /// filters on. Runs on every status refresh, does no I/O, and reports
    /// whether anything the history view depends on actually moved.
    ///
    /// Only the open set matters: group names come from the session's own
    /// folder, so a space being created, closed or renamed does not change any
    /// group header.
    fn refresh_open_sessions(&mut self, snapshot: &Snapshot) -> bool {
        let reported: Vec<(String, String)> = snapshot
            .spaces
            .iter()
            .flat_map(|space| {
                space
                    .agents()
                    .filter_map(|agent| agent.agent_session.clone())
            })
            .collect();
        let live_panes: Vec<&str> = snapshot
            .spaces
            .iter()
            .flat_map(|space| space.agents().map(|agent| agent.pane_id.as_str()))
            .collect();
        // Keep the optimism only while it can still come true: drop it once the
        // session is reported, and also once its pane is gone from the list —
        // a launch that died before its first report must not hide the history
        // row for the rest of the session.
        self.optimistic_open_sessions.retain(|entry| {
            let reported_now = reported
                .iter()
                .any(|(agent, value)| agent == &entry.agent && value == &entry.session);
            let pane_lives = live_panes.iter().any(|pane_id| *pane_id == entry.pane_id);
            !reported_now && pane_lives
        });
        let mut open_sessions = reported;
        for entry in &self.optimistic_open_sessions {
            let pair = (entry.agent.clone(), entry.session.clone());
            if !open_sessions.contains(&pair) {
                open_sessions.push(pair);
            }
        }
        let changed = open_sessions != self.last_open_sessions;
        self.last_open_sessions = open_sessions;
        changed
    }

    /// Pulls the history list once.
    ///
    /// This is a separate endpoint from the once-a-second status poll and is
    /// deliberately not polled: the list only changes when an agent writes a
    /// session file, not while the panel sits open. The scan itself is cheap on
    /// the daemon side (an indexed stat walk unless a file changed).
    fn refresh_history(&mut self, cx: &mut Context<Self>) {
        if self.history_loading
            || cmd_client::agent_control().is_none()
            || !AgentPanelSettings::get_global(cx).show_history
        {
            return;
        }
        self.history_loading = true;
        cx.spawn(async move |this, cx| {
            let scan = cx
                .background_spawn(async { client::fetch_sessions() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.history_loading = false;
                this.apply_history_scan(scan, cx);
            });
        })
        .detach();
    }

    /// Drops the history view when the endpoint is gone. The rows describe
    /// sessions on the other side of a connection that no longer exists, and
    /// every one of them would fail to open, so they are removed rather than
    /// left as a dead list. A later successful refresh primes it again.
    fn clear_history(&mut self) {
        if self.history.is_some() || !self.last_sessions.is_empty() {
            self.history = None;
            self.last_sessions.clear();
        }
        self.history_loading = false;
        self.opening = None;
    }

    /// Applies one scan answer. Runs only when a scan actually landed; every
    /// other refresh keeps the previous view.
    fn apply_history_scan(
        &mut self,
        scan: Result<Vec<controller::RawSession>, ClientError>,
        cx: &mut Context<Self>,
    ) {
        match scan {
            Ok(list) => {
                self.last_sessions = list;
                self.sessions_failed = false;
                self.rebuild_history();
            }
            Err(err) => {
                if !self.sessions_failed {
                    log::warn!("agent panel: session scan failed: {err}");
                }
                self.sessions_failed = true;
            }
        }
        cx.notify();
    }

    /// Rebuilds the view from the cached scan plus current state. Called after
    /// a scan and after every pin/archive/rename, so the row moves instantly.
    fn rebuild_history(&mut self) {
        let view = self
            .session_service
            .history(self.last_sessions.clone(), &self.last_open_sessions);
        self.history = Some(view);
    }

    /// Opens one history session in a fresh space (creating it at the
    /// session's root first when needed). A session whose store never recorded a
    /// root is sent without one, and the server picks the directory itself.
    ///
    /// `agent.start` succeeding does not mean the CLI actually restored the
    /// session (a corrupt store only shows inside the TUI), so the spawn is
    /// followed by a short watch: if the agent does not report that session
    /// within ten seconds, the user gets a toast instead of silence.
    fn open_history_session(&mut self, key: SessionKey, cx: &mut Context<Self>) {
        // One session is opened at a time. A second click while that open is in
        // flight would create another space and start the same session twice.
        if self.opening.is_some() {
            return;
        }
        let Some(view) = self.history.as_ref() else {
            return;
        };
        let Some(entry) = view.find(&key).cloned() else {
            return;
        };
        // Which agents can resume is the server's call: it owns the per-agent
        // resume command and answers `resume_unsupported` for the rest.
        let kind = key.agent.clone();
        self.opening = Some(key.clone());
        let opened_key = (key.agent.clone(), key.session_id.clone());
        cx.notify();

        let request = controller::OpenSessionRequest {
            workspace_root: entry.workspace_root.as_ref().map(PathBuf::from),
            agent_kind: kind,
            session_id: key.session_id.clone(),
        };
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_spawn(async move { controller::HerdrController.open_session(request) })
                .await;
            match opened {
                Ok(opened) => {
                    // The server owns the start state. It reports
                    // `launch_pending` until the agent reaches its prompt, and
                    // drops the agent from the list once its own deadline
                    // passes. The panel follows that instead of timing the start
                    // itself: a slow CLI start is not a failed resume, and the
                    // server already knows how long to wait.
                    let watched_pane = opened.pane_id.clone();
                    let started_at = Instant::now();
                    let mut failed = false;
                    loop {
                        if started_at.elapsed() > START_WATCH_LIMIT {
                            // Only a server that never answers back can get
                            // here; its own deadline is well inside this one.
                            failed = true;
                            break;
                        }
                        cx.background_executor().timer(START_POLL_INTERVAL).await;
                        let snapshot = cx.background_spawn(async { client::fetch() }).await;
                        let Ok(snapshot) = snapshot else {
                            // No endpoint: the refresh loop is already tearing
                            // the history view down, so stop watching.
                            break;
                        };
                        let agent = snapshot
                            .spaces
                            .iter()
                            .flat_map(|space| space.agents())
                            .find(|agent| agent.pane_id == watched_pane);
                        match agent {
                            // The only success signal the server reports.
                            Some(agent) if agent.interactive_ready => break,
                            // Still starting, by the server's own clock.
                            Some(agent) if agent.launch_pending => continue,
                            // Present but no longer managed (a restored
                            // session, for instance): nothing left to follow.
                            Some(_) => break,
                            // The server gave up on this launch and released the
                            // name, which is how it reports a failed start.
                            None => {
                                failed = true;
                                break;
                            }
                        }
                    }
                    let _ = this.update(cx, |this, cx| {
                        this.opening = None;
                        if !failed {
                            // Hide the row now: the next status poll would only
                            // do it a moment later, and a click in between used
                            // to start the same session a second time. The entry
                            // follows the pane, so it is dropped as soon as that
                            // pane stops being reported.
                            let entry = OptimisticOpenSession {
                                agent: opened_key.0.clone(),
                                session: opened_key.1.clone(),
                                pane_id: watched_pane.clone(),
                            };
                            if !this
                                .optimistic_open_sessions
                                .iter()
                                .any(|open| open.pane_id == entry.pane_id)
                            {
                                this.optimistic_open_sessions.push(entry);
                            }
                            if !this.last_open_sessions.contains(&opened_key) {
                                this.last_open_sessions.push(opened_key.clone());
                            }
                            this.rebuild_history();
                        }
                        if failed {
                            log::warn!(
                                "agent panel: session in pane {watched_pane} never became ready"
                            );
                            this.show_history_toast(
                                localization::localized_str!("Session could not be resumed"),
                                None,
                                cx,
                            );
                        }
                        // Focus the new agent and bring the terminal forward.
                        this.pending_agent = Some(PendingFocus {
                            target: opened.pane_id.clone(),
                            at: Instant::now(),
                        });
                    });
                }
                Err(err) => {
                    log::warn!("agent panel: opening a history session failed: {err}");
                    let _ = this.update(cx, |this, cx| {
                        this.opening = None;
                        this.show_history_toast(
                            &format!(
                                "{}: {err}",
                                localization::localized_str!("Failed to open session")
                            ),
                            None,
                            cx,
                        );
                    });
                }
            }
        })
        .detach();
    }

    fn toggle_history_pin(&mut self, key: SessionKey, pinned: bool, cx: &mut Context<Self>) {
        if let Err(err) = self.session_service.pin(&key, pinned) {
            log::error!("agent panel: cannot pin session: {err}");
            self.show_history_toast(
                localization::localized_str!("Failed to pin session"),
                None,
                cx,
            );
            return;
        }
        self.rebuild_history();
        cx.notify();
    }

    fn archive_history_session(&mut self, key: SessionKey, archived: bool, cx: &mut Context<Self>) {
        if let Err(err) = self.session_service.archive(&key, archived) {
            log::error!("agent panel: cannot archive session: {err}");
            self.show_history_toast(
                localization::localized_str!("Failed to archive session"),
                None,
                cx,
            );
            return;
        }
        self.rebuild_history();
        let message = if archived {
            localization::localized_str!("Moved to archived")
        } else {
            localization::localized_str!("Restored from archived")
        };
        self.show_history_toast(message, None, cx);
        cx.notify();
    }

    fn begin_history_rename(
        &mut self,
        key: SessionKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view) = self.history.as_ref() else {
            return;
        };
        let Some(entry) = view.find(&key) else {
            return;
        };
        let title = entry.title.clone();

        let editor = cx.new(|cx| Editor::single_line(window, cx));
        let subscription = cx.subscribe_in(&editor, window, {
            let editor = editor.clone();
            move |_this, _, event, window, cx| {
                if let editor::EditorEvent::Blurred = event {
                    let editor = editor.clone();
                    cx.defer_in(window, move |this, window, cx| {
                        let still_current = this
                            .history_rename_editor
                            .as_ref()
                            .is_some_and(|current| current == &editor);
                        if still_current && !editor.focus_handle(cx).is_focused(window) {
                            this.finish_history_rename(false, window, cx);
                        }
                    });
                }
            }
        });
        self.history_renaming = Some(key);
        self.history_rename_editor = Some(editor.clone());
        self.history_rename_subscription = Some(subscription);
        editor.update(cx, |editor, cx| {
            editor.set_text(title, window, cx);
            editor.select_all(&SelectAll, window, cx);
            editor.focus_handle(cx).focus(window, cx);
        });
        cx.notify();
    }

    fn finish_history_rename(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.history_rename_editor.take() else {
            return;
        };
        self.history_rename_subscription = None;
        let Some(key) = self.history_renaming.take() else {
            return;
        };
        if save {
            let title = editor.read(cx).text(cx).trim().to_string();
            if !title.is_empty() {
                if let Err(err) = self.session_service.rename(&key, Some(title.clone())) {
                    log::error!("agent panel: cannot rename session: {err}");
                } else {
                    self.rebuild_history();
                }
            }
        }
        cx.notify();
        self.focus_handle.focus(window, cx);
    }

    /// One status toast from the history view. The panel shares the
    /// workspace's single toast slot with the agent notifications.
    fn show_history_toast(&mut self, text: &str, _cx_kind: Option<()>, cx: &mut Context<Self>) {
        #[cfg(target_env = "ohos")]
        {
            let Some(workspace) = self.workspace.upgrade() else {
                return;
            };
            let toast =
                StatusToast::new(text.to_owned(), cx, |this, _cx| this.dismiss_button(true));
            workspace.update(cx, |workspace, cx| {
                workspace.toggle_status_toast(toast, cx);
            });
        }
        #[cfg(not(target_env = "ohos"))]
        {
            log::info!("agent panel: {text}");
        }
    }

    /// Deletes one session from the agent's own store and from the list.
    ///
    /// The daemon does the unlinking: an app process gets `EPERM` removing a
    /// file from the agent's store. The row only disappears once the daemon
    /// confirms it, so a refused delete leaves the list honest.
    ///
    /// The path comes from the row that was clicked rather than from a lookup
    /// in the last scan: a scan that landed between the render and the click
    /// would otherwise make the button do nothing at all.
    fn delete_history_session(
        &mut self,
        key: SessionKey,
        source_path: String,
        cx: &mut Context<Self>,
    ) {
        let agent = key.agent.clone();
        cx.spawn(async move |this, cx| {
            let deleted = cx
                .background_spawn(async move { client::delete_session(&agent, &source_path) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match deleted {
                    Ok(()) => {
                        this.last_sessions.retain(|session| {
                            !(session.agent == key.agent && session.session_id == key.session_id)
                        });
                        if let Err(error) = this.session_service.forget(&key) {
                            log::warn!(
                                "agent panel: dropping deleted session state failed: {error}"
                            );
                        }
                        this.rebuild_history();
                        this.show_history_toast(
                            localization::localized_str!("Session deleted"),
                            None,
                            cx,
                        );
                    }
                    Err(error) => {
                        log::error!("agent panel: deleting session failed: {error}");
                        this.show_history_toast(
                            localization::localized_str!("Failed to delete session"),
                            None,
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The history area: separator, groups, rows. Rendered under the tree of
    /// open spaces inside the same scroll region.
    fn render_history(&mut self, cx: &mut Context<Self>) -> AnyElement {
        // The settings page can take the whole history view away. Checked before
        // the cached view so a stale scan cannot draw after the switch is off.
        if !AgentPanelSettings::get_global(cx).show_history {
            return div().into_any_element();
        }
        // Cloned so the per-group renderers can take `&mut self`.
        let Some(view) = self.history.clone() else {
            // No scan has landed yet. A failure is the only thing worth saying
            // here: returning early skips the per-tree blocks below, so the
            // message cannot be emitted from down there.
            if self.sessions_failed {
                return v_flex()
                    .w_full()
                    .pt_3()
                    .border_t_1()
                    .border_color(cx.theme().colors().border)
                    .child(
                        Label::new(localization::localized_str!(
                            "History could not be loaded - retrying"
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    )
                    .into_any_element();
            }
            return div().into_any_element();
        };

        // Two trees: "History" (pinned, open spaces, and folders that are not
        // open) and "Archived", which is a sibling section, not a group inside
        // the first one.
        let mut history_blocks: Vec<AnyElement> = Vec::new();
        if !view.pinned.is_empty() {
            history_blocks.push(self.render_history_group(
                "pinned",
                localization::localized_str!("Pinned"),
                &view.pinned,
                false,
                cx,
            ));
        }
        for (key, label, sessions) in &view.groups {
            history_blocks.push(self.render_history_group(
                &format!("folder:{key}"),
                label,
                sessions,
                false,
                cx,
            ));
        }

        let mut archived_blocks: Vec<AnyElement> = Vec::new();
        for (key, label, sessions) in &view.archived {
            archived_blocks.push(self.render_history_group(
                &format!("archived:{key}"),
                label,
                sessions,
                true,
                cx,
            ));
        }

        let history_ids = history_group_ids(&view);
        let archived_ids = archived_group_ids(&view);
        let history_collapsed = !history_ids.is_empty()
            && history_ids
                .iter()
                .all(|id| !self.expanded_history_groups.contains(id));
        let archived_collapsed = !archived_ids.is_empty()
            && archived_ids
                .iter()
                .all(|id| !self.expanded_history_groups.contains(id));
        let history_section = self.render_history_section(
            localization::localized_str!("History"),
            history_collapsed,
            false,
            cx,
        );
        let has_archived = !view.archived.is_empty();
        let archived_section = has_archived.then(|| {
            self.render_history_section(
                localization::localized_str!("Archived"),
                archived_collapsed,
                true,
                cx,
            )
        });

        v_flex()
            .w_full()
            // One label line of air below the footer row.
            .pt(HISTORY_TOP_GAP)
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .child(history_section)
            .children(history_blocks)
            .when(has_archived, |this| {
                this.child(
                    v_flex()
                        .w_full()
                        .mt_2()
                        .pt_2()
                        .border_t_1()
                        .border_color(cx.theme().colors().border)
                        .child(archived_section.unwrap_or_else(|| div().into_any_element()))
                        .children(archived_blocks),
                )
            })
            .into_any_element()
    }

    /// Section header for one of the two history trees: the label on the left,
    /// and on the right a chevron that expands or collapses every group at
    /// once — the same plain chevron the diff view puts next to a file, rather
    /// than a bordered button.
    fn render_history_section(
        &mut self,
        label: &'static str,
        collapsed: bool,
        archived: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = cx.entity();
        h_flex()
            .w_full()
            .px_2()
            .pb_1()
            .justify_between()
            .child(
                Label::new(label)
                    .size(LabelSize::Small)
                    .weight(FontWeight::BOLD)
                    .color(Color::Muted),
            )
            .child(
                h_flex()
                    .id(ElementId::Name(SharedString::from(format!(
                        "history-collapse-{}",
                        if archived { "archived" } else { "history" }
                    ))))
                    .cursor_pointer()
                    .tooltip(move |_, cx| {
                        Tooltip::simple(
                            if collapsed {
                                localization::localized_str!("Expand all")
                            } else {
                                localization::localized_str!("Collapse all")
                            },
                            cx,
                        )
                    })
                    .on_click(move |_, _, cx| {
                        let _ = panel.update(cx, |panel, cx| {
                            panel.toggle_all_history_groups(archived, cx);
                        });
                    })
                    .child(
                        // Expanded shows the "collapse" glyph, collapsed shows
                        // the "expand" one — the same pair the search results
                        // and the solo diff view use for their columns.
                        Icon::new(if collapsed {
                            IconName::ChevronUpDown
                        } else {
                            IconName::ChevronDownUp
                        })
                        .size(IconSize::Small)
                        .color(Color::Muted),
                    ),
            )
            .into_any_element()
    }

    /// Expands or collapses every group of one tree, so a long list does not
    /// have to be opened one group at a time.
    fn toggle_all_history_groups(&mut self, archived: bool, cx: &mut Context<Self>) {
        let Some(view) = self.history.clone() else {
            return;
        };
        let ids = if archived {
            archived_group_ids(&view)
        } else {
            history_group_ids(&view)
        };
        let all_collapsed = !ids.is_empty()
            && ids
                .iter()
                .all(|id| !self.expanded_history_groups.contains(id));
        for id in ids {
            if all_collapsed {
                self.expanded_history_groups.insert(id);
            } else {
                self.expanded_history_groups.remove(&id);
            }
        }
        if all_collapsed {
            // Expanding means the user is about to read history, so this is
            // when the list is refreshed — the same rule as opening one group.
            self.refresh_history(cx);
        }
        cx.notify();
    }

    /// One collapsible group header plus its session rows.
    fn render_history_group(
        &mut self,
        group_id: &str,
        label: &str,
        sessions: &[session_service::SessionEntry],
        archived: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let collapsed = !self.expanded_history_groups.contains(group_id);
        let mut block = v_flex().w_full();
        block = block.child(
            row_container(
                ElementId::Name(SharedString::from(format!("history-group-{group_id}"))),
                px(0.0),
                false,
                cx,
            )
            .on_click({
                let group_id = group_id.to_owned();
                let panel = cx.entity();
                move |_, _, cx| {
                    let _ = panel.update(cx, |panel, cx| {
                        // Groups start collapsed, so the first click expands.
                        // Expanding means the user is looking at history now,
                        // which is when the list is refreshed.
                        if !panel.expanded_history_groups.remove(&group_id) {
                            panel.expanded_history_groups.insert(group_id.clone());
                            panel.refresh_history(cx);
                        }
                    });
                }
            })
            .child(
                h_flex()
                    .w_full()
                    .gap_1p5()
                    .child(
                        h_flex().min_w(STATUS_SLOT_SIZE).justify_center().child(
                            Icon::new(if collapsed {
                                IconName::Folder
                            } else {
                                IconName::FolderOpen
                            })
                            .size(IconSize::Small)
                            .color(Color::Muted),
                        ),
                    )
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                Label::new(label.to_owned())
                                    .size(LabelSize::Small)
                                    .weight(FontWeight::BOLD),
                            )
                            .child(
                                Label::new(sessions.len().to_string())
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                    ),
            ),
        );
        if !collapsed {
            for entry in sessions {
                block = block.child(self.render_history_row(entry, archived, cx));
            }
        }
        block.into_any_element()
    }

    /// One history row: agent icon, title (or the rename editor), relative
    /// time, and the hover actions on the right.
    fn render_history_row(
        &mut self,
        entry: &session_service::SessionEntry,
        archived: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = entry.key.clone();
        let opening = self.opening.as_ref().is_some_and(|opening| *opening == key);
        let renaming = self
            .history_renaming
            .as_ref()
            .is_some_and(|renaming| *renaming == key);
        let panel = cx.entity();
        let click_key = key.clone();
        let pin_key = key.clone();
        let archive_key = key.clone();
        let rename_key = key.clone();
        let delete_key = key.clone();
        let delete_path = entry.source_path.clone();
        let editor = if renaming {
            self.history_rename_editor.clone()
        } else {
            None
        };

        let title: AnyElement = if let Some(editor) = editor {
            let confirm_panel = panel.clone();
            let cancel_panel = panel.clone();
            div()
                .id(ElementId::Name(SharedString::from(format!(
                    "history-rename-{}:{}",
                    key.agent, key.session_id
                ))))
                .relative()
                .flex_1()
                .h_6()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .child(editor)
                        .on_action(move |_: &menu::Confirm, window, cx| {
                            let _ = confirm_panel.update(cx, |panel, cx| {
                                panel.finish_history_rename(true, window, cx)
                            });
                        })
                        .on_action(move |_: &menu::Cancel, window, cx| {
                            let _ = cancel_panel.update(cx, |panel, cx| {
                                panel.finish_history_rename(false, window, cx)
                            });
                        }),
                )
                .into_any_element()
        } else {
            let mut label = Label::new(entry.title.clone())
                .size(LabelSize::Default)
                .single_line()
                .truncate();
            if archived {
                label = label.color(Color::Muted);
            }
            // Session titles are whole sentences, so the row shows a single
            // truncated line and the hover card carries the full text.
            let full_title = entry.title.clone();
            h_flex()
                .id(ElementId::Name(SharedString::from(format!(
                    "history-title-{}:{}",
                    key.agent, key.session_id
                ))))
                .flex_1()
                .min_w_0()
                .child(label)
                .tooltip(Tooltip::text(full_title.clone()))
                .into_any_element()
        };

        let time_label = relative_history_time(entry.updated_at);
        let (marker, marker_color) = if opening {
            (SharedString::from("◐"), Color::Warning)
        } else {
            (SharedString::from(""), Color::Muted)
        };

        // One icon slot in front of the title, aligned with the space rows: the
        // agent icon normally, and the loading marker while the session opens.
        let leading: AnyElement = if marker.is_empty() {
            history_agent_icon(&key.agent).into_any_element()
        } else {
            Label::new(marker)
                .size(LabelSize::Small)
                .color(marker_color)
                .into_any_element()
        };

        let row_id = SharedString::from(format!("history-row-{}:{}", key.agent, key.session_id));
        let mut row = row_container(ElementId::Name(row_id.clone()), HISTORY_ROW_INDENT, false, cx)
            .group(row_id.clone())
            .when(archived, |row| row.opacity(0.6))
            .child(
                h_flex()
                    .relative()
                    .w_full()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .min_w(STATUS_SLOT_SIZE)
                            .justify_center()
                            .child(leading),
                    )
                    .child(title)
                    // The time sits at the right edge, lined up with the section's
                    // "click to open" hint above the list.
                    .child(
                        h_flex().ml_auto().flex_none().child(
                            Label::new(time_label)
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                    )
                    // The actions float over the row's right edge and cover the end
                    // of the title while the pointer is on the row.
                    .child(
                        h_flex()
                            .absolute()
                            .right_0()
                            .top_0()
                            .bottom_0()
                            .items_center()
                            .gap(ROW_ACTION_GAP)
                            .px(ROW_ACTION_SIDE_PADDING)
                            .bg(cx.theme().colors().ghost_element_hover)
                            .visible_on_hover(row_id.clone())
                            .when(!archived, |this| {
                                this.child({
                                    let pinned_label = if entry.pinned {
                                        localization::localized_str!("Unpin")
                                    } else {
                                        localization::localized_str!("Pin")
                                    };
                                    IconButton::new(
                                        ElementId::Name(SharedString::from(format!(
                                            "history-pin-{}:{}",
                                            key.agent, key.session_id
                                        ))),
                                        if entry.pinned {
                                            IconName::Unpin
                                        } else {
                                            IconName::Pin
                                        },
                                    )
                                    .icon_size(IconSize::Small)
                                    .icon_color(if entry.pinned {
                                        Color::Accent
                                    } else {
                                        Color::Muted
                                    })
                                    .tooltip(move |_, cx| Tooltip::simple(pinned_label, cx))
                                    .on_click({
                                        let panel = panel.clone();
                                        let pinned = entry.pinned;
                                        move |_, _, cx| {
                                            let _ = panel.update(cx, |panel, cx| {
                                                panel.toggle_history_pin(
                                                    pin_key.clone(),
                                                    !pinned,
                                                    cx,
                                                );
                                            });
                                        }
                                    })
                                })
                                .child({
                                    IconButton::new(
                                        ElementId::Name(SharedString::from(format!(
                                            "history-rename-{}:{}",
                                            key.agent, key.session_id
                                        ))),
                                        IconName::Pencil,
                                    )
                                    .icon_size(IconSize::Small)
                                    .icon_color(Color::Muted)
                                    .tooltip(move |_, cx| {
                                        Tooltip::simple(localization::localized_str!("Rename"), cx)
                                    })
                                    .on_click({
                                        let panel = panel.clone();
                                        let windowless_key = rename_key.clone();
                                        move |_, window, cx| {
                                            let _ = panel.update(cx, |panel, cx| {
                                                panel.begin_history_rename(
                                                    windowless_key.clone(),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }
                                    })
                                })
                            })
                            .child({
                                let archive_label = if archived {
                                    localization::localized_str!("Unarchive")
                                } else {
                                    localization::localized_str!("Archive")
                                };
                                IconButton::new(
                                    ElementId::Name(SharedString::from(format!(
                                        "history-archive-{}:{}",
                                        key.agent, key.session_id
                                    ))),
                                    if archived {
                                        IconName::RotateCcw
                                    } else {
                                        IconName::Archive
                                    },
                                )
                                .icon_size(IconSize::Small)
                                .icon_color(Color::Muted)
                                .tooltip(move |_, cx| Tooltip::simple(archive_label, cx))
                                .on_click({
                                    let panel = panel.clone();
                                    let was_archived = archived;
                                    move |_, _, cx| {
                                        let _ = panel.update(cx, |panel, cx| {
                                            panel.archive_history_session(
                                                archive_key.clone(),
                                                !was_archived,
                                                cx,
                                            );
                                        });
                                    }
                                })
                            })
                            .when(entry.deletable, |row| {
                                row.child({
                                    IconButton::new(
                                        ElementId::Name(SharedString::from(format!(
                                            "history-delete-{}:{}",
                                            key.agent, key.session_id
                                        ))),
                                        IconName::Trash,
                                    )
                                    .icon_size(IconSize::Small)
                                    .icon_color(Color::Muted)
                                    .tooltip(move |_, cx| {
                                        Tooltip::simple(localization::localized_str!("Delete"), cx)
                                    })
                                    .on_click({
                                        let panel = panel.clone();
                                        let delete_key = delete_key.clone();
                                        let delete_path = delete_path.clone();
                                        move |_, _, cx| {
                                            let _ = panel.update(cx, |panel, cx| {
                                                panel.delete_history_session(
                                                    delete_key.clone(),
                                                    delete_path.clone(),
                                                    cx,
                                                );
                                            });
                                        }
                                    })
                                })
                            }),
                    ),
            );

        if !renaming {
            let open_key = click_key.clone();
            row = row.on_click(move |_, _, cx| {
                let _ = panel.update(cx, |panel, cx| {
                    panel.open_history_session(open_key.clone(), cx);
                });
            });
        }
        row.into_any_element()
    }

    /// Closes one space and its terminal.
    fn close_space(&self, workspace_id: String, cx: &mut Context<Self>) {
        cx.spawn(async move |_this, cx| {
            if let Err(err) = cx
                .background_spawn(async move { client::close_space(&workspace_id) })
                .await
            {
                log_client_error("close space", err);
            }
        })
        .detach();
    }

    /// Closes the pane one agent occupies. The server ends the agent with its
    /// pane and closes the tab when that pane was the tab's last one; the rest
    /// of the space is left alone.
    fn close_agent(&self, pane_id: String, cx: &mut Context<Self>) {
        cx.spawn(async move |_this, cx| {
            if let Err(err) = cx
                .background_spawn(async move { client::close_agent_pane(&pane_id) })
                .await
            {
                log_client_error("close agent", err);
            }
        })
        .detach();
    }

    /// Creates a tab inside one space. The server names it and focuses it, so
    /// the next refresh is the only thing needed to show the new row.
    fn create_tab_in_space(&self, workspace_id: String, cx: &mut Context<Self>) {
        cx.spawn(async move |_this, cx| {
            if let Err(err) = cx
                .background_spawn(async move { client::create_tab(&workspace_id) })
                .await
            {
                log_client_error("create tab", err);
            }
        })
        .detach();
    }

    /// Brings one tab to the front, revealing the Agent terminal so the switch
    /// is visible.
    fn focus_tab_entry(&mut self, tab_id: String, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_env = "ohos")]
        {
            self.reveal_terminal_on_attach = true;
            let root = space_root_for_tab(&self.spaces, &tab_id);
            self.switch_project_to(root, window, cx);
        }
        self.reveal_agent_terminal(window, cx);
        cx.spawn(async move |_this, cx| {
            if let Err(err) = cx
                .background_spawn(async move { client::focus_tab(&tab_id) })
                .await
            {
                log_client_error("focus tab", err);
            }
        })
        .detach();
    }

    /// Closes one tab, including every pane in it.
    fn close_tab_entry(&self, tab_id: String, cx: &mut Context<Self>) {
        cx.spawn(async move |_this, cx| {
            if let Err(err) = cx
                .background_spawn(async move { client::close_tab(&tab_id) })
                .await
            {
                log_client_error("close tab", err);
            }
        })
        .detach();
    }

    /// Shown in place of the tree while there is no server to read from.
    ///
    /// The server is a separate process the system starts, not a child of the
    /// editor, so nothing here can start it on the user's behalf. The panel
    /// therefore has to name the command to run instead of only reporting that
    /// the tree is missing, and it centres the message so it reads as the state
    /// of the whole panel rather than a stray line at the top.
    ///
    /// The same flag decides whether the Agent terminal should exist: the
    /// failed refresh that sets `unavailable` also turns `wanted` off, so this
    /// message and the closed terminal cannot disagree.
    fn render_disconnected(&self, _cx: &mut Context<Self>) -> AnyElement {
        // One sentence, no heading: there is nothing to name here beyond the
        // command, and the panel is narrow enough that a heading would wrap and
        // push the instruction down. The program name comes from the constant so
        // the text cannot drift from what the panel actually launches.
        let message = localization::format_message(
            "Run \"{}\" in your system terminal to unlock all HiCodeer features.",
            &[("0", AGENT_DAEMON_PROGRAM.to_string())],
        );

        v_flex()
            .size_full()
            .justify_center()
            .items_center()
            .px_3()
            .child(
                // Same type as the Project Panel's empty-state "Open Project"
                // text: the default label size and text colour, not the small
                // muted variant used for secondary metadata.
                Label::new(message)
                    .size(LabelSize::Default)
                    .color(Color::Default)
                    .text_center(),
            )
            .into_any_element()
    }

    /// Footer rows of the panel, top to bottom: New Space, Add Skill, then the
    /// IM Channel shortcut with the temporary mute switch at the far right.
    /// Every row fills the footer's width and styles itself the same way, so all
    /// three read as one family whatever the language's text length.
    fn render_footer_actions(&self, cx: &mut Context<Self>) -> AnyElement {
        let popover = if self.show_add_skill_popover {
            Some(self.render_add_skill_popover(cx).into_any_element())
        } else {
            None
        };
        let colors = cx.theme().colors();
        // The switch is offered only when the selected channel can actually
        // deliver, and it asks through the same check the settings page uses.
        let im_configured = match im_channel::manager::status() {
            Ok(status) => status.configured,
            Err(error) => {
                log::warn!("agent panel: cannot read the IM configuration: {error}");
                false
            }
        };

        v_flex()
            .id("agent-panel-footer")
            .w_full()
            // The same divider a space block draws above itself, so the last
            // space's last tab is closed off from the footer the same way.
            .border_t_1()
            .border_color(colors.border)
            .py_1()
            .gap_0p5()
            .child(
                v_flex()
                    .id("agent-panel-footer-rows")
                    .w_full()
                    .child(
                        h_flex()
                            .id("agent-panel-new-space-row")
                            .w_full()
                            .child(
                                div()
                                    .id("agent-panel-new-space")
                                    .w_full()
                                    .min_w_0()
                                    .py_1()
                                    .pl(ROW_SIDE_PADDING)
                                    .pr(ROW_SIDE_PADDING)
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(transparent_black())
                                    .tab_index(0)
                                    .cursor_pointer()
                                    .hover(|style| style.bg(colors.ghost_element_hover))
                                    .active(|style| style.bg(colors.ghost_element_active))
                                    .focus_visible(|style| {
                                        style.border_color(colors.border_focused)
                                    })
                                    .child(action_content(
                                        IconName::Plus,
                                        localization::localized_str!("New Space"),
                                    ))
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.create_space(cx);
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .id("agent-panel-add-skill-row")
                            .w_full()
                            .child(
                                div()
                                    .id("agent-panel-add-skill")
                                    .w_full()
                                    .min_w_0()
                                    .py_1()
                                    .pl(ROW_SIDE_PADDING)
                                    .pr(ROW_SIDE_PADDING)
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(transparent_black())
                                    .tab_index(0)
                                    .cursor_pointer()
                                    .hover(|style| style.bg(colors.ghost_element_hover))
                                    .active(|style| style.bg(colors.ghost_element_active))
                                    .focus_visible(|style| {
                                        style.border_color(colors.border_focused)
                                    })
                                    .child(action_content(
                                        IconName::Slash,
                                        localization::localized_str!("Add Skill"),
                                    ))
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.copy_add_skill(cx);
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .id("agent-panel-im-channel-row")
                            .w_full()
                            .items_center()
                            .child(
                                div()
                                    .id("agent-panel-im-channel")
                                    .w_full()
                                    .min_w_0()
                                    .py_1()
                                    .pl(ROW_SIDE_PADDING)
                                    .pr(ROW_SIDE_PADDING)
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(transparent_black())
                                    .cursor_pointer()
                                    .hover(|style| style.bg(colors.ghost_element_hover))
                                    .active(|style| style.bg(colors.ghost_element_active))
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .items_center()
                                            .child(action_content(
                                                IconName::Message,
                                                localization::localized_str!("IM Channel"),
                                            ))
                                            .child(div().flex_1())
                                            .when(im_configured, |row| {
                                                row.child(
                                                    div()
                                                        .id("agent-panel-im-mute-tooltip")
                                                        .tooltip(move |_, cx| {
                                                            Tooltip::simple(
                                                                localization::localized_str!(
                                                                    "Temporarily off"
                                                                ),
                                                                cx,
                                                            )
                                                        })
                                                        .child(
                                                            Switch::new(
                                                                "agent-panel-im-mute",
                                                                if self
                                                                    .im_notifications_muted
                                                                {
                                                                    ToggleState::Unselected
                                                                } else {
                                                                    ToggleState::Selected
                                                                },
                                                            )
                                                            .tab_index(0_isize)
                                                            .aria_label(
                                                                localization::localized_str!(
                                                                    "Mute IM notifications"
                                                                ),
                                                            )
                                                            .aria_description(
                                                                localization::localized_str!(
                                                                    "Stops the agent panel from sending notifications to the IM channel until HiCodeer restarts"
                                                                ),
                                                            )
                                                            .on_click(cx.listener(
                                                                |this,
                                                                 state: &ToggleState,
                                                                 _window,
                                                                 cx| {
                                                                    // The switch is inside the
                                                                    // clickable row, so it has to
                                                                    // keep the click for itself.
                                                                    cx.stop_propagation();
                                                                    this.im_notifications_muted =
                                                                        *state
                                                                            == ToggleState::Unselected;
                                                                    cx.notify();
                                                                },
                                                            )),
                                                        ),
                                                )
                                            }),
                                    )
                                    .on_click(cx.listener(|_, _, window, cx| {
                                        window.dispatch_action(
                                            Box::new(zed_actions::OpenSettingsPage {
                                                page: localization::localized_str!(
                                                    "IM Assistant"
                                                )
                                                .to_string(),
                                                target: None,
                                            }),
                                            cx,
                                        );
                                    })),
                            ),
                    ),
            )
            .children(popover)
            .into_any_element()
    }

    /// Header of the panel: the workspace list's heading, pinned above the
    /// scrolling tree. The space creator now lives in the footer. Settings live
    /// in the editor's own settings page, so the panel has no entry of its own.
    fn render_actions(&self, _cx: &mut Context<Self>) -> impl IntoElement + use<> {
        v_flex()
            .id("agent-panel-actions")
            .w_full()
            .py_1()
            .child(
                h_flex()
                    .id("agent-panel-actions-row")
                    .w_full()
                    .pl(ROW_SIDE_PADDING)
                    .pr(ROW_SIDE_PADDING)
                    .child(
                        Label::new(localization::localized_str!("Workspaces"))
                            .size(LabelSize::Default)
                            .weight(FontWeight::BOLD)
                            .color(Color::Muted),
                    ),
            )
    }

    /// Copies the skill instructions to the system clipboard and opens the
    /// helper popover that tells the user where to paste them.
    fn copy_add_skill(&mut self, cx: &mut Context<Self>) {
        let text = format!("{ADD_SKILL_CLIPBOARD_HEADER}\n{HICODEER_SKILL_MD}");
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.show_add_skill_popover = true;
        cx.notify();
    }

    /// The helper popover shown after "add skill" is clicked: a close button,
    /// the paste instruction, and a note that the clipboard was written.
    fn render_add_skill_popover(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let colors = cx.theme().colors();
        v_flex()
            .id("agent-panel-add-skill-popover")
            .w_full()
            .px_1()
            .child(
                v_flex()
                    .elevation_2(cx)
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .px_2()
                            .py_1()
                            .border_b_1()
                            .border_color(colors.border)
                            .child(
                                Label::new(localization::localized_str!("Add Skill"))
                                    .size(LabelSize::Small),
                            )
                            .child(
                                IconButton::new("agent-panel-add-skill-close", IconName::Close)
                                    .icon_size(IconSize::Small)
                                    .icon_color(Color::Muted)
                                    .tooltip(move |_, cx| {
                                        Tooltip::simple(localization::localized_str!("Close"), cx)
                                    })
                                    .on_click(cx.listener(|this, _, _window, cx| {
                                        this.show_add_skill_popover = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        v_flex()
                            .p_2()
                            .gap_1()
                            .child(
                                Label::new(localization::localized_str!(
                                    "Paste it into the Agent input to add /hicodeer SKILL to the agent, giving it the ability to launch and control any other agent for collaborative work in the Agent TUI."
                                ))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                            )
                            .child(
                                h_flex()
                                    .gap_1()
                                    .items_center()
                                    .pt_1()
                                    .border_t_1()
                                    .border_color(colors.border)
                                    .child(
                                        Icon::new(IconName::Check)
                                            .size(IconSize::Small)
                                            .color(Color::Success),
                                    )
                                    .child(
                                        Label::new(localization::localized_str!(
                                            "Copied to clipboard"
                                        ))
                                        .size(LabelSize::Small)
                                        .color(Color::Success),
                                    ),
                            ),
                    ),
            )
    }
}

/// One row, laid out the way the thread sidebar lays out its entries: 4px above
/// and below, 6px at the sides, rounded, selection and hover painted on the row
/// itself. `indent` shifts the content right without shrinking the row, so a
/// nested row keeps the same hit area and the same background shape.
fn row_container(
    id: impl Into<ElementId>,
    indent: Pixels,
    selected: bool,
    cx: &App,
) -> gpui::Stateful<Div> {
    let colors = cx.theme().colors();
    // Selection paints the background only. The border belongs to a keyboard
    // cursor, not to selection, so a mouse click never draws a frame; it stays
    // present but transparent to keep the row's box from shifting.
    div()
        .id(id)
        .w_full()
        .py_1()
        .pl(ROW_SIDE_PADDING + indent)
        .pr(ROW_SIDE_PADDING)
        .rounded_sm()
        .border_1()
        .border_color(colors.border_focused.opacity(0.0))
        .cursor_pointer()
        .when(selected, |this| this.bg(colors.element_selected))
        .hover(|style| style.bg(colors.ghost_element_hover))
}

/// Icon and label of one header entry, laid out so the icon sits in the same
/// slot the tree's status markers use.
fn action_content(icon: IconName, label: impl Into<SharedString>) -> impl IntoElement {
    h_flex()
        .gap_1p5()
        .child(
            h_flex()
                .min_w(STATUS_SLOT_SIZE)
                .justify_center()
                .child(Icon::new(icon).size(IconSize::Small).color(Color::Muted)),
        )
        .child(
            h_flex()
                .h_6()
                .child(Label::new(label).size(LabelSize::Small)),
        )
}

/// Reports a failed panel action. These are one-shot user gestures, so a
/// failure is worth a line rather than a state change on screen.
fn log_client_error(action: &str, err: ClientError) {
    let reason = match err {
        ClientError::NotReady => "the agent server is not ready".to_string(),
        ClientError::Failed(message) => message,
    };
    log::warn!("agent panel: {action} failed: {reason}");
}

/// The title an open session takes when its agent is renamed.
///
/// The prefix already on the title belongs to the agent's previous name, so it
/// is replaced rather than stacked: renaming twice leaves one prefix. A title
/// the user wrote without one is kept whole behind the new prefix.
fn title_with_agent_prefix(current: &str, previous_name: &str, name: &str) -> String {
    let previous_prefix = format!("{previous_name}:");
    let base = current.strip_prefix(&previous_prefix).unwrap_or(current);
    format!("{name}:{base}")
}

/// A rename failure the user can act on.
///
/// The server answers with a structured error code; printing its raw body puts
/// a JSON object in a toast. The codes a rename can produce get a sentence, and
/// anything else keeps the server's text for a bug report.
fn agent_rename_failure_message(error: &ClientError) -> String {
    let ClientError::Failed(message) = error else {
        return localization::localized_str!("Failed to rename agent").to_owned();
    };
    if message.contains("invalid_agent_name") {
        localization::localized_str!("A name can only contain letters, digits, spaces, '-' and '_'")
            .to_owned()
    } else if message.contains("agent_launch_pending") {
        localization::localized_str!("The agent is still starting; try again in a moment")
            .to_owned()
    } else if message.contains("agent_not_found") {
        localization::localized_str!("That agent is no longer running").to_owned()
    } else {
        format!(
            "{}: {message}",
            localization::localized_str!("Failed to rename agent")
        )
    }
}

/// The marker drawn before a row, in the same slot the sidebar uses for a
/// thread's icon.
///
/// These are the terminal's "distinct symbols" indicators: one glyph per state,
/// so the row reads the same way in the panel as in the terminal, and the shape
/// alone already separates blocked, working, done, and idle. Colour repeats the
/// state but is not what carries it.
fn status_marker(status: AgentStatus) -> (SharedString, Color) {
    match status {
        AgentStatus::Blocked => ("!".into(), Color::Warning),
        AgentStatus::Working => ("◐".into(), Color::Warning),
        AgentStatus::Done => ("✓".into(), Color::Created),
        AgentStatus::Idle => ("○".into(), Color::Success),
        AgentStatus::Unknown => ("·".into(), Color::Disabled),
    }
}

/// The icon a space row starts with: an open folder, the same mark the history
/// tree uses for an expanded space group, so both trees read the same way.
fn space_icon_slot() -> impl IntoElement {
    h_flex().min_w(STATUS_SLOT_SIZE).justify_center().child(
        Icon::new(IconName::FolderOpen)
            .size(IconSize::Small)
            .color(Color::Muted),
    )
}

/// The icon a terminal row shows where an agent row shows its agent icon: the
/// same one the Terminal panel wears in the status bar, so an empty tab reads
/// as a terminal rather than an agent. Bare `IconSize::Small` (14px) with no
/// fixed-width slot, so it occupies exactly the width of an agent icon and both
/// rows' titles start at the same x. Kept muted; the highlighted variant
/// belongs to the active status-bar button, not to a list row.
fn terminal_icon() -> impl IntoElement {
    Icon::new(IconName::TerminalAlt)
        .size(IconSize::Small)
        .color(Color::Muted)
}

/// The status marker in its fixed-width slot, so every row's label starts at the
/// same place whatever glyph it draws.
fn status_slot(marker: SharedString, color: Color) -> impl IntoElement {
    h_flex()
        .min_w(STATUS_SLOT_SIZE)
        .justify_center()
        .child(Label::new(marker).size(LabelSize::Small).color(color))
}

impl Focusable for AgentPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for AgentPanel {}

impl Render for AgentPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(target_env = "ohos")]
        if self.window_activation.is_none() {
            // The callback only fires on changes, and the window is already
            // active by the time the panel first renders, so sampling once
            // before subscribing is what makes the first frames truthful.
            self.window_active = window.is_window_active();
            self.window_activation =
                Some(cx.observe_window_activation(window, |this, window, _cx| {
                    this.window_active = window.is_window_active();
                }));
        }
        self.schedule_agent_terminal_sync(window, cx);
        let history = self.render_history(cx);
        let tree = if self.unavailable.is_some() {
            self.render_disconnected(cx)
        } else if self.spaces.is_empty() {
            v_flex()
                .p_2()
                .child(
                    Label::new(localization::localized_str!("No spaces yet"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element()
        } else {
            // One list: each space is a heading with its agents under it. The
            // boundary above a space is the same 1px top border the thread
            // sidebar puts between project groups, so a space and its agents
            // read as one block, flush against the line with no extra gap.
            let mut rows: Vec<AnyElement> = Vec::new();
            for (index, space) in self.spaces.iter().enumerate() {
                // The bottom padding matches the footer entries: a space's last
                // agent row then sits as far above the divider as the Add Skill
                // button sits above the one under it.
                let mut block = v_flex()
                    .w_full()
                    .pb_1()
                    .border_t_1()
                    .border_color(cx.theme().colors().border);
                // Everything after the first space carries the same gap below
                // its line as the header has above the first one.
                if index > 0 {
                    block = block.pt_1();
                }
                block = block.child(self.render_space(space, cx));
                // The entries are already in tab order.
                for entry in &space.entries {
                    block = block.child(match entry {
                        SpaceEntry::Agent(agent) => self.render_agent_row(agent, cx),
                        SpaceEntry::Terminal(terminal) => self.render_terminal_row(terminal, cx),
                    });
                }
                rows.push(block.into_any_element());
            }
            v_flex().w_full().children(rows).into_any_element()
        };

        v_flex()
            .id("agent-panel")
            .key_context("AgentPanel")
            .track_focus(&self.focus_handle)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_this, _: &MouseDownEvent, window, cx| {
                    // Defer so the click's own handler runs first: a row click
                    // focuses the terminal, and a rename entry creates the
                    // editor this check looks for.
                    cx.defer_in(window, move |this, window, cx| {
                        this.return_focus_to_agent_terminal(window, cx);
                    });
                }),
            )
            .size_full()
            .overflow_hidden()
            .child(self.render_actions(cx))
            .child(
                v_flex()
                    .id("agent-panel-tree")
                    .flex_1()
                    .overflow_hidden()
                    .child(
                        v_flex()
                            .id("agent-panel-tree-content")
                            .size_full()
                            .pr(SCROLLBAR_GUTTER)
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll_handle)
                            .child(tree)
                            .child(self.render_footer_actions(cx))
                            .child(history),
                    )
                    .custom_scrollbars(
                        Scrollbars::new(ScrollAxes::Vertical)
                            .tracked_scroll_handle(&self.scroll_handle),
                        window,
                        cx,
                    ),
            )
    }
}

/// Group identifiers of the "History" tree, in render order. Used to expand or
/// collapse the whole tree at once. The identifiers match the ones
/// `render_history` gives the group rows.
fn history_group_ids(view: &HistoryView) -> Vec<String> {
    let mut ids = Vec::new();
    if !view.pinned.is_empty() {
        ids.push("pinned".to_owned());
    }
    ids.extend(
        view.groups
            .iter()
            .map(|(key, _, _)| format!("folder:{key}")),
    );
    ids
}

/// The same for the archive tree.
fn archived_group_ids(view: &HistoryView) -> Vec<String> {
    view.archived
        .iter()
        .map(|(key, _, _)| format!("archived:{key}"))
        .collect()
}

/// The history row's time, in the thread sidebar's coarse style.
fn relative_history_time(updated_at: Option<i64>) -> SharedString {
    let Some(updated_at) = updated_at else {
        return "".to_owned().into();
    };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let elapsed = (now_ms - updated_at).max(0);
    let label = if elapsed < 60_000 {
        localization::localized_str!("now").to_owned()
    } else if elapsed < 3_600_000 {
        format!(
            "{}{}",
            elapsed / 60_000,
            localization::localized_str!("min")
        )
    } else if elapsed < 86_400_000 {
        format!(
            "{}{}",
            elapsed / 3_600_000,
            localization::localized_str!("hour")
        )
    } else if elapsed < 604_800_000 {
        format!(
            "{}{}",
            elapsed / 86_400_000,
            localization::localized_str!("day")
        )
    } else {
        format!(
            "{}{}",
            elapsed / 604_800_000,
            localization::localized_str!("week")
        )
    };
    label.into()
}

/// The agent icon for a history row. `agent_display::agent_icon` already has a
/// fallback for agents without a glyph, so every connector the daemon collects
/// can wear its own mark instead of the generic terminal.
fn history_agent_icon(agent: &str) -> Icon {
    Icon::new(agent_display::agent_icon(agent)).size(IconSize::Small)
}

impl Panel for AgentPanel {
    fn persistent_name() -> &'static str {
        "Agent Panel"
    }

    fn panel_key() -> &'static str {
        "AgentPanel"
    }

    fn is_agent_panel(&self) -> bool {
        true
    }

    fn position(&self, _window: &Window, cx: &App) -> DockPosition {
        AgentPanelSettings::get_global(cx).dock
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        matches!(position, DockPosition::Left | DockPosition::Right)
    }

    fn set_position(
        &mut self,
        position: DockPosition,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        update_settings_file(self.fs.clone(), cx, move |settings, _| {
            settings.agent_panel.get_or_insert_default().dock = Some(position.into())
        });
    }

    fn default_size(&self, _window: &Window, cx: &App) -> Pixels {
        AgentPanelSettings::get_global(cx).default_width
    }

    fn icon(&self, _window: &Window, cx: &App) -> Option<IconName> {
        AgentPanelSettings::get_global(cx)
            .button
            .then_some(IconName::Sparkle)
    }

    fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
        Some(localization::localized_str!("Agent Panel"))
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn starts_open(&self, _window: &Window, cx: &App) -> bool {
        !hidden_until_onboarding(cx) && AgentPanelSettings::get_global(cx).starts_open
    }

    fn starts_open_overrides_restore(&self, cx: &App) -> bool {
        !hidden_until_onboarding(cx) && AgentPanelSettings::get_global(cx).starts_open
    }

    fn activation_priority(&self) -> u32 {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::title_with_agent_prefix;

    /// The prefix belongs to the agent's previous name, so a second rename
    /// replaces it instead of stacking a third one in front.
    #[test]
    fn a_rename_replaces_the_previous_prefix() {
        assert_eq!(
            title_with_agent_prefix("修复登录", "codebuddy-1", "总指挥"),
            "总指挥:修复登录"
        );
        assert_eq!(
            title_with_agent_prefix("总指挥:修复登录", "总指挥", "开发"),
            "开发:修复登录"
        );
        // A title the user renamed by hand carries no agent prefix, so it is
        // kept whole behind the new one.
        assert_eq!(
            title_with_agent_prefix("我手动起的名字", "总指挥", "开发"),
            "开发:我手动起的名字"
        );
    }
}
