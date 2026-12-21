//! XStage (<https://github.com/tonyozr/XStage>), a stage manager that is an
//! X client: shipped next to the shell and kept in Control Center by
//! default (`paw_core::tray::XSTAGE`). Its tile turns it on and off.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Off until its tile is clicked: on, it minimizes every window outside
    // the current scene, which nobody expects of an update.
    xstage::run(false)
}
