//! Where apps' menu bars are on D-Bus, for the shell's global menu: apps
//! tell it with KDE's protocol (`org_kde_kwin_appmenu`: Qt, KDE) or with
//! GTK's (`gtk_shell1`). The shell reads the menus themselves.

use std::sync::Mutex;

use paw_wayland::ipc::{AppMenu, GtkMenu};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
};
use smithay::wayland::compositor::with_states;
use wayland_protocols_plasma::appmenu::server::org_kde_kwin_appmenu::{self, OrgKdeKwinAppmenu};
use wayland_protocols_plasma::appmenu::server::org_kde_kwin_appmenu_manager::{
    self, OrgKdeKwinAppmenuManager,
};

use self::gtk::gtk_shell1::{self, GtkShell1};
use self::gtk::gtk_surface1::{self, GtkSurface1};
use crate::state::Paw;

/// GTK's own protocol, from its sources (`gdk/wayland/protocol`).
#[allow(
    non_upper_case_globals,
    non_camel_case_types,
    dead_code,
    unused,
    clippy::all
)]
mod gtk {
    use smithay::reexports::wayland_server;
    use wayland_server::protocol::*;

    pub mod __interfaces {
        use smithay::reexports::wayland_server;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/gtk-shell.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/gtk-shell.xml");
}

/// Kept with the surface, and gone with it.
#[derive(Default)]
struct Menu(Mutex<AppMenu>);

/// Where the menu of a window's surface is.
pub fn of(surface: &WlSurface) -> AppMenu {
    with_states(surface, |states| {
        let menu = states.data_map.get::<Menu>();
        menu.map(|m| m.0.lock().unwrap().clone())
            .unwrap_or_default()
    })
}

pub fn announce(dh: &DisplayHandle) {
    dh.create_global::<Paw, OrgKdeKwinAppmenuManager, _>(2, ());
    // Not 5: from there on GTK leaves double clicks on its title bars to
    // the compositor.
    dh.create_global::<Paw, GtkShell1, _>(4, ());
}

impl Paw {
    fn set_menu(&mut self, surface: &WlSurface, set: impl FnOnce(&mut AppMenu)) {
        if !surface.is_alive() {
            return;
        }
        with_states(surface, |states| {
            states.data_map.insert_if_missing_threadsafe(Menu::default);
            set(&mut states.data_map.get::<Menu>().unwrap().0.lock().unwrap());
        });
        self.changed = true;
    }
}

impl GlobalDispatch<OrgKdeKwinAppmenuManager, ()> for Paw {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<OrgKdeKwinAppmenuManager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(new, ());
    }
}

impl Dispatch<OrgKdeKwinAppmenuManager, ()> for Paw {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &OrgKdeKwinAppmenuManager,
        request: org_kde_kwin_appmenu_manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let org_kde_kwin_appmenu_manager::Request::Create { id, surface } = request {
            init.init(id, surface);
        }
    }
}

impl Dispatch<OrgKdeKwinAppmenu, WlSurface> for Paw {
    fn request(
        paw: &mut Self,
        _: &Client,
        _: &OrgKdeKwinAppmenu,
        request: org_kde_kwin_appmenu::Request,
        surface: &WlSurface,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        match request {
            org_kde_kwin_appmenu::Request::SetAddress {
                service_name,
                object_path,
            } => paw.set_menu(surface, |menu| {
                let told = !service_name.is_empty() && !object_path.is_empty();
                menu.dbusmenu = told.then_some((service_name, object_path));
            }),
            org_kde_kwin_appmenu::Request::Release => {
                paw.set_menu(surface, |menu| menu.dbusmenu = None);
            }
            _ => {}
        }
    }
}

impl GlobalDispatch<GtkShell1, ()> for Paw {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<GtkShell1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        // As in the X11 session: GTK shows its menu bars itself as well.
        init.init(new, ()).capabilities(0);
    }
}

impl Dispatch<GtkShell1, ()> for Paw {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &GtkShell1,
        request: gtk_shell1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let gtk_shell1::Request::GetGtkSurface {
            gtk_surface,
            surface,
        } = request
        {
            init.init(gtk_surface, surface);
        }
    }
}

impl Dispatch<GtkSurface1, WlSurface> for Paw {
    fn request(
        paw: &mut Self,
        _: &Client,
        _: &GtkSurface1,
        request: gtk_surface1::Request,
        surface: &WlSurface,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let gtk_surface1::Request::SetDbusProperties {
            app_menu_path,
            menubar_path,
            window_object_path,
            application_object_path,
            unique_bus_name,
            ..
        } = request
        {
            paw.set_menu(surface, |menu| {
                menu.gtk = unique_bus_name.map(|bus_name| GtkMenu {
                    bus_name,
                    menubar_path,
                    app_menu_path,
                    application_path: application_object_path,
                    window_path: window_object_path,
                });
            });
        }
    }
}
