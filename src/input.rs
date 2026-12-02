use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, AxisSource, ButtonState, Event, InputBackend, InputEvent, KeyState,
        KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent, PointerMotionEvent,
    },
    input::{
        keyboard::{keysyms, FilterResult},
        pointer::{
            AxisFrame, ButtonEvent, CursorImageStatus, Focus, GrabStartData, MotionEvent, RelativeMotionEvent,
        },
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Rectangle, SERIAL_COUNTER},
    wayland::pointer_constraints::{with_pointer_constraint, PointerConstraint},
};

use crate::{
    grabs::{resize_grab::ResizeEdge, MoveSurfaceGrab, ResizeSurfaceGrab},
    state::Opela,
};

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;

/// Raccourcis du compositeur, interceptés avant les clients.
enum Action {
    Quit,
    CycleWindows,
    SwitchVt(i32),
}

impl Opela {
    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        self.schedule_render();
        match event {
            InputEvent::Keyboard { event, .. } => {
                self.on_key(event.key_code(), event.state(), Event::time_msec(&event))
            }
            InputEvent::PointerMotion { event, .. } => self.on_relative_motion::<I>(&event),
            InputEvent::PointerMotionAbsolute { event, .. } => {
                // L'écran virtuel est l'union des écrans (tablette, écran tactile, souris absolue des VM).
                let Some(area) = self.outputs_bounds() else {
                    return;
                };
                let pos = event.position_transformed(area.size) + area.loc.to_f64();
                self.move_pointer(pos, event.time_msec());
            }
            InputEvent::PointerButton { event, .. } => {
                self.on_button(event.button_code(), event.state(), event.time_msec())
            }
            InputEvent::PointerAxis { event, .. } => self.on_axis::<I>(&event),
            _ => {}
        }
    }

    fn on_key(&mut self, code: smithay::input::keyboard::Keycode, state: KeyState, time: u32) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        let action = keyboard.input::<Action, _>(self, code, state, serial, time, |_, modifiers, handle| {
            if state != KeyState::Pressed {
                return FilterResult::Forward;
            }
            let sym = handle.modified_sym().raw();
            if (keysyms::KEY_XF86Switch_VT_1..=keysyms::KEY_XF86Switch_VT_12).contains(&sym) {
                return FilterResult::Intercept(Action::SwitchVt(
                    (sym - keysyms::KEY_XF86Switch_VT_1 + 1) as i32,
                ));
            }
            if modifiers.alt && sym == keysyms::KEY_Escape {
                return FilterResult::Intercept(Action::Quit);
            }
            if modifiers.alt && sym == keysyms::KEY_Tab {
                return FilterResult::Intercept(Action::CycleWindows);
            }
            FilterResult::Forward
        });
        match action {
            // Quitter la session verrouillée contournerait le verrou.
            Some(Action::Quit) if !self.locked => self.loop_signal.stop(),
            Some(Action::Quit) => {}
            Some(Action::CycleWindows) => self.cycle_windows(),
            Some(Action::SwitchVt(vt)) => {
                // Seulement sur une vraie session (libseat) ; ignoré dans une fenêtre imbriquée.
                if let Some(session) = self.session.as_mut() {
                    use smithay::backend::session::Session;
                    if let Err(e) = session.change_vt(vt) {
                        tracing::warn!("changement de VT {vt} : {e}");
                    }
                }
            }
            None => {}
        }
    }

    /// Déplace le pointeur et informe le client sous le curseur.
    pub fn move_pointer(&mut self, location: smithay::utils::Point<f64, smithay::utils::Logical>, time: u32) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let under = self.surface_under(location);
        if under.is_none() && !pointer.is_grabbed() {
            self.cursor_status = CursorImageStatus::default_named();
        }
        pointer.motion(
            self,
            under.clone(),
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(self);

        // Une contrainte en attente (verrou, confinement) s'active dès que le pointeur est dans sa région.
        if let Some((surface, origin)) = under {
            with_pointer_constraint(&surface, &pointer, |constraint| {
                if let Some(c) = constraint {
                    let inside = c
                        .region()
                        .is_none_or(|r| r.contains((location - origin).to_i32_round()));
                    if !c.is_active() && inside {
                        c.activate();
                    }
                }
            });
        }
    }

    /// Rectangle englobant tous les écrans.
    pub fn outputs_bounds(&self) -> Option<Rectangle<i32, Logical>> {
        self.space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o))
            .reduce(|a, b| a.merge(b))
    }

    fn on_relative_motion<I: InputBackend>(&mut self, event: &I::PointerMotionEvent) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let location = pointer.current_location();
        let under = self.surface_under(location);

        // Contrainte active sur la surface sous le pointeur ?
        let mut locked = false;
        let mut confined = None;
        if let Some((surface, origin)) = &under {
            with_pointer_constraint(surface, &pointer, |constraint| {
                let Some(c) = constraint else { return };
                let inside = c
                    .region()
                    .is_none_or(|r| r.contains((location - *origin).to_i32_round()));
                if !c.is_active() || !inside {
                    return;
                }
                match &*c {
                    PointerConstraint::Locked(_) => locked = true,
                    PointerConstraint::Confined(conf) => confined = Some(conf.region().cloned()),
                }
            });
        }

        // Le client reçoit toujours le mouvement relatif, même si le curseur est verrouillé.
        pointer.relative_motion(
            self,
            under.clone(),
            &RelativeMotionEvent {
                delta: event.delta(),
                delta_unaccel: event.delta_unaccel(),
                utime: event.time(),
            },
        );
        if locked {
            pointer.frame(self);
            return;
        }

        let target = self.clamp_to_outputs(location + event.delta());
        if let (Some(region), Some((surface, origin))) = (confined, &under) {
            let new_under = self.surface_under(target);
            let same_surface = new_under.as_ref().map(|(s, _)| s) == Some(surface);
            let in_region = region.is_none_or(|r| r.contains((target - *origin).to_i32_round()));
            if !same_surface || !in_region {
                pointer.frame(self);
                return;
            }
        }
        self.move_pointer(target, event.time_msec());
    }

    fn on_button(&mut self, button: u32, state: ButtonState, time: u32) {
        let (Some(pointer), Some(keyboard)) = (self.seat.get_pointer(), self.seat.get_keyboard()) else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();

        if state == ButtonState::Pressed && !pointer.is_grabbed() && !self.locked {
            let pos = pointer.current_location();
            let alt = keyboard.modifier_state().alt;
            let window = self.space.element_under(pos).map(|(w, l)| (w.clone(), l));

            if alt && (button == BTN_LEFT || button == BTN_RIGHT) {
                // Alt + glisser : bouton gauche déplace, droit redimensionne (coin le plus proche).
                if let Some((window, loc)) = window {
                    self.focus_window(&window);
                    let start = GrabStartData {
                        focus: None,
                        button,
                        location: pos,
                    };
                    if button == BTN_LEFT {
                        if self.is_maximized(&window) {
                            self.set_maximized(&window, false);
                        }
                        let initial_window_location = self.space.element_location(&window).unwrap_or(loc);
                        let grab = MoveSurfaceGrab {
                            start_data: start,
                            window,
                            initial_window_location,
                        };
                        pointer.set_grab(self, grab, serial, Focus::Clear);
                    } else {
                        let rect = Rectangle::new(loc, window.geometry().size);
                        let center = rect.loc.to_f64() + rect.size.to_f64().downscale(2.0).to_point();
                        let mut edges = if pos.x < center.x {
                            ResizeEdge::LEFT
                        } else {
                            ResizeEdge::RIGHT
                        };
                        edges |= if pos.y < center.y {
                            ResizeEdge::TOP
                        } else {
                            ResizeEdge::BOTTOM
                        };
                        let grab = ResizeSurfaceGrab::start(start, window, edges, rect);
                        pointer.set_grab(self, grab, serial, Focus::Clear);
                    }
                    // L'appui est enregistré par le grab, qui ne le transmet à aucun client.
                    pointer.button(
                        self,
                        &ButtonEvent {
                            button,
                            state,
                            serial,
                            time,
                        },
                    );
                    pointer.frame(self);
                    return;
                }
            }

            // Le focus clavier précède le clic : le client connaît les modificateurs (Ctrl+clic).
            let over_layer = self.layer_above_windows(pos).is_some();
            match window {
                Some((window, _)) if !over_layer => self.focus_window(&window),
                _ => {
                    if let Some(layer) = self.focusable_layer_under(pos) {
                        self.unfocus_windows();
                        keyboard.set_focus(self, Some(layer), serial);
                    } else if !over_layer {
                        self.unfocus_windows();
                        keyboard.set_focus(self, Option::<WlSurface>::None, serial);
                    }
                }
            }
        }

        pointer.button(
            self,
            &ButtonEvent {
                button,
                state,
                serial,
                time,
            },
        );
        pointer.frame(self);
    }

    fn on_axis<I: InputBackend>(&mut self, event: &I::PointerAxisEvent) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let source = event.source();
        let amount = |axis| {
            event
                .amount(axis)
                .unwrap_or_else(|| event.amount_v120(axis).unwrap_or(0.0) * 15.0 / 120.)
        };
        let mut frame = AxisFrame::new(event.time_msec()).source(source);
        for axis in [Axis::Horizontal, Axis::Vertical] {
            let value = amount(axis);
            if value != 0.0 {
                frame = frame.value(axis, value);
                if let Some(discrete) = event.amount_v120(axis) {
                    frame = frame.v120(axis, discrete as i32);
                }
            }
            if source == AxisSource::Finger && event.amount(axis) == Some(0.0) {
                frame = frame.stop(axis);
            }
        }
        pointer.axis(self, frame);
        pointer.frame(self);
    }
}
