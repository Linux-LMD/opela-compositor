//! Backend imbriqué : une fenêtre winit dans la session Wayland/X11 actuelle (WSLg inclus).

use smithay::{
    backend::{
        renderer::{damage::OutputDamageTracker, gles::GlesRenderer},
        winit::{self, WinitEvent},
    },
    desktop::layer_map_for_output,
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::calloop::EventLoop,
    utils::Transform,
};

use crate::{
    render::output_elements,
    state::{Opela, WinitData},
};

pub fn init(
    event_loop: &mut EventLoop<'static, Opela>,
    state: &mut Opela,
) -> Result<(), Box<dyn std::error::Error>> {
    let (mut backend, winit) = winit::init::<GlesRenderer>()?;
    backend.window().set_cursor_visible(false); // le curseur est dessiné par le compositeur

    let mode = Mode {
        size: backend.window_size(),
        refresh: 60_000,
    };
    let output = Output::new(
        "winit".to_string(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Opela".into(),
            model: "Winit".into(),
        },
    );
    output.create_global::<Opela>(&state.display_handle);
    output.change_current_state(Some(mode), Some(Transform::Flipped180), None, Some((0, 0).into()));
    output.set_preferred(mode);
    output.add_mode(mode);
    state.space.map_output(&output, (0, 0));

    state.dmabuf_global = Some({
        use smithay::backend::renderer::ImportDma;
        let formats = backend.renderer().dmabuf_formats();
        state
            .dmabuf_state
            .create_global::<Opela>(&state.display_handle, formats)
    });

    state.winit = Some(WinitData {
        damage_tracker: OutputDamageTracker::from_output(&output),
        backend,
        output: output.clone(),
    });
    state.apply_output_settings(&output);

    std::env::set_var("WAYLAND_DISPLAY", &state.socket_name);

    event_loop
        .handle()
        .insert_source(winit, |event, _, state| match event {
            WinitEvent::Resized { size, .. } => {
                let Some(w) = state.winit.as_ref() else {
                    return;
                };
                let output = w.output.clone();
                let mode = Mode {
                    size,
                    refresh: 60_000,
                };
                output.change_current_state(Some(mode), None, None, None);
                output.add_mode(mode);
                output.set_preferred(mode);
                layer_map_for_output(&output).arrange();
                state.layout_outputs();
                state.publish_outputs();
            }
            WinitEvent::Input(event) => state.process_input_event(event),
            WinitEvent::Redraw => redraw(state),
            WinitEvent::CloseRequested => state.loop_signal.stop(),
            _ => {}
        })?;
    Ok(())
}

fn redraw(state: &mut Opela) {
    let pointer = state
        .seat
        .get_pointer()
        .map(|p| p.current_location())
        .unwrap_or_default();
    let time = state.start_time.elapsed();
    let Some(output) = state.winit.as_ref().map(|w| w.output.clone()) else {
        return;
    };
    let lock = state.lock_state(&output);
    let Some(w) = state.winit.as_mut() else {
        return;
    };

    let age = w.backend.buffer_age().unwrap_or(0);
    let damage = match w.backend.bind() {
        Ok((renderer, mut framebuffer)) => {
            let (elements, clear) = output_elements(
                &mut state.cursor,
                &mut state.cursor_status,
                renderer,
                &state.space,
                &w.output,
                pointer,
                time,
                lock,
            );
            match w
                .damage_tracker
                .render_output(renderer, &mut framebuffer, age, &elements, clear)
            {
                Ok(result) => result.damage.cloned(),
                Err(e) => {
                    tracing::warn!("rendu : {e:?}");
                    None
                }
            }
        }
        Err(e) => {
            tracing::warn!("bind : {e:?}");
            None
        }
    };
    if let Err(e) = w.backend.submit(damage.as_deref()) {
        tracing::warn!("submit : {e:?}");
    }
    let output = w.output.clone();

    state.send_frames(&output);
    state.after_frame();

    if let Some(w) = state.winit.as_ref() {
        w.backend.window().request_redraw();
    }
}
