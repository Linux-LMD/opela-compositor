use std::{ffi::OsString, process::Stdio, sync::Arc, time::Duration};

use smithay::{
    backend::{
        renderer::damage::OutputDamageTracker, renderer::gles::GlesRenderer,
        session::libseat::LibSeatSession, winit::WinitGraphicsBackend,
    },
    desktop::{layer_map_for_output, LayerSurface, PopupManager, Space, Window, WindowSurfaceType},
    input::{keyboard::XkbConfig, pointer::CursorImageStatus, Seat, SeatState},
    output::{Output, Scale as OutputScale},
    reexports::{
        calloop::{
            generic::Generic,
            timer::{TimeoutAction, Timer},
            EventLoop, Interest, LoopHandle, LoopSignal, Mode, PostAction,
        },
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
            Display, DisplayHandle,
        },
    },
    utils::{Clock, Logical, Monotonic, Point, Rectangle},
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        cursor_shape::CursorShapeManagerState,
        dmabuf::{DmabufGlobal, DmabufState},
        drm_syncobj::DrmSyncobjState,
        fractional_scale::FractionalScaleManagerState,
        output::OutputManagerState,
        pointer_constraints::PointerConstraintsState,
        relative_pointer::RelativePointerManagerState,
        selection::{data_device::DataDeviceState, primary_selection::PrimarySelectionState},
        session_lock::{LockSurface, SessionLockManagerState},
        shell::{
            wlr_layer::{Layer as WlrLayer, WlrLayerShellState},
            xdg::{decoration::XdgDecorationState, XdgShellState},
        },
        shm::ShmState,
        socket::ListeningSocketSource,
        viewporter::ViewporterState,
        xdg_activation::XdgActivationState,
        xwayland_shell::XWaylandShellState,
    },
    xwayland::{X11Wm, XWayland, XWaylandEvent},
};

use opela::settings::{DesktopSettings, Watcher};

use crate::{cursor::Cursor, outputs, udev::UdevData};

/// Données du backend imbriqué (fenêtre winit).
pub struct WinitData {
    pub backend: WinitGraphicsBackend<GlesRenderer>,
    pub damage_tracker: OutputDamageTracker,
    pub output: Output,
}

pub struct Opela {
    pub start_time: std::time::Instant,
    pub clock: Clock<Monotonic>,
    pub socket_name: OsString,
    pub display_handle: DisplayHandle,
    pub loop_handle: LoopHandle<'static, Opela>,
    pub loop_signal: LoopSignal,

    pub space: Space<Window>,
    pub popups: PopupManager,

    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Opela>,
    pub data_device_state: DataDeviceState,
    pub dmabuf_state: DmabufState,
    pub dmabuf_global: Option<DmabufGlobal>,
    /// Synchronisation explicite (`wp_linux_drm_syncobj`) : seulement si le GPU le permet.
    pub syncobj_state: Option<DrmSyncobjState>,
    pub xwayland_shell_state: XWaylandShellState,
    pub primary_selection_state: PrimarySelectionState,
    pub fractional_scale_state: FractionalScaleManagerState,
    pub viewporter_state: ViewporterState,
    pub xdg_decoration_state: XdgDecorationState,
    pub xdg_activation_state: XdgActivationState,
    pub cursor_shape_state: CursorShapeManagerState,
    pub relative_pointer_state: RelativePointerManagerState,
    pub pointer_constraints_state: PointerConstraintsState,
    pub session_lock_state: SessionLockManagerState,

    /// Session verrouillée : seules les surfaces de verrouillage sont affichées et reçoivent les entrées.
    pub locked: bool,
    pub lock_surfaces: Vec<(Output, LockSurface)>,
    /// Fenêtres réduites (hors de l'espace) ; Alt+Tab ou une activation les restaure.
    pub minimized: Vec<Window>,
    pub foreign_toplevel: crate::foreign_toplevel::ForeignToplevelState,

    pub seat: Seat<Self>,
    pub cursor_status: CursorImageStatus,
    pub cursor: Cursor,

    pub winit: Option<WinitData>,
    pub udev: Option<UdevData>,
    pub session: Option<LibSeatSession>,

    pub settings: DesktopSettings,
    settings_watcher: Watcher,

    pub xwm: Option<X11Wm>,
    pub xdisplay: Option<u32>,
    /// Commandes `-s` pas encore lancées.
    pub startup: Vec<String>,
}

impl Opela {
    pub fn new(event_loop: &mut EventLoop<'static, Self>, display: Display<Self>) -> Self {
        let dh = display.handle();
        let settings_path = opela::settings::settings_file();
        let settings = DesktopSettings::load(&settings_path);

        let mut seat_state = SeatState::new();
        let mut seat: Seat<Self> = seat_state.new_wl_seat(&dh, "seat0");
        let xkb = XkbConfig {
            layout: &settings.keyboard_layout,
            ..Default::default()
        };
        // Une disposition inconnue ne doit pas empêcher de démarrer : on retombe sur celle du système.
        if seat
            .add_keyboard(xkb, settings.repeat_delay, settings.repeat_rate)
            .is_err()
        {
            tracing::error!("disposition clavier inconnue : {}", settings.keyboard_layout);
            seat.add_keyboard(XkbConfig::default(), settings.repeat_delay, settings.repeat_rate)
                .expect("keymap par défaut");
        }
        seat.add_pointer();

        let socket_name = Self::init_wayland_listener(display, event_loop);

        let mut state = Self {
            start_time: std::time::Instant::now(),
            clock: Clock::new(),
            socket_name,
            display_handle: dh.clone(),
            loop_handle: event_loop.handle(),
            loop_signal: event_loop.get_signal(),
            space: Space::default(),
            popups: PopupManager::default(),
            compositor_state: CompositorState::new::<Self>(&dh),
            xdg_shell_state: XdgShellState::new::<Self>(&dh),
            layer_shell_state: WlrLayerShellState::new::<Self>(&dh),
            shm_state: ShmState::new::<Self>(&dh, vec![]),
            output_manager_state: OutputManagerState::new_with_xdg_output::<Self>(&dh),
            seat_state,
            data_device_state: DataDeviceState::new::<Self>(&dh),
            dmabuf_state: DmabufState::new(),
            dmabuf_global: None,
            syncobj_state: None,
            xwayland_shell_state: XWaylandShellState::new::<Self>(&dh),
            primary_selection_state: PrimarySelectionState::new::<Self>(&dh),
            fractional_scale_state: FractionalScaleManagerState::new::<Self>(&dh),
            viewporter_state: ViewporterState::new::<Self>(&dh),
            xdg_decoration_state: XdgDecorationState::new::<Self>(&dh),
            xdg_activation_state: XdgActivationState::new::<Self>(&dh),
            cursor_shape_state: CursorShapeManagerState::new::<Self>(&dh),
            relative_pointer_state: RelativePointerManagerState::new::<Self>(&dh),
            pointer_constraints_state: PointerConstraintsState::new::<Self>(&dh),
            session_lock_state: SessionLockManagerState::new::<Self, _>(&dh, |_| true),
            locked: false,
            lock_surfaces: Vec::new(),
            minimized: Vec::new(),
            foreign_toplevel: crate::foreign_toplevel::ForeignToplevelState::new(&dh),
            seat,
            cursor_status: CursorImageStatus::default_named(),
            cursor: Cursor::load(),
            winit: None,
            udev: None,
            session: None,
            settings,
            settings_watcher: Watcher::new(settings_path),
            xwm: None,
            xdisplay: None,
            startup: Vec::new(),
        };
        state.watch_settings();
        state
    }

    fn init_wayland_listener(display: Display<Self>, event_loop: &mut EventLoop<'static, Self>) -> OsString {
        let socket = ListeningSocketSource::new_auto().expect("socket Wayland");
        let name = socket.socket_name().to_os_string();
        let handle = event_loop.handle();

        handle
            .insert_source(socket, |stream, _, state| {
                if let Err(e) = state
                    .display_handle
                    .insert_client(stream, Arc::new(ClientState::default()))
                {
                    tracing::warn!("client refusé : {e}");
                }
            })
            .expect("source du socket");

        handle
            .insert_source(
                Generic::new(display, Interest::READ, Mode::Level),
                |_, display, state| {
                    // Sûr : le Display vit autant que la source et n'est jamais détruit ici.
                    if let Err(e) = unsafe { display.get_mut().dispatch_clients(state) } {
                        tracing::error!("dispatch_clients : {e}");
                    }
                    Ok(PostAction::Continue)
                },
            )
            .expect("source du display");
        name
    }

    // ------------------------------------------------------------------ Réglages
    /// Relit `desktop.ini` quand il change (Paramètres l'écrit atomiquement) : sondage toutes les 500 ms.
    fn watch_settings(&mut self) {
        let timer = Timer::from_duration(Duration::from_millis(500));
        let _ = self.loop_handle.insert_source(timer, |_, _, state| {
            if let Some(new) = state.settings_watcher.poll() {
                state.reload_settings(new);
            }
            TimeoutAction::ToDuration(Duration::from_millis(500))
        });
    }

    pub fn reload_settings(&mut self, new: DesktopSettings) {
        if new == self.settings {
            return;
        }
        tracing::info!("réglages rechargés");
        let layout_changed = new.keyboard_layout != self.settings.keyboard_layout;
        self.settings = new;

        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.change_repeat_info(self.settings.repeat_rate, self.settings.repeat_delay);
            if layout_changed {
                let layout = self.settings.keyboard_layout.clone();
                let config = XkbConfig {
                    layout: &layout,
                    ..Default::default()
                };
                if let Err(e) = keyboard.set_xkb_config(self, config) {
                    tracing::error!("disposition clavier inconnue : {layout} ({e:?})");
                }
            }
        }
        let outputs: Vec<Output> = self.space.outputs().cloned().collect();
        for output in outputs {
            self.apply_output_settings(&output);
        }
    }

    /// Échelle (tous backends) puis mode (DRM seulement : une fenêtre imbriquée n'en a pas).
    pub fn apply_output_settings(&mut self, output: &Output) {
        let scale = OutputScale::Fractional(self.settings.display_scale);
        if (output.current_scale().fractional_scale() - self.settings.display_scale).abs() > 1e-6 {
            output.change_current_state(None, None, Some(scale), None);
        }
        if let Some((w, h, r)) = outputs::parse_mode(&self.settings.display_mode) {
            crate::udev::apply_mode(self, output, (w, h, r));
        }
        layer_map_for_output(output).arrange();
        self.layout_outputs();
        self.publish_outputs();
        self.update_fractional_scales();
        self.schedule_render();
    }

    /// État de verrouillage à passer au rendu d'un écran.
    pub fn lock_state(&self, output: &Output) -> crate::render::LockState {
        self.locked.then(|| {
            self.lock_surfaces
                .iter()
                .find(|(o, s)| o == output && s.alive())
                .map(|(_, s)| s.wl_surface().clone())
        })
    }

    /// Annonce à chaque surface l'échelle (fractionnaire) de l'écran où elle se trouve.
    pub fn update_fractional_scales(&self) {
        use smithay::wayland::fractional_scale::with_fractional_scale;
        for output in self.space.outputs() {
            let scale = output.current_scale().fractional_scale();
            let set = |_: &WlSurface, states: &smithay::wayland::compositor::SurfaceData| {
                with_fractional_scale(states, |fs| fs.set_preferred_scale(scale));
            };
            for window in self.space.elements_for_output(output) {
                window.with_surfaces(set);
            }
            for layer in layer_map_for_output(output).layers() {
                layer.with_surfaces(set);
            }
        }
    }

    /// Replace les écrans côte à côte, de gauche à droite (la taille logique dépend de l'échelle).
    pub fn layout_outputs(&mut self) {
        let outputs: Vec<Output> = self.space.outputs().cloned().collect();
        let mut x = 0;
        for output in outputs {
            let Some(mode) = output.current_mode() else {
                continue;
            };
            let transform = output.current_transform();
            let size = transform
                .transform_size(mode.size)
                .to_f64()
                .to_logical(output.current_scale().fractional_scale())
                .to_i32_round::<i32>();
            self.space.map_output(&output, (x, 0));
            x += size.w;
        }
        self.fixup_windows();
    }

    /// Ramène dans la zone utile du premier écran les fenêtres qui ne sont plus sur aucun écran
    /// (écran débranché, résolution réduite).
    fn fixup_windows(&mut self) {
        let Some(first) = self.space.outputs().next().cloned() else {
            return;
        };
        let area = self.usable_area(&first);
        // Test géométrique direct : `outputs_for_element` n'est remis à jour que par `Space::refresh`.
        let screens: Vec<Rectangle<i32, Logical>> = self
            .space
            .outputs()
            .filter_map(|o| self.space.output_geometry(o))
            .collect();
        let lost: Vec<Window> = self
            .space
            .elements()
            .filter(|w| {
                self.space
                    .element_geometry(w)
                    .is_some_and(|g| !screens.iter().any(|s| s.overlaps(g)))
            })
            .cloned()
            .collect();
        for w in lost {
            self.space
                .map_element(w, area.loc + Point::<i32, Logical>::from((32, 32)), false);
        }
        if let Some(pointer) = self.seat.get_pointer() {
            let clamped = self.clamp_to_outputs(pointer.current_location());
            if clamped != pointer.current_location() {
                self.move_pointer(clamped, 0);
            }
        }
    }

    pub fn publish_outputs(&self) {
        let Some(output) = self.space.outputs().next() else {
            return;
        };
        let Some(mode) = output.current_mode() else {
            return;
        };
        let modes: Vec<_> = output
            .modes()
            .iter()
            .map(|m| (m.size.w, m.size.h, m.refresh))
            .collect();
        outputs::publish_outputs(&output.name(), mode.size.w, mode.size.h, &modes);
    }

    // ------------------------------------------------------------------ Écrans et surfaces
    /// Écran contenant `pos`, ou le plus proche.
    pub fn output_at(&self, pos: Point<f64, Logical>) -> Option<Output> {
        self.space
            .outputs()
            .min_by(|a, b| {
                let d = |o: &Output| {
                    let g = self.space.output_geometry(o).unwrap_or_default().to_f64();
                    let dx = (g.loc.x - pos.x).max(0.0).max(pos.x - (g.loc.x + g.size.w));
                    let dy = (g.loc.y - pos.y).max(0.0).max(pos.y - (g.loc.y + g.size.h));
                    dx * dx + dy * dy
                };
                d(a).total_cmp(&d(b))
            })
            .cloned()
    }

    /// Ramène `pos` dans l'union des écrans.
    pub fn clamp_to_outputs(&self, pos: Point<f64, Logical>) -> Point<f64, Logical> {
        let Some(output) = self.output_at(pos) else {
            return pos;
        };
        let Some(g) = self.space.output_geometry(&output) else {
            return pos;
        };
        let g = g.to_f64();
        // Dernier pixel inclus : le curseur ne doit pas sortir par le bord droit/bas.
        Point::from((
            pos.x.clamp(g.loc.x, g.loc.x + g.size.w - 1.0),
            pos.y.clamp(g.loc.y, g.loc.y + g.size.h - 1.0),
        ))
    }

    /// Zone libre de l'écran (hors barre) : origine des nouvelles fenêtres, cible de l'agrandissement.
    pub fn usable_area(&self, output: &Output) -> Rectangle<i32, Logical> {
        let origin = self.space.output_geometry(output).unwrap_or_default().loc;
        let mut zone = layer_map_for_output(output).non_exclusive_zone();
        zone.loc += origin;
        zone
    }

    /// Surface sous le pointeur, de haut en bas : Overlay, Top, fenêtres, Bottom, Background.
    pub fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        let output = self.space.outputs().find(|o| {
            self.space
                .output_geometry(o)
                .is_some_and(|g| g.to_f64().contains(pos))
        })?;
        let output_geo = self.space.output_geometry(output)?;
        let rel = pos - output_geo.loc.to_f64();
        let map = layer_map_for_output(output);

        let from_layer = |layer: &LayerSurface| {
            let loc = map.layer_geometry(layer)?.loc;
            layer
                .surface_under(rel - loc.to_f64(), WindowSurfaceType::ALL)
                .map(|(s, p)| (s, (p + loc + output_geo.loc).to_f64()))
        };
        for l in [WlrLayer::Overlay, WlrLayer::Top] {
            if let Some(hit) = map.layer_under(l, rel).and_then(from_layer) {
                return Some(hit);
            }
        }
        if let Some(hit) = self.space.element_under(pos).and_then(|(window, location)| {
            window
                .surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)
                .map(|(s, p)| (s, (p + location).to_f64()))
        }) {
            return Some(hit);
        }
        for l in [WlrLayer::Bottom, WlrLayer::Background] {
            if let Some(hit) = map.layer_under(l, rel).and_then(from_layer) {
                return Some(hit);
            }
        }
        None
    }

    fn layer_hit(&self, pos: Point<f64, Logical>, layers: &[WlrLayer]) -> Option<LayerSurface> {
        let output = self.output_at(pos)?;
        let geo = self.space.output_geometry(&output)?;
        let rel = pos - geo.loc.to_f64();
        let map = layer_map_for_output(&output);
        layers.iter().find_map(|l| map.layer_under(*l, rel)).cloned()
    }

    /// Couche Overlay/Top sous `pos` : elle capte le clic avant les fenêtres.
    pub fn layer_above_windows(&self, pos: Point<f64, Logical>) -> Option<LayerSurface> {
        self.layer_hit(pos, &[WlrLayer::Overlay, WlrLayer::Top])
    }

    /// Couche sous `pos`, toutes couches confondues, qui accepte le clavier.
    pub fn focusable_layer_under(&self, pos: Point<f64, Logical>) -> Option<WlSurface> {
        self.layer_hit(
            pos,
            &[
                WlrLayer::Overlay,
                WlrLayer::Top,
                WlrLayer::Bottom,
                WlrLayer::Background,
            ],
        )
        .filter(|l| l.can_receive_keyboard_focus())
        .map(|l| l.wl_surface().clone())
    }

    /// Frame callbacks : fenêtres visibles sur `output` et couches.
    pub fn send_frames(&self, output: &Output) {
        let time = self.start_time.elapsed();
        for window in self.space.elements_for_output(output) {
            window.send_frame(output, time, Some(Duration::ZERO), |_, _| Some(output.clone()));
        }
        for layer in layer_map_for_output(output).layers() {
            layer.send_frame(output, time, Some(Duration::ZERO), |_, _| Some(output.clone()));
        }
    }

    /// Fin d'image : ménage de l'espace, des popups, focus orphelin, envoi aux clients.
    pub fn after_frame(&mut self) {
        self.space.refresh();
        self.popups.cleanup();
        self.refocus_if_dead();
        self.refresh_pointer_focus();
        self.refresh_foreign_toplevels();
        let _ = self.display_handle.flush_clients();
    }

    /// Réévalue la surface sous le pointeur immobile (fenêtre fermée, réduite, verrou...) :
    /// le focus et la forme du curseur suivent sans attendre un mouvement.
    pub fn refresh_pointer_focus(&mut self) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        if pointer.is_grabbed() {
            return;
        }
        let location = pointer.current_location();
        let under = self.surface_under(location).map(|(s, _)| s);
        if under.as_ref() != pointer.current_focus().as_ref() {
            self.move_pointer(location, self.start_time.elapsed().as_millis() as u32);
        }
    }

    /// Demande un nouveau rendu (no-op en imbriqué : winit redessine en continu).
    pub fn schedule_render(&mut self) {
        if self.udev.is_some() {
            crate::udev::schedule_render(self);
        }
    }

    pub fn import_dmabuf(&mut self, dmabuf: &smithay::backend::allocator::dmabuf::Dmabuf) -> bool {
        use smithay::backend::renderer::ImportDma;
        if let Some(w) = self.winit.as_mut() {
            return w.backend.renderer().import_dmabuf(dmabuf, None).is_ok();
        }
        if let Some(u) = self.udev.as_mut() {
            return u.renderer.import_dmabuf(dmabuf, None).is_ok();
        }
        false
    }

    pub fn run_startup(&mut self) {
        for cmd in std::mem::take(&mut self.startup) {
            crate::spawn(&cmd);
        }
    }

    // ------------------------------------------------------------------ XWayland
    pub fn start_xwayland(&mut self) {
        let (xwayland, client) = match XWayland::spawn(
            &self.display_handle,
            None,
            std::iter::empty::<(String, String)>(),
            true,
            Stdio::null(),
            Stdio::null(),
            |_| (),
        ) {
            Ok(x) => x,
            Err(e) => {
                tracing::error!("XWayland indisponible : {e}");
                self.run_startup();
                return;
            }
        };
        let handle = self.loop_handle.clone();
        let res = self
            .loop_handle
            .insert_source(xwayland, move |event, _, state| match event {
                XWaylandEvent::Ready {
                    x11_socket,
                    display_number,
                } => {
                    match X11Wm::start_wm(handle.clone(), x11_socket, client.clone()) {
                        Ok(mut wm) => {
                            let image = crate::cursor::raw_default(&mut state.cursor);
                            if let Err(e) = wm.set_cursor(
                                &image.pixels_rgba,
                                (image.width as u16, image.height as u16).into(),
                                (image.xhot as u16, image.yhot as u16).into(),
                            ) {
                                tracing::warn!("curseur X11 : {e}");
                            }
                            state.xwm = Some(wm);
                            state.xdisplay = Some(display_number);
                            // Les clients lancés ensuite (-s) héritent de DISPLAY.
                            std::env::set_var("DISPLAY", format!(":{display_number}"));
                            tracing::info!("XWayland prêt sur :{display_number}");
                        }
                        Err(e) => tracing::error!("gestionnaire X11 : {e}"),
                    }
                    state.run_startup();
                }
                XWaylandEvent::Error => {
                    tracing::warn!("XWayland a planté au démarrage");
                    state.run_startup();
                }
            });
        if let Err(e) = res {
            tracing::error!("source XWayland : {e}");
            self.run_startup();
        }
    }
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}
