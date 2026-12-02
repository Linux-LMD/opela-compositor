//! wlr-layer-shell : barre, bureau et menus du shell Opela (Qt) sont des surfaces de couche.

use smithay::{
    delegate_layer_shell,
    desktop::{layer_map_for_output, LayerSurface, WindowSurfaceType},
    output::Output,
    reexports::wayland_server::protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    wayland::{
        compositor::with_states,
        shell::wlr_layer::{
            Layer, LayerSurface as WlrLayerSurface, LayerSurfaceData, WlrLayerShellHandler,
            WlrLayerShellState,
        },
    },
};

use crate::Opela;

impl WlrLayerShellHandler for Opela {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        output: Option<WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        let Some(output) = output
            .as_ref()
            .and_then(Output::from_resource)
            .or_else(|| self.space.outputs().next().cloned())
        else {
            // Pas d'écran : on refuse la surface plutôt que de paniquer.
            surface.send_close();
            return;
        };
        tracing::info!(namespace, layer = ?_layer, "nouvelle surface de couche");
        let mut map = layer_map_for_output(&output);
        if map.map_layer(&LayerSurface::new(surface, namespace)).is_err() {
            tracing::warn!("map_layer a échoué");
        }
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        let found = self.space.outputs().find_map(|o| {
            let map = layer_map_for_output(o);
            let layer = map.layers().find(|l| l.layer_surface() == &surface).cloned();
            layer.map(|l| (o.clone(), l))
        });
        if let Some((output, layer)) = found {
            layer_map_for_output(&output).unmap_layer(&layer);
        }
    }
}

delegate_layer_shell!(Opela);

/// À appeler à chaque commit : réarrange la couche et envoie la configuration initiale.
pub fn handle_commit(opela: &Opela, surface: &WlSurface) {
    let Some(output) = opela.space.outputs().find(|o| {
        layer_map_for_output(o)
            .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
            .is_some()
    }) else {
        return;
    };

    let initial_sent = with_states(surface, |states| {
        states
            .data_map
            .get::<LayerSurfaceData>()
            .map(|d| d.lock().unwrap().initial_configure_sent)
            .unwrap_or(true)
    });

    let mut map = layer_map_for_output(output);
    map.arrange(); // avant la configuration initiale, pour respecter la taille demandée
    if !initial_sent {
        if let Some(layer) = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL) {
            layer.layer_surface().send_configure();
        }
    }
}
