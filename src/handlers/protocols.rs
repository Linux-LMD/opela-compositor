//! Protocoles « annexes » : sélection primaire, échelle fractionnaire, décorations, activation,
//! contraintes de pointeur, verrouillage de session.

use smithay::{
    delegate_cursor_shape, delegate_fractional_scale, delegate_pointer_constraints,
    delegate_primary_selection, delegate_relative_pointer, delegate_session_lock, delegate_viewporter,
    delegate_xdg_activation, delegate_xdg_decoration,
    input::pointer::{CursorImageStatus, PointerHandle},
    output::Output,
    reexports::{
        wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
        wayland_server::protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    },
    utils::{Logical, Point, SERIAL_COUNTER},
    wayland::{
        compositor::{get_parent, with_states},
        fractional_scale::{with_fractional_scale, FractionalScaleHandler},
        pointer_constraints::{with_pointer_constraint, PointerConstraintsHandler},
        selection::primary_selection::{PrimarySelectionHandler, PrimarySelectionState},
        session_lock::{LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker},
        shell::xdg::{decoration::XdgDecorationHandler, ToplevelSurface},
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
    },
};

use crate::Opela;

// ---------------------------------------------------------------- sélection primaire
impl PrimarySelectionHandler for Opela {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.primary_selection_state
    }
}
delegate_primary_selection!(Opela);

// ---------------------------------------------------------------- échelle fractionnaire
impl FractionalScaleHandler for Opela {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        // Échelle de l'écran de la fenêtre (ou, à défaut, du premier écran).
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let output = self
            .window_for_surface(&root)
            .and_then(|w| self.space.outputs_for_element(&w).into_iter().next())
            .or_else(|| self.space.outputs().next().cloned());
        let Some(output) = output else { return };
        let scale = output.current_scale().fractional_scale();
        with_states(&surface, |states| {
            with_fractional_scale(states, |fs| fs.set_preferred_scale(scale));
        });
    }
}
delegate_fractional_scale!(Opela);
delegate_viewporter!(Opela);

// ---------------------------------------------------------------- forme du curseur
impl smithay::wayland::tablet_manager::TabletSeatHandler for Opela {}
delegate_cursor_shape!(Opela);

// ---------------------------------------------------------------- décorations
// Le compositeur ne dessine pas de barre de titre : tout le monde décore lui-même (comme Opela Settings).
impl XdgDecorationHandler for Opela {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|s| s.decoration_mode = Some(DecorationMode::ClientSide));
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, _mode: DecorationMode) {
        toplevel.with_pending_state(|s| s.decoration_mode = Some(DecorationMode::ClientSide));
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        self.request_mode(toplevel, DecorationMode::ClientSide);
    }
}
delegate_xdg_decoration!(Opela);

// ---------------------------------------------------------------- activation
impl XdgActivationHandler for Opela {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.xdg_activation_state
    }

    fn request_activation(
        &mut self,
        _token: XdgActivationToken,
        data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        // Un jeton ancien ne doit pas voler le focus.
        if data.timestamp.elapsed().as_secs() >= 10 || self.locked {
            return;
        }
        if let Some(window) = self.window_for_surface(&surface) {
            self.restore_window(&window);
            self.focus_window(&window);
        }
    }
}
delegate_xdg_activation!(Opela);

// ---------------------------------------------------------------- pointeur relatif et contraintes
delegate_relative_pointer!(Opela);

impl PointerConstraintsHandler for Opela {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        // Active tout de suite si la surface a déjà le pointeur.
        if pointer.current_focus().as_ref() == Some(surface) {
            with_pointer_constraint(surface, pointer, |constraint| {
                if let Some(c) = constraint {
                    c.activate();
                }
            });
        }
    }

    fn cursor_position_hint(
        &mut self,
        surface: &WlSurface,
        pointer: &PointerHandle<Self>,
        hint: Point<f64, Logical>,
    ) {
        let active = with_pointer_constraint(surface, pointer, |c| c.is_some_and(|c| c.is_active()));
        if !active {
            return;
        }
        let Some(window) = self.window_for_surface(surface) else {
            return;
        };
        let Some(origin) = self.space.element_location(&window) else {
            return;
        };
        let target = origin.to_f64() + hint;
        pointer.set_location(target);
    }
}
delegate_pointer_constraints!(Opela);

// ---------------------------------------------------------------- verrouillage de session
impl SessionLockHandler for Opela {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.session_lock_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        if self.locked {
            return; // `confirmation` est abandonné : le client est prévenu de l'échec
        }
        tracing::info!("session verrouillée");
        self.locked = true;
        self.cursor_status = CursorImageStatus::default_named();
        for w in self.space.elements() {
            w.set_activated(false);
        }
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
        }
        // L'image suivante n'affichera plus que le fond noir et les surfaces de verrouillage.
        self.schedule_render();
        confirmation.lock();
    }

    fn unlock(&mut self) {
        tracing::info!("session déverrouillée");
        self.locked = false;
        self.cursor_status = CursorImageStatus::default_named();
        self.lock_surfaces.clear();
        self.refocus_top_window();
        self.schedule_render();
    }

    fn new_surface(&mut self, surface: LockSurface, wl_output: WlOutput) {
        let Some(output) = Output::from_resource(&wl_output) else {
            return;
        };
        let Some(geo) = self.space.output_geometry(&output) else {
            return;
        };
        surface.with_pending_state(|s| s.size = Some((geo.size.w as u32, geo.size.h as u32).into()));
        surface.send_configure();
        let focus = surface.wl_surface().clone();
        self.lock_surfaces.retain(|(o, _)| *o != output);
        self.lock_surfaces.push((output, surface));
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, Some(focus), SERIAL_COUNTER.next_serial());
        }
        self.schedule_render();
    }
}
delegate_session_lock!(Opela);
