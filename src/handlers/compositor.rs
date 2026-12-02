use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    delegate_compositor, delegate_shm,
    reexports::{
        calloop::Interest,
        wayland_server::{
            protocol::{wl_buffer, wl_surface::WlSurface},
            Client, Resource,
        },
    },
    wayland::{
        buffer::BufferHandler,
        compositor::{
            add_blocker, add_pre_commit_hook, get_parent, is_sync_subsurface, with_states, BufferAssignment,
            CompositorClientState, CompositorHandler, CompositorState, SurfaceAttributes,
        },
        dmabuf::get_dmabuf,
        drm_syncobj::DrmSyncobjCachedState,
        shm::{ShmHandler, ShmState},
    },
    xwayland::XWaylandClientData,
};

use super::xdg_shell;
use crate::{grabs::resize_grab, state::ClientState, Opela};

/// Une surface ne montre un nouveau tampon dmabuf qu'une fois le GPU du client fini d'y écrire :
/// point d'acquisition de la synchronisation explicite s'il y en a un, sinon le fichier dmabuf lui-même.
fn wait_for_buffer(state: &mut Opela, surface: &WlSurface) {
    let mut acquire_point = None;
    let dmabuf = with_states(surface, |data| {
        acquire_point.clone_from(
            &data
                .cached_state
                .get::<DrmSyncobjCachedState>()
                .pending()
                .acquire_point,
        );
        data.cached_state
            .get::<SurfaceAttributes>()
            .pending()
            .buffer
            .as_ref()
            .and_then(|assignment| match assignment {
                BufferAssignment::NewBuffer(buffer) => get_dmabuf(buffer).cloned().ok(),
                _ => None,
            })
    });
    let Some(dmabuf) = dmabuf else { return };
    let Some(client) = surface.client() else {
        return;
    };

    if let Some(point) = acquire_point {
        if let Ok((blocker, source)) = point.generate_blocker() {
            let client = client.clone();
            let res = state.loop_handle.insert_source(source, move |_, _, data| {
                let dh = data.display_handle.clone();
                data.client_compositor_state(&client).blocker_cleared(data, &dh);
                Ok(())
            });
            if res.is_ok() {
                add_blocker(surface, blocker);
                return;
            }
        }
    }
    if let Ok((blocker, source)) = dmabuf.generate_blocker(Interest::READ) {
        let res = state.loop_handle.insert_source(source, move |_, _, data| {
            let dh = data.display_handle.clone();
            data.client_compositor_state(&client).blocker_cleared(data, &dh);
            Ok(())
        });
        if res.is_ok() {
            add_blocker(surface, blocker);
        }
    }
}

impl CompositorHandler for Opela {
    fn new_surface(&mut self, surface: &WlSurface) {
        add_pre_commit_hook::<Self, _>(surface, |state, _dh, surface| wait_for_buffer(state, surface));
    }

    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(state) = client.get_data::<XWaylandClientData>() {
            return &state.compositor_state;
        }
        &client
            .get_data::<ClientState>()
            .expect("données client")
            .compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if let Some(window) = self.window_for_surface(&root) {
                window.on_commit();
            }
        }

        super::layer_shell::handle_commit(self, surface);
        xdg_shell::handle_commit(&mut self.popups, &self.space, surface);
        resize_grab::handle_commit(&mut self.space, surface);
        self.schedule_render();
    }
}

impl BufferHandler for Opela {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for Opela {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

delegate_compositor!(Opela);
delegate_shm!(Opela);
