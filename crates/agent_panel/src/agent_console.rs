//! Process-wide holder for the Agent panel.
//!
//! The panel reads the agent server, which is process-wide: hicodeerd
//! publishes one control endpoint for the whole app, not one per project.
//! A project switch therefore must not rebuild it -- a rebuilt panel comes
//! back with an empty space list until the next refresh.
//!
//! The panel is held weakly on purpose: the next workspace's dock adopts it at
//! load time, before the old workspace is released, so it never needs this
//! registry to stay alive. The terminal view has its own holder in
//! `terminal_view`, because the restore path there has to find it before any
//! workspace holds it.

use gpui::{App, BorrowAppContext, Global, WeakEntity};

use crate::AgentPanel;

/// Index of the single agent panel in this process.
#[derive(Default)]
pub struct AgentConsole {
    panel: Option<WeakEntity<AgentPanel>>,
}

impl Global for AgentConsole {}

impl AgentConsole {
    /// Records the panel built for the current workspace, replacing any stale
    /// handle left by a previous one.
    pub fn set_panel<C: BorrowAppContext>(cx: &mut C, panel: WeakEntity<AgentPanel>) {
        cx.update_default_global::<Self, _>(|console, _| console.panel = Some(panel));
    }

    /// Returns the panel handle if one was ever recorded. Callers must still
    /// `upgrade()`, since the workspace that owned it may be gone.
    pub fn panel(cx: &App) -> Option<WeakEntity<AgentPanel>> {
        cx.try_global::<Self>()?.panel.clone()
    }
}
