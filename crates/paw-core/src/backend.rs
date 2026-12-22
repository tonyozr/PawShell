use crate::{BackendKind, IconData, MenuOpen, ShellEvent, WindowId};

/// Channel through which backends report to the UI thread.
pub type EventSender = async_channel::Sender<ShellEvent>;

/// Commands the shell can send to a windowing system.
///
/// Implementations are called from the UI thread and must not block for long:
/// anything slow (icon extraction) is invoked from a background task.
pub trait WindowBackend: Send + Sync + 'static {
    fn kind(&self) -> BackendKind;

    /// Bring the window to the front and focus it, restoring it if minimized.
    fn activate(&self, window: WindowId);

    fn minimize(&self, window: WindowId);

    /// Politely ask the window to close.
    fn close(&self, window: WindowId);

    /// Ends the window's program at once, unsaved work and all ("Force
    /// Quit"). Not for the shell's own windows.
    fn force_quit(&self, _window: WindowId) {}

    /// Presses one of the window's `ShellEvent::WindowButtons`.
    fn press_button(&self, _window: WindowId, _button: u32) {}

    /// The window's program has stopped answering.
    fn is_hung(&self, _window: WindowId) -> bool {
        false
    }

    /// Maximizes the window, or restores it if it is maximized ("Zoom").
    fn zoom(&self, _window: WindowId) {}

    /// Asks the app for its help (Windows: F1 in the window).
    fn app_help(&self, _window: WindowId) {}

    /// The best icon the backend can find for this window, roughly `size` px.
    fn window_icon(&self, window: WindowId, size: u32) -> Option<IconData>;

    /// Titles of the window's application menu ("File", "Edit", ...), for
    /// the global menu bar. Empty if the app exports no menu.
    fn menu_titles(&self, _window: WindowId) -> Vec<String> {
        Vec::new()
    }

    /// Contents of the `index`-th top-level menu, freshly updated by the app
    /// (checkmarks, enabled states), for the shell to display.
    fn menu_items(&self, _window: WindowId, _index: usize) -> MenuOpen {
        MenuOpen::Nothing
    }

    /// Deliver a command chosen from [`Self::menu_items`] to the app.
    fn invoke_menu(&self, _window: WindowId, _command: u64) {}

    /// Every command in the window's menus, for menu search. Must not run
    /// anything (unlike `menu_items` on a top-level command).
    fn menu_search(&self, _window: WindowId) -> Vec<crate::MenuSearchEntry> {
        Vec::new()
    }

    /// The whole application menu at once, each title a submenu (a title
    /// that is a command by itself stays a command: listed, not run), for
    /// showing it as one menu. Updated by the app like [`Self::menu_items`].
    fn menu_all(&self, _window: WindowId) -> Vec<crate::MenuItem> {
        Vec::new()
    }

    /// Commands and facts about the app found elsewhere than its menu bar;
    /// their commands go through [`Self::invoke_menu`] too. May be slow:
    /// call it off the UI thread.
    fn menu_extras(&self, _window: WindowId) -> crate::MenuExtras {
        crate::MenuExtras::default()
    }
}
