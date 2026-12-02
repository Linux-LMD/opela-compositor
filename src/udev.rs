//! Backend réel : session libseat, DRM/KMS (un GPU : le principal), libinput, branchement à chaud des écrans.
//!
//! Limites : pas de multi-GPU, pas de baux DRM (VR), pas de tampons de synchronisation explicite.

use std::{collections::HashMap, time::Duration};

use smithay::{
    backend::{
        allocator::{
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Fourcc,
        },
        drm::{
            compositor::FrameFlags,
            exporter::gbm::GbmFramebufferExporter,
            output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements},
            DrmDevice, DrmDeviceFd, DrmEvent, DrmNode,
        },
        egl::{context::ContextPriority, EGLContext, EGLDisplay},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{gles::GlesRenderer, ImportDma, ImportMemWl},
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{all_gpus, primary_gpu, UdevBackend, UdevEvent},
    },
    desktop::layer_map_for_output,
    output::{Mode as WlMode, Output, PhysicalProperties, Scale as OutputScale},
    reexports::{
        calloop::{
            timer::{TimeoutAction, Timer},
            EventLoop,
        },
        drm::control::{connector, crtc, ModeTypeFlags},
        input::{DeviceCapability, Libinput},
        rustix::fs::OFlags,
        wayland_server::backend::GlobalId,
    },
    utils::DeviceFd,
};
use smithay_drm_extras::{
    display_info,
    drm_scanner::{DrmScanEvent, DrmScanner},
};

use crate::{
    render::{output_elements, OutputRenderElements},
    state::Opela,
};

use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;

type Elements = OutputRenderElements<GlesRenderer, WaylandSurfaceRenderElement<GlesRenderer>>;
type Manager =
    DrmOutputManager<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;
type Drm = DrmOutput<GbmAllocator<DrmDeviceFd>, GbmFramebufferExporter<DrmDeviceFd>, (), DrmDeviceFd>;

/// Délai du rendu de secours quand l'écran est au repos.
const IDLE_POLL: Duration = Duration::from_millis(100);

const COLOR_FORMATS: &[Fourcc] = &[
    Fourcc::Abgr2101010,
    Fourcc::Argb2101010,
    Fourcc::Abgr8888,
    Fourcc::Argb8888,
];

#[derive(Debug, PartialEq)]
struct OutputId {
    crtc: crtc::Handle,
}

struct Surface {
    output: Output,
    global: GlobalId,
    drm_output: Drm,
    modes: Vec<smithay::reexports::drm::control::Mode>,
    /// Un rendu est déjà planifié (minuteur) : évite d'en empiler plusieurs.
    repaint_pending: bool,
    /// Une image attend son vblank : le prochain rendu partira de `frame_finished`.
    in_flight: bool,
}

struct Device {
    manager: Manager,
    scanner: DrmScanner,
    surfaces: HashMap<crtc::Handle, Surface>,
}

pub struct UdevData {
    pub renderer: GlesRenderer,
    /// Session inactive (autre VT) : aucun rendu possible.
    paused: bool,
    device: Option<Device>,
    libinput: Libinput,
}

pub fn init(event_loop: &mut EventLoop<'static, Opela>, state: &mut Opela) -> Result<(), String> {
    let (session, notifier) = LibSeatSession::new().map_err(|e| format!("session libseat : {e}"))?;
    let seat_name = session.seat();

    let gpu_path = primary_gpu(&seat_name)
        .ok()
        .flatten()
        .or_else(|| all_gpus(&seat_name).ok().and_then(|v| v.into_iter().next()))
        .ok_or("aucun GPU trouvé")?;
    let node = DrmNode::from_path(&gpu_path).map_err(|e| format!("{}: {e}", gpu_path.display()))?;
    tracing::info!("GPU principal : {}", gpu_path.display());

    let mut libinput =
        Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
    libinput
        .udev_assign_seat(&seat_name)
        .map_err(|_| "libinput : assignation du siège impossible")?;

    state.session = Some(session.clone());

    // --- Périphérique DRM principal + rendu GLES
    let fd = session
        .clone()
        .open(
            &gpu_path,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        )
        .map_err(|e| format!("ouverture de {} : {e}", gpu_path.display()))?;
    let fd = DrmDeviceFd::new(DeviceFd::from(fd));
    let (drm, drm_notifier) = DrmDevice::new(fd.clone(), true).map_err(|e| format!("DRM : {e}"))?;
    let gbm = GbmDevice::new(fd).map_err(|e| format!("GBM : {e}"))?;
    let egl = unsafe { EGLDisplay::new(gbm.clone()) }.map_err(|e| format!("EGL : {e}"))?;
    let context =
        EGLContext::new_with_priority(&egl, ContextPriority::High).map_err(|e| format!("EGL : {e}"))?;
    let renderer = unsafe { GlesRenderer::new(context) }.map_err(|e| format!("GLES : {e}"))?;

    state.shm_state.update_formats(renderer.shm_formats());
    state.dmabuf_global = Some(
        state
            .dmabuf_state
            .create_global::<Opela>(&state.display_handle, renderer.dmabuf_formats()),
    );

    let allocator = GbmAllocator::new(gbm.clone(), GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT);
    let exporter = GbmFramebufferExporter::new(gbm.clone(), node.into());
    let render_formats = renderer.egl_context().dmabuf_render_formats().clone();
    let manager = DrmOutputManager::new(
        drm,
        allocator,
        exporter,
        Some(gbm),
        COLOR_FORMATS.iter().copied(),
        render_formats,
    );

    event_loop
        .handle()
        .insert_source(drm_notifier, move |event, _, state| match event {
            DrmEvent::VBlank(crtc) => frame_finished(state, crtc),
            DrmEvent::Error(e) => tracing::error!("DRM : {e:?}"),
        })
        .map_err(|e| format!("source DRM : {e}"))?;

    // Synchronisation explicite : seulement si le noyau sait attendre un syncobj par eventfd.
    let import_device = manager.device().device_fd().clone();
    if smithay::wayland::drm_syncobj::supports_syncobj_eventfd(&import_device) {
        state.syncobj_state = Some(smithay::wayland::drm_syncobj::DrmSyncobjState::new::<Opela>(
            &state.display_handle,
            import_device,
        ));
        tracing::info!("synchronisation explicite (drm_syncobj) activée");
    }

    state.udev = Some(UdevData {
        renderer,
        paused: false,
        device: Some(Device {
            manager,
            scanner: DrmScanner::new(),
            surfaces: HashMap::new(),
        }),
        libinput: libinput.clone(),
    });

    // --- Entrées
    let input = LibinputInputBackend::new(libinput.clone());
    event_loop
        .handle()
        .insert_source(input, |event, _, state| {
            use smithay::backend::input::InputEvent;
            if let InputEvent::DeviceAdded { device } = &event {
                let mut device = device.clone();
                if device.has_capability(DeviceCapability::Pointer) {
                    // Touchpads : toucher pour cliquer, défilement naturel désactivé (comportement classique).
                    let _ = device.config_tap_set_enabled(true);
                }
            }
            state.process_input_event(event);
        })
        .map_err(|e| format!("source libinput : {e}"))?;

    // --- Session (changement de VT) : on suspend tout puis on relance les rendus.
    event_loop
        .handle()
        .insert_source(notifier, move |event, _, state| match event {
            SessionEvent::PauseSession => {
                tracing::info!("session suspendue");
                if let Some(u) = state.udev.as_mut() {
                    u.paused = true;
                    u.libinput.suspend();
                    if let Some(d) = u.device.as_mut() {
                        d.manager.pause();
                    }
                }
            }
            SessionEvent::ActivateSession => {
                tracing::info!("session reprise");
                if let Some(u) = state.udev.as_mut() {
                    u.paused = false;
                    if let Err(()) = u.libinput.resume() {
                        tracing::error!("libinput : reprise impossible");
                    }
                    if let Some(d) = u.device.as_mut() {
                        if let Err(e) = d.manager.activate(false) {
                            tracing::error!("DRM : réactivation impossible : {e}");
                        }
                        // Les images en vol sont perdues avec la session.
                        for surface in d.surfaces.values_mut() {
                            surface.in_flight = false;
                        }
                    }
                }
                let crtcs: Vec<_> = state
                    .udev
                    .as_ref()
                    .and_then(|u| u.device.as_ref())
                    .map(|d| d.surfaces.keys().copied().collect())
                    .unwrap_or_default();
                for crtc in crtcs {
                    render(state, crtc);
                }
            }
        })
        .map_err(|e| format!("source session : {e}"))?;

    // --- Branchement à chaud des écrans du GPU principal (les autres GPU sont ignorés)
    let udev = UdevBackend::new(&seat_name).map_err(|e| format!("udev : {e}"))?;
    event_loop
        .handle()
        .insert_source(udev, move |event, _, state| match event {
            UdevEvent::Changed { device_id } if device_id == node.dev_id() => scan_connectors(state),
            UdevEvent::Added { device_id, path } if device_id != node.dev_id() => {
                tracing::info!("GPU supplémentaire ignoré : {}", path.display());
            }
            _ => {}
        })
        .map_err(|e| format!("source udev : {e}"))?;

    scan_connectors(state);
    if state.space.outputs().next().is_none() {
        return Err("aucun écran connecté".into());
    }
    std::env::set_var("WAYLAND_DISPLAY", &state.socket_name);
    Ok(())
}

/// Mode exactement demandé (taille et rafraîchissement à 0,5 Hz près).
fn find_mode(
    modes: &[smithay::reexports::drm::control::Mode],
    (w, h, r): (i32, i32, i32),
) -> Option<smithay::reexports::drm::control::Mode> {
    modes.iter().copied().find(|m| {
        let (mw, mh) = m.size();
        let refresh = WlMode::from(*m).refresh;
        i32::from(mw) == w && i32::from(mh) == h && (refresh - r).abs() < 500
    })
}

/// Mode des réglages s'il existe, sinon le mode préféré de l'écran.
fn pick_mode(
    modes: &[smithay::reexports::drm::control::Mode],
    wanted: Option<(i32, i32, i32)>,
) -> Option<smithay::reexports::drm::control::Mode> {
    if let Some(wanted) = wanted {
        if let Some(m) = find_mode(modes, wanted) {
            return Some(m);
        }
        tracing::warn!(
            "mode {}x{}@{} indisponible, mode préféré utilisé",
            wanted.0,
            wanted.1,
            wanted.2
        );
    }
    modes
        .iter()
        .copied()
        .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
        .or_else(|| modes.first().copied())
}

fn scan_connectors(state: &mut Opela) {
    let Some(udev) = state.udev.as_mut() else {
        return;
    };
    let Some(device) = udev.device.as_mut() else {
        return;
    };
    let events = match device.scanner.scan_connectors(device.manager.device()) {
        Ok(r) => r.into_iter().collect::<Vec<_>>(),
        Err(e) => {
            tracing::warn!("scan des connecteurs : {e}");
            return;
        }
    };
    for event in events {
        match event {
            DrmScanEvent::Connected {
                connector,
                crtc: Some(crtc),
            } => connector_connected(state, connector, crtc),
            DrmScanEvent::Disconnected { crtc: Some(crtc), .. } => connector_disconnected(state, crtc),
            _ => {}
        }
    }
    state.layout_outputs();
    state.publish_outputs();
}

fn connector_connected(state: &mut Opela, connector: connector::Info, crtc: crtc::Handle) {
    let settings = state.settings.clone();
    let dh = state.display_handle.clone();
    let Some(udev) = state.udev.as_mut() else {
        return;
    };
    let Some(device) = udev.device.as_mut() else {
        return;
    };

    let name = format!("{}-{}", connector.interface().as_str(), connector.interface_id());
    let modes = connector.modes().to_vec();
    let Some(drm_mode) = pick_mode(&modes, crate::outputs::parse_mode(&settings.display_mode)) else {
        tracing::warn!("{name} : aucun mode");
        return;
    };

    let info = display_info::for_connector(device.manager.device(), connector.handle());
    let (w_mm, h_mm) = connector.size().unwrap_or((0, 0));
    let output = Output::new(
        name.clone(),
        PhysicalProperties {
            size: (w_mm as i32, h_mm as i32).into(),
            subpixel: connector.subpixel().into(),
            make: info
                .as_ref()
                .and_then(|i| i.make())
                .unwrap_or_else(|| "Inconnu".into()),
            model: info
                .as_ref()
                .and_then(|i| i.model())
                .unwrap_or_else(|| "Inconnu".into()),
        },
    );
    let global = output.create_global::<Opela>(&dh);
    for m in &modes {
        output.add_mode(WlMode::from(*m));
    }
    if let Some(preferred) = modes
        .iter()
        .find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED))
    {
        output.set_preferred(WlMode::from(*preferred));
    }
    output.change_current_state(
        Some(WlMode::from(drm_mode)),
        None,
        Some(OutputScale::Fractional(settings.display_scale)),
        None,
    );
    output.user_data().insert_if_missing(|| OutputId { crtc });

    let planes = device.manager.device().planes(&crtc).ok();
    let drm_output = match device.manager.initialize_output::<_, Elements>(
        crtc,
        drm_mode,
        &[connector.handle()],
        &output,
        planes,
        &mut udev.renderer,
        &DrmOutputRenderElements::default(),
    ) {
        Ok(o) => o,
        Err(e) => {
            tracing::warn!("{name} : initialisation impossible : {e}");
            dh.remove_global::<Opela>(global);
            return;
        }
    };
    tracing::info!("écran {name} : {}x{}", drm_mode.size().0, drm_mode.size().1);

    device.surfaces.insert(
        crtc,
        Surface {
            output: output.clone(),
            global,
            drm_output,
            modes,
            repaint_pending: false,
            in_flight: false,
        },
    );
    state.space.map_output(&output, (0, 0));
    layer_map_for_output(&output).arrange();
    state.loop_handle.insert_idle(move |state| render(state, crtc));
}

fn connector_disconnected(state: &mut Opela, crtc: crtc::Handle) {
    let Some(device) = state.udev.as_mut().and_then(|u| u.device.as_mut()) else {
        return;
    };
    if let Some(surface) = device.surfaces.remove(&crtc) {
        tracing::info!("écran {} débranché", surface.output.name());
        state.space.unmap_output(&surface.output);
        state.display_handle.remove_global::<Opela>(surface.global);
    }
}

/// Applique un mode demandé dans les réglages à l'écran `output` (si le matériel le propose).
pub fn apply_mode(state: &mut Opela, output: &Output, wanted: (i32, i32, i32)) {
    let Some(udev) = state.udev.as_mut() else {
        return;
    };
    let Some(device) = udev.device.as_mut() else {
        return;
    };
    let Some(id) = output.user_data().get::<OutputId>() else {
        return;
    };
    let Some(surface) = device.surfaces.get_mut(&id.crtc) else {
        return;
    };
    // Un mode absent n'est pas appliqué : on garde le mode courant plutôt que de revenir au préféré.
    let Some(mode) = find_mode(&surface.modes, wanted) else {
        tracing::warn!(
            "mode {}x{}@{} indisponible : mode courant conservé",
            wanted.0,
            wanted.1,
            wanted.2
        );
        return;
    };
    let wl_mode = WlMode::from(mode);
    if output.current_mode() == Some(wl_mode) {
        return;
    }
    match surface.drm_output.use_mode(
        mode,
        &mut udev.renderer,
        &DrmOutputRenderElements::<_, Elements>::default(),
    ) {
        Ok(()) => output.change_current_state(Some(wl_mode), None, None, None),
        Err(e) => tracing::warn!("changement de mode : {e}"),
    }
}

fn frame_finished(state: &mut Opela, crtc: crtc::Handle) {
    let Some(surface) = state
        .udev
        .as_mut()
        .and_then(|u| u.device.as_mut())
        .and_then(|d| d.surfaces.get_mut(&crtc))
    else {
        return;
    };
    surface.in_flight = false;
    if let Err(e) = surface.drm_output.frame_submitted() {
        tracing::warn!("frame_submitted : {e:?}");
    }
    render(state, crtc);
}

/// Planifie un rendu de chaque écran (contenu modifié : commit, entrée, réglage...).
/// Sans effet pour un écran dont l'image en vol repartira d'elle-même au vblank.
pub fn schedule_render(state: &mut Opela) {
    let crtcs: Vec<_> = state
        .udev
        .as_ref()
        .and_then(|u| u.device.as_ref())
        .map(|d| d.surfaces.keys().copied().collect())
        .unwrap_or_default();
    for crtc in crtcs {
        schedule(state, crtc, Duration::ZERO);
    }
}

fn schedule(state: &mut Opela, crtc: crtc::Handle, delay: Duration) {
    let Some(udev) = state.udev.as_mut() else {
        return;
    };
    if udev.paused {
        return;
    }
    let Some(surface) = udev.device.as_mut().and_then(|d| d.surfaces.get_mut(&crtc)) else {
        return;
    };
    if surface.in_flight || surface.repaint_pending {
        return;
    }
    surface.repaint_pending = true;
    let _ = state
        .loop_handle
        .insert_source(Timer::from_duration(delay), move |_, _, state| {
            render(state, crtc);
            TimeoutAction::Drop
        });
}

fn render(state: &mut Opela, crtc: crtc::Handle) {
    let pointer = state
        .seat
        .get_pointer()
        .map(|p| p.current_location())
        .unwrap_or_default();
    let time = state.start_time.elapsed();
    let Some(output) = state
        .udev
        .as_ref()
        .and_then(|u| u.device.as_ref())
        .and_then(|d| d.surfaces.get(&crtc))
        .map(|s| s.output.clone())
    else {
        return;
    };
    let lock = state.lock_state(&output);
    let Some(udev) = state.udev.as_mut() else {
        return;
    };
    if udev.paused {
        return;
    }
    let Some(surface) = udev.device.as_mut().and_then(|d| d.surfaces.get_mut(&crtc)) else {
        return;
    };
    surface.repaint_pending = false;

    let (elements, clear) = output_elements(
        &mut state.cursor,
        &mut state.cursor_status,
        &mut udev.renderer,
        &state.space,
        &surface.output,
        pointer,
        time,
        lock,
    );
    let output = surface.output.clone();

    // `true` : une image est partie, le prochain rendu viendra du vblank.
    let queued =
        match surface
            .drm_output
            .render_frame(&mut udev.renderer, &elements, clear, FrameFlags::DEFAULT)
        {
            Ok(result) if !result.is_empty => match surface.drm_output.queue_frame(()) {
                Ok(()) => true,
                Err(e) => {
                    tracing::warn!("queue_frame : {e:?}");
                    false
                }
            },
            Ok(_) => false,
            Err(e) => {
                tracing::warn!("render_frame : {e:?}");
                false
            }
        };
    drop(elements);
    surface.in_flight = queued;

    state.send_frames(&output);
    state.after_frame();

    if !queued {
        // Rien à afficher : pas de vblank à attendre. Les commits et les entrées relancent un rendu ;
        // ce filet lent rattrape ce qu'ils n'auraient pas signalé.
        schedule(state, crtc, IDLE_POLL);
    }
}
