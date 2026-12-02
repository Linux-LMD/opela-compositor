//! `wlr-foreign-toplevel-management` : liste des fenêtres pour les barres des tâches (waybar, `wlrctl`...),
//! avec activation, réduction, agrandissement, plein écran et fermeture.
//!
//! smithay ne fournit que `ext-foreign-toplevel-list` (lecture seule) : le protocole de gestion est
//! implémenté ici directement sur les liaisons générées de `wayland-protocols-wlr`.

use smithay::{
    desktop::Window,
    reexports::{
        wayland_protocols_wlr::foreign_toplevel::v1::server::{
            zwlr_foreign_toplevel_handle_v1::{self, ZwlrForeignToplevelHandleV1},
            zwlr_foreign_toplevel_manager_v1::{self, ZwlrForeignToplevelManagerV1},
        },
        wayland_server::{
            backend::ObjectId, protocol::wl_output::WlOutput, Client, DataInit, Dispatch, DisplayHandle,
            GlobalDispatch, New, Resource,
        },
    },
    utils::IsAlive,
    wayland::{compositor::with_states, seat::WaylandFocus, shell::xdg::XdgToplevelSurfaceData},
};

use crate::Opela;

/// Ce que les clients savent déjà d'une fenêtre : on n'envoie que les différences.
#[derive(Clone, Default, PartialEq)]
struct Snapshot {
    title: String,
    app_id: String,
    maximized: bool,
    minimized: bool,
    activated: bool,
    fullscreen: bool,
    outputs: Vec<String>,
}

struct Entry {
    window: Window,
    id: ObjectId,
    handles: Vec<ZwlrForeignToplevelHandleV1>,
    last: Snapshot,
}

#[derive(Default)]
pub struct ForeignToplevelState {
    managers: Vec<ZwlrForeignToplevelManagerV1>,
    entries: Vec<Entry>,
}

impl ForeignToplevelState {
    pub fn new(dh: &DisplayHandle) -> Self {
        dh.create_global::<Opela, ZwlrForeignToplevelManagerV1, ()>(3, ());
        Self::default()
    }
}

// ---------------------------------------------------------------- protocole
impl GlobalDispatch<ZwlrForeignToplevelManagerV1, ()> for Opela {
    fn bind(
        state: &mut Self,
        dh: &DisplayHandle,
        client: &Client,
        resource: New<ZwlrForeignToplevelManagerV1>,
        _: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        let _ = (dh, client); // les fenêtres déjà ouvertes sont annoncées par `refresh_foreign_toplevels`
        state.foreign_toplevel.managers.push(manager);
        state.refresh_foreign_toplevels();
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for Opela {
    fn request(
        state: &mut Self,
        _: &Client,
        manager: &ZwlrForeignToplevelManagerV1,
        request: zwlr_foreign_toplevel_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let zwlr_foreign_toplevel_manager_v1::Request::Stop = request {
            manager.finished();
            state.foreign_toplevel.managers.retain(|m| m != manager);
        }
    }

    fn destroyed(
        state: &mut Self,
        _: smithay::reexports::wayland_server::backend::ClientId,
        manager: &ZwlrForeignToplevelManagerV1,
        _: &(),
    ) {
        state.foreign_toplevel.managers.retain(|m| m != manager);
    }
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ObjectId> for Opela {
    fn request(
        state: &mut Self,
        _: &Client,
        _handle: &ZwlrForeignToplevelHandleV1,
        request: zwlr_foreign_toplevel_handle_v1::Request,
        id: &ObjectId,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use zwlr_foreign_toplevel_handle_v1::Request as R;
        let Some(window) = state.foreign_toplevel_window(id) else {
            return;
        };
        if state.locked {
            return; // session verrouillée : aucune action sur les fenêtres
        }
        match request {
            R::Activate { .. } => {
                state.restore_window(&window);
                state.focus_window(&window);
            }
            R::SetMinimized => state.minimize_window(&window),
            R::UnsetMinimized => state.restore_window(&window),
            R::SetMaximized => {
                state.restore_window(&window);
                state.set_maximized(&window, true);
            }
            R::UnsetMaximized => state.set_maximized(&window, false),
            R::SetFullscreen { .. } => {
                state.restore_window(&window);
                state.set_fullscreen(&window, true);
            }
            R::UnsetFullscreen => state.set_fullscreen(&window, false),
            R::Close => {
                if let Some(t) = window.toplevel() {
                    t.send_close();
                } else if let Some(x) = window.x11_surface() {
                    let _ = x.close();
                }
            }
            R::SetRectangle { .. } | R::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _: smithay::reexports::wayland_server::backend::ClientId,
        handle: &ZwlrForeignToplevelHandleV1,
        _: &ObjectId,
    ) {
        for e in &mut state.foreign_toplevel.entries {
            e.handles.retain(|h| h != handle);
        }
    }
}

fn new_handle(
    dh: &DisplayHandle,
    client: &Client,
    manager: &ZwlrForeignToplevelManagerV1,
    id: &ObjectId,
) -> Option<ZwlrForeignToplevelHandleV1> {
    let handle = client
        .create_resource::<ZwlrForeignToplevelHandleV1, ObjectId, Opela>(dh, manager.version(), id.clone())
        .ok()?;
    manager.toplevel(&handle);
    Some(handle)
}

fn state_bytes(s: &Snapshot) -> Vec<u8> {
    use zwlr_foreign_toplevel_handle_v1::State;
    let mut out = Vec::new();
    for (on, st) in [
        (s.maximized, State::Maximized),
        (s.minimized, State::Minimized),
        (s.activated, State::Activated),
        (s.fullscreen, State::Fullscreen),
    ] {
        if on {
            out.extend_from_slice(&(st as u32).to_ne_bytes());
        }
    }
    out
}

fn client_outputs(state: &Opela, name: &str, client: &Client) -> Vec<WlOutput> {
    state
        .space
        .outputs()
        .find(|o| o.name() == name)
        .map(|o| o.client_outputs(client).collect())
        .unwrap_or_default()
}

fn send_full(state: &Opela, handle: &ZwlrForeignToplevelHandleV1, s: &Snapshot, client: &Client) {
    handle.title(s.title.clone());
    handle.app_id(s.app_id.clone());
    for name in &s.outputs {
        for o in client_outputs(state, name, client) {
            handle.output_enter(&o);
        }
    }
    handle.state(state_bytes(s));
    handle.done();
}

// ---------------------------------------------------------------- suivi des fenêtres
impl Opela {
    fn foreign_toplevel_window(&self, id: &ObjectId) -> Option<Window> {
        self.foreign_toplevel
            .entries
            .iter()
            .find(|e| &e.id == id)
            .map(|e| e.window.clone())
    }

    fn snapshot(&self, window: &Window) -> Option<Snapshot> {
        let surface = window.wl_surface()?;
        let (title, app_id, maximized, fullscreen) = if let Some(t) = window.toplevel() {
            let (title, app_id) = with_states(t.wl_surface(), |s| {
                s.data_map
                    .get::<XdgToplevelSurfaceData>()
                    .map(|d| {
                        let d = d.lock().unwrap();
                        (
                            d.title.clone().unwrap_or_default(),
                            d.app_id.clone().unwrap_or_default(),
                        )
                    })
                    .unwrap_or_default()
            });
            use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as S;
            let st = t.current_state();
            (
                title,
                app_id,
                st.states.contains(S::Maximized),
                st.states.contains(S::Fullscreen),
            )
        } else {
            let x = window.x11_surface()?;
            if x.is_override_redirect() {
                return None; // menus et infobulles X11 : pas des fenêtres
            }
            (x.title(), x.class(), x.is_maximized(), x.is_fullscreen())
        };
        let minimized = self.minimized.contains(window);
        let activated = self
            .seat
            .get_keyboard()
            .and_then(|k| k.current_focus())
            .is_some_and(|f| *surface == f);
        // Une fenêtre réduite n'est plus sur aucun écran, mais les barres des tâches filtrent par écran :
        // elle garde donc le dernier écran où elle se trouvait.
        let outputs = if minimized {
            self.foreign_toplevel
                .entries
                .iter()
                .find(|e| e.window == *window)
                .map(|e| e.last.outputs.clone())
                .unwrap_or_default()
        } else {
            self.space
                .outputs_for_element(window)
                .into_iter()
                .map(|o| o.name())
                .collect()
        };
        Some(Snapshot {
            title,
            app_id,
            maximized,
            minimized,
            activated,
            fullscreen,
            outputs,
        })
    }

    /// À appeler en fin d'image : annonce les fenêtres nouvelles, modifiées ou disparues.
    pub fn refresh_foreign_toplevels(&mut self) {
        let dh = self.display_handle.clone();

        // Fenêtres disparues.
        let mut gone = Vec::new();
        self.foreign_toplevel.entries.retain_mut(|e| {
            let alive = e.window.alive();
            if !alive {
                gone.push(std::mem::take(&mut e.handles));
            }
            alive
        });
        for handles in gone.into_iter().flatten() {
            handles.closed();
        }

        // Fenêtres connues et nouvelles : espace + fenêtres réduites.
        let windows: Vec<Window> = self
            .space
            .elements()
            .chain(self.minimized.iter())
            .filter(|w| w.alive())
            .cloned()
            .collect();
        for window in windows {
            let Some(snap) = self.snapshot(&window) else {
                continue;
            };
            let known = self
                .foreign_toplevel
                .entries
                .iter()
                .position(|e| e.window == window);
            // Un client qui vient de se lier reçoit les fenêtres déjà connues.
            if let Some(i) = known {
                let id = self.foreign_toplevel.entries[i].id.clone();
                let last = self.foreign_toplevel.entries[i].last.clone();
                for manager in self.foreign_toplevel.managers.clone() {
                    let Ok(client) = dh.get_client(manager.id()) else {
                        continue;
                    };
                    let has = self.foreign_toplevel.entries[i]
                        .handles
                        .iter()
                        .any(|h| h.client().is_some_and(|c| c.id() == client.id()));
                    if !has {
                        if let Some(handle) = new_handle(&dh, &client, &manager, &id) {
                            send_full(self, &handle, &last, &client);
                            self.foreign_toplevel.entries[i].handles.push(handle);
                        }
                    }
                }
            }
            match known {
                None => {
                    let Some(surface) = window.wl_surface() else {
                        continue;
                    };
                    let id = surface.id();
                    let mut handles = Vec::new();
                    for manager in self.foreign_toplevel.managers.clone() {
                        let Ok(client) = dh.get_client(manager.id()) else {
                            continue;
                        };
                        if let Some(handle) = new_handle(&dh, &client, &manager, &id) {
                            send_full(self, &handle, &snap, &client);
                            handles.push(handle);
                        }
                    }
                    self.foreign_toplevel.entries.push(Entry {
                        window,
                        id,
                        handles,
                        last: snap,
                    });
                }
                Some(i) if self.foreign_toplevel.entries[i].last != snap => {
                    let old = self.foreign_toplevel.entries[i].last.clone();
                    let handles = self.foreign_toplevel.entries[i].handles.clone();
                    for handle in &handles {
                        let Ok(client) = dh.get_client(handle.id()) else {
                            continue;
                        };
                        if old.title != snap.title {
                            handle.title(snap.title.clone());
                        }
                        if old.app_id != snap.app_id {
                            handle.app_id(snap.app_id.clone());
                        }
                        for name in old.outputs.iter().filter(|n| !snap.outputs.contains(n)) {
                            for o in client_outputs(self, name, &client) {
                                handle.output_leave(&o);
                            }
                        }
                        for name in snap.outputs.iter().filter(|n| !old.outputs.contains(n)) {
                            for o in client_outputs(self, name, &client) {
                                handle.output_enter(&o);
                            }
                        }
                        if (old.maximized, old.minimized, old.activated, old.fullscreen)
                            != (snap.maximized, snap.minimized, snap.activated, snap.fullscreen)
                        {
                            handle.state(state_bytes(&snap));
                        }
                        handle.done();
                    }
                    self.foreign_toplevel.entries[i].last = snap;
                }
                Some(_) => {}
            }
        }
    }
}
