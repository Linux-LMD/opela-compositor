//! Opérations sur les fenêtres communes à xdg-shell et X11 : placement, focus, agrandissement, plein écran.

use std::cell::RefCell;

use smithay::{
    desktop::Window,
    output::Output,
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel, wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER},
    wayland::seat::WaylandFocus,
};

use crate::Opela;

/// Rectangle à retrouver en quittant l'état agrandi ou plein écran (stocké dans le `user_data` de la fenêtre).
#[derive(Default)]
struct Restore(RefCell<Option<Rectangle<i32, Logical>>>);

/// Position d'une fenêtre réduite.
#[derive(Default)]
struct Minimized(RefCell<Option<Point<i32, Logical>>>);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Maximized,
    Fullscreen,
}

impl Opela {
    pub fn window_for_surface(&self, surface: &WlSurface) -> Option<Window> {
        self.space
            .elements()
            .find(|w| w.wl_surface().is_some_and(|s| &*s == surface))
            .cloned()
    }

    fn output_of(&self, window: &Window) -> Option<Output> {
        self.space
            .outputs_for_element(window)
            .into_iter()
            .next()
            .or_else(|| self.space.outputs().next().cloned())
    }

    /// Nouvelle fenêtre : dans la zone utile de l'écran sous le pointeur, en cascade, puis focus.
    pub fn place_new_window(&mut self, window: Window) {
        let pointer = self.seat.get_pointer().map(|p| p.current_location());
        let output = pointer
            .and_then(|p| self.output_at(p))
            .or_else(|| self.space.outputs().next().cloned());
        let origin = output.map(|o| self.usable_area(&o).loc).unwrap_or_default();
        let step = (self.space.elements().count() % 8) as i32 * 32;
        let at = origin + Point::<i32, Logical>::from((48 + step, 48 + step));
        self.space.map_element(window.clone(), at, true);
        self.focus_window(&window);
    }

    pub fn focus_window(&mut self, window: &Window) {
        self.space.raise_element(window, true);
        let Some(surface) = window.wl_surface().map(|s| s.into_owned()) else {
            return;
        };
        for other in self.space.elements() {
            if other != window {
                other.set_activated(false);
            }
        }
        window.set_activated(true);
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, Some(surface), SERIAL_COUNTER.next_serial());
        }
        self.flush_configures();
    }

    /// Redonne le focus à la fenêtre du dessus quand celle qui l'avait a été fermée.
    pub fn refocus_if_dead(&mut self) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let dead = keyboard.current_focus().is_some_and(|s| !s.alive());
        if !dead {
            return;
        }
        let top = self
            .space
            .elements()
            .rev()
            .find(|w| w.wl_surface().is_some())
            .cloned();
        match top {
            Some(w) => self.focus_window(&w),
            None => keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial()),
        }
    }

    pub fn refocus_top_window(&mut self) {
        let top = self
            .space
            .elements()
            .rev()
            .find(|w| w.wl_surface().is_some())
            .cloned();
        if let Some(w) = top {
            self.focus_window(&w);
        }
    }

    /// Réduit une fenêtre : elle quitte l'espace mais reste connectée (Alt+Tab la ramène).
    pub fn minimize_window(&mut self, window: &Window) {
        let Some(loc) = self.space.element_location(window) else {
            return;
        };
        window.user_data().insert_if_missing(Minimized::default);
        if let Some(m) = window.user_data().get::<Minimized>() {
            *m.0.borrow_mut() = Some(loc);
        }
        self.space.unmap_elem(window);
        self.minimized.retain(|w| w != window);
        self.minimized.push(window.clone());
        self.refocus_top_window();
    }

    /// Remet une fenêtre réduite à sa place (sans effet si elle ne l'est pas).
    pub fn restore_window(&mut self, window: &Window) {
        let Some(pos) = self.minimized.iter().position(|w| w == window) else {
            return;
        };
        let window = self.minimized.remove(pos);
        let loc = window
            .user_data()
            .get::<Minimized>()
            .and_then(|m| m.0.borrow_mut().take())
            .unwrap_or_default();
        self.space.map_element(window, loc, true);
    }

    /// Alt+Tab : restaure la dernière fenêtre réduite, sinon passe la plus basse au premier plan.
    pub fn cycle_windows(&mut self) {
        if self.locked {
            return;
        }
        self.minimized.retain(|w| w.alive());
        let target = self
            .minimized
            .last()
            .cloned()
            .or_else(|| self.space.elements().next().cloned());
        if let Some(w) = target {
            self.restore_window(&w); // sans effet si elle n'était pas réduite
            self.focus_window(&w);
        }
    }

    /// Retire le focus à toutes les fenêtres (clic sur le bureau).
    pub fn unfocus_windows(&mut self) {
        for w in self.space.elements() {
            w.set_activated(false);
        }
        self.flush_configures();
    }

    /// Envoie les changements d'état en attente. Une fenêtre qui n'a pas encore reçu sa configuration
    /// initiale est ignorée : celle-ci part au premier commit du client (xdg-shell), après qu'il a
    /// déclaré ses objets annexes (décoration...) ; l'état en attente y sera inclus.
    fn flush_configures(&self) {
        for w in self.space.elements() {
            if let Some(t) = w.toplevel() {
                if t.is_initial_configure_sent() {
                    t.send_pending_configure();
                }
            }
        }
    }

    pub fn is_maximized(&self, window: &Window) -> bool {
        window
            .user_data()
            .get::<Restore>()
            .is_some_and(|r| r.0.borrow().is_some())
    }

    pub fn set_maximized(&mut self, window: &Window, on: bool) {
        self.set_mode(window, Mode::Maximized, on);
    }

    pub fn set_fullscreen(&mut self, window: &Window, on: bool) {
        self.set_mode(window, Mode::Fullscreen, on);
    }

    fn set_mode(&mut self, window: &Window, mode: Mode, on: bool) {
        window.user_data().insert_if_missing(Restore::default);
        let restore = window.user_data().get::<Restore>().expect("inséré ci-dessus");
        let Some(loc) = self.space.element_location(window) else {
            return;
        };

        let (target, restore_to) = if on {
            let Some(output) = self.output_of(window) else {
                return;
            };
            let area = match mode {
                Mode::Maximized => self.usable_area(&output),
                Mode::Fullscreen => self.space.output_geometry(&output).unwrap_or_default(),
            };
            // On garde le premier rectangle : agrandir puis passer en plein écran revient à l'original.
            let mut saved = restore.0.borrow_mut();
            if saved.is_none() {
                *saved = Some(Rectangle::new(loc, window.geometry().size));
            }
            (Some(area), None)
        } else {
            (None, restore.0.borrow_mut().take())
        };

        let rect = target.or(restore_to);
        if let Some(t) = window.toplevel() {
            t.with_pending_state(|s| {
                let (set, other) = match mode {
                    Mode::Maximized => (xdg_toplevel::State::Maximized, xdg_toplevel::State::Fullscreen),
                    Mode::Fullscreen => (xdg_toplevel::State::Fullscreen, xdg_toplevel::State::Maximized),
                };
                if on {
                    s.states.set(set);
                    s.states.unset(other);
                } else {
                    s.states.unset(set);
                }
                s.size = rect.map(|r| r.size);
            });
            if t.is_initial_configure_sent() {
                t.send_pending_configure();
            }
        } else if let Some(x) = window.x11_surface() {
            let _ = match mode {
                Mode::Maximized => x.set_maximized(on),
                Mode::Fullscreen => x.set_fullscreen(on),
            };
            if let Some(r) = rect {
                let _ = x.configure(r);
            }
        }
        if let Some(r) = rect {
            self.space.map_element(window.clone(), r.loc, on);
        }
        if on {
            self.space.raise_element(window, true);
        }
    }
}
