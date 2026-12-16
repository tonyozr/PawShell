//! `pawx`: the X server on its own, for trying it out:
//! `cargo run -p paw-xserver`, then point X clients at the `DISPLAY` it
//! prints. Their windows show up as GPUI windows.

fn main() -> anyhow::Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let server = paw_xserver::start(paw_xserver::native::platform())?;
    println!("DISPLAY={}", server.env);
    println!("XAUTHORITY={}", server.xauthority.display());
    gpui_platform::application()
        // No windows until a client makes one; stays until killed.
        .with_quit_mode(gpui::QuitMode::Explicit)
        // Dockapps are the shell's widgets: not shown here.
        .run(move |cx| paw_xserver::ui::attach(server, cx, |_, _| {}, |_, _| {}));
    Ok(())
}
